//! Tests of Spot Removal: clone and heal on synthetic images, automatic source finding, evaluation.

use rawgraph_core::{ImageBuf, NodeData, Spot, SpotMode};

use super::*;

const N: u32 = 96;

/// A horizontal gradient 0.2 .. 0.7 with a dark dot (radius 4 px, value 0.02) at the centre.
fn gradient_with_dot() -> ImageBuf {
    let mut img = ImageBuf::new(N, N);
    for y in 0..N {
        for x in 0..N {
            let mut v = 0.2 + 0.5 * x as f32 / N as f32;
            if (x as f32 + 0.5 - 48.0).hypot(y as f32 + 0.5 - 48.0) <= 4.0 {
                v = 0.02;
            }
            img.set_pixel(x, y, [v, v, v, 1.0]);
        }
    }
    img
}

fn gradient_value(x: f32) -> f32 {
    0.2 + 0.5 * x / N as f32
}

fn spot(mode: SpotMode) -> Spot {
    Spot { mode, dst: [0.5, 0.5], src: [0.5 - 20.0 / N as f32, 0.5], radius: 8.0 / N as f32, feather: 0.5, opacity: 1.0 }
}

/// Largest deviation from the clean gradient inside the dot.
fn residual(img: &ImageBuf) -> f32 {
    let mut worst = 0.0f32;
    for y in 44..52 {
        for x in 44..52 {
            if (x as f32 + 0.5 - 48.0).hypot(y as f32 + 0.5 - 48.0) <= 4.0 {
                worst = worst.max((img.pixel(x, y)[0] - gradient_value(x as f32 + 0.5)).abs());
            }
        }
    }
    worst
}

#[test]
fn heal_removes_the_dot_and_beats_clone() {
    let mut healed = gradient_with_dot();
    apply_spots(&mut healed, &[spot(SpotMode::Heal)]);
    let mut cloned = gradient_with_dot();
    apply_spots(&mut cloned, &[spot(SpotMode::Clone)]);
    let (rh, rc) = (residual(&healed), residual(&cloned));
    assert!(rh < 0.03, "heal residual {rh}");
    assert!(rc > 0.07, "clone keeps the brightness of the source: {rc}");
    assert!(rh < rc / 2.0);
}

#[test]
fn clone_copies_the_source_and_leaves_the_outside_alone() {
    let before = gradient_with_dot();
    let mut img = before.clone();
    apply_spots(&mut img, &[spot(SpotMode::Clone)]);
    // Centre: exactly the source pixel (20 px to the left), no dot.
    assert!((img.pixel(48, 48)[0] - before.pixel(28, 48)[0]).abs() < 1e-4);
    // Far outside the disc nothing changed.
    for (x, y) in [(10, 10), (80, 48), (48, 70), (48, 30)] {
        assert_eq!(img.pixel(x, y), before.pixel(x, y));
    }
}

#[test]
fn opacity_zero_is_a_no_op_and_half_mixes() {
    let before = gradient_with_dot();
    let mut img = before.clone();
    apply_spots(&mut img, &[Spot { opacity: 0.0, ..spot(SpotMode::Clone) }]);
    assert_eq!(img, before);
    apply_spots(&mut img, &[Spot { opacity: 0.5, feather: 0.0, ..spot(SpotMode::Clone) }]);
    let (old, src, new) = (before.pixel(48, 48)[0], before.pixel(28, 48)[0], img.pixel(48, 48)[0]);
    assert!((new - (old + src) / 2.0).abs() < 1e-3, "{new}");
}

#[test]
fn a_spot_works_at_any_resolution() {
    let big = {
        let mut img = ImageBuf::new(N * 2, N * 2);
        for y in 0..N * 2 {
            for x in 0..N * 2 {
                let mut v = 0.2 + 0.5 * x as f32 / (N * 2) as f32;
                if (x as f32 + 0.5 - 96.0).hypot(y as f32 + 0.5 - 96.0) <= 8.0 {
                    v = 0.02;
                }
                img.set_pixel(x, y, [v, v, v, 1.0]);
            }
        }
        img
    };
    let mut img = big;
    apply_spots(&mut img, &[spot(SpotMode::Heal)]);
    let want = 0.2 + 0.5 * 96.0 / 192.0;
    assert!((img.pixel(96, 96)[0] - want).abs() < 0.03, "{}", img.pixel(96, 96)[0]);
}

#[test]
fn spots_at_the_image_edge_do_not_panic() {
    let mut img = gradient_with_dot();
    for dst in [[0.0, 0.0], [1.0, 1.0], [0.0, 1.0], [1.0, 0.5]] {
        for mode in [SpotMode::Heal, SpotMode::Clone] {
            apply_spots(&mut img, &[Spot { dst, src: [0.5, 0.5], radius: 0.1, ..spot(mode) }]);
        }
    }
    assert!(img.data().iter().all(|v| v.is_finite()));
}

#[test]
fn auto_source_keeps_away_from_the_spot_and_the_edges() {
    let img = gradient_with_dot();
    let radius = 0.06;
    let r_px = radius * N as f32;
    for dst in [[0.5, 0.5], [0.05, 0.05], [0.95, 0.5], [0.5, 0.97], [0.0, 0.0]] {
        let src = auto_source(&img, dst, radius);
        let (dx, dy) = ((src[0] - dst[0]) * N as f32, (src[1] - dst[1]) * N as f32);
        assert!(dx.hypot(dy) >= 2.0 * r_px, "{dst:?} -> {src:?} overlaps the spot");
        let m = r_px / N as f32;
        assert!((0.0..=1.0).contains(&src[0]) && (0.0..=1.0).contains(&src[1]));
        assert!(src[0] >= m && src[0] <= 1.0 - m && src[1] >= m && src[1] <= 1.0 - m, "{dst:?} -> {src:?} reaches the edge");
    }
}

#[test]
fn auto_source_prefers_similar_surroundings() {
    // Left half bright, right half dark: a spot in the dark half takes its source from the dark half.
    let mut img = ImageBuf::new(128, 128);
    for y in 0..128 {
        for x in 0..128 {
            let v = if x < 64 { 0.8 } else { 0.2 };
            img.set_pixel(x, y, [v, v, v, 1.0]);
        }
    }
    let src = auto_source(&img, [0.75, 0.5], 0.05);
    assert!(src[0] * 128.0 > 64.0, "{src:?}");
}

#[test]
fn spot_data_is_part_of_the_cache_fingerprint() {
    let mut g = rawgraph_core::Graph::new();
    let n = g.add_node(NodeKind::SpotRemoval, [0.0; 2]);
    assert!(g.node_mut(n).unwrap().set_data(ImageId(1), Some(NodeData::Spots(vec![spot(SpotMode::Heal)]))));
    assert!(matches!(g.node(n).unwrap().data(ImageId(1)), Some(NodeData::Spots(s)) if s.len() == 1));
    assert!(g.node(n).unwrap().data(ImageId(2)).is_none(), "Individual: another image has no spots");
    // The hash of the data changes with every spot value.
    let hash = |spots: Vec<Spot>| {
        let mut h = DefaultHasher::new();
        hash_node_data(Some(&NodeData::Spots(spots)), &mut h);
        h.finish()
    };
    let a = hash(vec![spot(SpotMode::Heal)]);
    assert_ne!(a, hash(vec![spot(SpotMode::Clone)]));
    assert_ne!(a, hash(vec![Spot { radius: 0.09, ..spot(SpotMode::Heal) }]));
    assert_ne!(a, hash(Vec::new()));
}
