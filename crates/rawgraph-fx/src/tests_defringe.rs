//! Tests of Defringe.
use super::defringe::*;
use crate::util::{hue_chroma, luma};
use rawgraph_core::ImageBuf;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

/// Left half black, right half white, with a purple column of `fringe` width at the white side of the edge.
fn edge_image(w: u32, h: u32, edge_x: u32, fringe: u32, purple: [f32; 3]) -> ImageBuf {
    let mut img = ImageBuf::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let rgb = if x < edge_x {
                [0.0; 3]
            } else if x < edge_x + fringe {
                purple
            } else {
                [1.0; 3]
            };
            img.set_pixel(x, y, [rgb[0], rgb[1], rgb[2], 1.0]);
        }
    }
    img
}

fn purple_params(amount: f32) -> Defringe {
    Defringe { purple_amount: amount, ..Default::default() }
}

#[test]
fn hue_range_wraps_around_360() {
    // 350..10 wraps through 0.
    for inside in [350.0, 355.0, 0.0, 5.0, 10.0] {
        assert!(close(hue_weight(inside, 350.0, 10.0), 1.0), "{inside}");
    }
    for outside in [30.0, 180.0, 330.0] {
        assert!(close(hue_weight(outside, 350.0, 10.0), 0.0), "{outside}");
    }
    // Soft border: halfway through the 10 degree feather is half weight.
    assert!(close(hue_weight(15.0, 350.0, 10.0), 0.5));
    assert!(close(hue_weight(345.0, 350.0, 10.0), 0.5));
    // A plain range and a full circle.
    assert!(close(hue_weight(100.0, 70.0, 130.0), 1.0));
    assert!(close(hue_weight(200.0, 70.0, 130.0), 0.0));
    assert!(close(hue_weight(200.0, 0.0, 360.0), 1.0));
    assert!(close(hue_weight(f32::NAN, 70.0, 130.0), 0.0));
}

#[test]
fn edge_weight_is_a_monotonic_smoothstep() {
    assert!(close(edge_weight(0.0), 0.0));
    assert!(close(edge_weight(1.0), 1.0));
    let mut last = 0.0;
    for i in 0..=40 {
        let w = edge_weight(i as f32 * 0.005);
        assert!(w >= last && (0.0..=1.0).contains(&w));
        last = w;
    }
}

#[test]
fn chroma_reduction_keeps_luminance() {
    let rgb = [0.6, 0.1, 0.8];
    let y = luma(rgb[0], rgb[1], rgb[2]);
    for k in [0.0, 0.3, 0.7, 1.0] {
        let out = chroma_reduce(rgb, k);
        assert!(close(luma(out[0], out[1], out[2]), y), "k {k}");
    }
    let grey = chroma_reduce(rgb, 1.0);
    assert!(close(grey[0], y) && close(grey[1], y) && close(grey[2], y));
    assert_eq!(chroma_reduce(rgb, 0.0), rgb);
}

#[test]
fn zero_amount_is_bit_exact_identity() {
    let img = edge_image(16, 8, 8, 2, [0.6, 0.1, 0.8]);
    assert!(Defringe::default().is_identity());
    assert_eq!(defringe(&img, &Defringe::default()), img);
    assert_eq!(defringe(&img, &Defringe { purple_amount: f32::NAN, ..Default::default() }), img);
}

#[test]
fn purple_fringe_next_to_an_edge_loses_chroma_but_flat_areas_stay() {
    let purple = [0.5, 0.1, 0.7];
    assert!((260.0..320.0).contains(&hue_chroma(purple[0], purple[1], purple[2]).0));
    let mut img = edge_image(64, 8, 20, 2, purple);
    // A flat purple patch far from the edge (all pixels of the right part become purple).
    for y in 0..8 {
        for x in 48..64 {
            img.set_pixel(x, y, [purple[0], purple[1], purple[2], 1.0]);
        }
    }
    let out = defringe(&img, &purple_params(20.0));
    let before = hue_chroma(purple[0], purple[1], purple[2]).1;
    let fringe = out.pixel(20, 4);
    assert!(hue_chroma(fringe[0], fringe[1], fringe[2]).1 < before * 0.05, "fringe chroma {fringe:?}");
    assert!(close(luma(fringe[0], fringe[1], fringe[2]), luma(purple[0], purple[1], purple[2])));
    assert_eq!(out.pixel(55, 4), img.pixel(55, 4), "flat purple far from an edge is untouched");
    assert_eq!(out.pixel(2, 4), img.pixel(2, 4));
    assert_eq!(out.pixel(30, 4), img.pixel(30, 4), "white is no fringe");
}

#[test]
fn amount_scales_and_green_range_is_separate() {
    let purple = [0.5, 0.1, 0.7];
    let img = edge_image(32, 8, 12, 2, purple);
    let chroma = |p: &Defringe| {
        let o = defringe(&img, p).pixel(12, 4);
        hue_chroma(o[0], o[1], o[2]).1
    };
    let (c0, c5, c10) = (chroma(&purple_params(0.0)), chroma(&purple_params(5.0)), chroma(&purple_params(10.0)));
    assert!(c0 > c5 && c5 > c10, "{c0} {c5} {c10}");
    // The green amount does not touch purple, and a green-only amount leaves it alone.
    assert!(close(chroma(&Defringe { green_amount: 20.0, ..Default::default() }), c0));
    // A green fringe is removed by the green amount.
    let green = [0.4, 0.7, 0.1]; // hue 90
    let img_g = edge_image(32, 8, 12, 2, green);
    let o = defringe(&img_g, &Defringe { green_amount: 20.0, ..Default::default() }).pixel(12, 4);
    assert!(hue_chroma(o[0], o[1], o[2]).1 < 0.05);
}

#[test]
fn radius_dilates_the_edge() {
    let img = edge_image(32, 4, 12, 4, [0.5, 0.1, 0.7]);
    let reach = |radius: f32| {
        let out = defringe(&img, &Defringe { purple_amount: 20.0, radius_px: radius, ..Default::default() });
        (12..16).filter(|&x| out.pixel(x, 2) != img.pixel(x, 2)).count()
    };
    assert!(reach(0.0) < reach(2.0));
    assert!(reach(2.0) <= reach(6.0));
    assert_eq!(reach(6.0), 4);
}

#[test]
fn degenerate_input_does_not_panic_and_keeps_alpha() {
    assert_eq!(defringe(&ImageBuf::new(0, 0), &purple_params(20.0)).data().len(), 0);
    let one = ImageBuf::new(1, 1);
    assert_eq!(defringe(&one, &purple_params(20.0)), one);
    let mut img = edge_image(16, 4, 8, 2, [0.5, 0.1, 0.7]);
    img.set_pixel(8, 1, [0.5, 0.1, 0.7, 0.25]);
    let out = defringe(&img, &purple_params(20.0));
    assert!(close(out.pixel(8, 1)[3], 0.25));
}
