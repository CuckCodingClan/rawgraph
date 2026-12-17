//! Tests of Displace, colour paint and the liquify field.

use rawgraph_core::graph::{BRUSH_TOOL_BLOAT, BRUSH_TOOL_PUCKER, BRUSH_TOOL_RECONSTRUCT, BRUSH_TOOL_TWIRL_CW};
use rawgraph_core::{BrushStroke, ImageBuf};

use crate::*;

/// Horizontal ramp: red = x.
fn ramp(w: u32, h: u32) -> ImageBuf {
    let mut img = ImageBuf::new(w, h);
    for y in 0..h {
        for x in 0..w {
            img.set_pixel(x, y, [x as f32, y as f32 * 0.5, 0.25, 1.0]);
        }
    }
    img
}

fn uniform(w: u32, h: u32, v: [f32; 4]) -> ImageBuf {
    ImageBuf::from_rgba(w, h, v.repeat(w as usize * h as usize)).unwrap()
}

fn params(direction: bool, amount_px: f32, edges: Edges) -> DisplaceParams {
    DisplaceParams { direction, amount_px, edges, bicubic: false }
}

fn stroke(points: &[[f32; 2]], radius: f32, tool: u8) -> BrushStroke {
    BrushStroke { points: points.to_vec().into(), radius, hardness: 1.0, flow: 1.0, erase: false, tool, colour: None }
}

#[test]
fn zero_map_is_identity_bit_for_bit() {
    let img = ramp(16, 9);
    let map = uniform(16, 9, [0.0, 0.0, 0.0, 1.0]);
    for edges in [Edges::Clamp, Edges::Mirror, Edges::Transparent] {
        assert_eq!(displace(&img, &map, &params(false, 5.0, edges)), img);
    }
    // Grey in direction mode has no direction.
    let grey = uniform(16, 9, [0.5, 0.5, 0.5, 1.0]);
    assert_eq!(displace(&img, &grey, &params(true, 5.0, Edges::Clamp)), img);
}

#[test]
fn offset_map_shifts_content_by_a_known_amount() {
    let img = ramp(16, 4);
    // R = 1 with amount 3 px: out(x) = in(x - 3), so the content moves right by 3.
    let map = uniform(16, 4, [1.0, 0.0, 0.0, 1.0]);
    let out = displace(&img, &map, &params(false, 3.0, Edges::Clamp));
    for x in 3..16 {
        assert!((out.pixel(x, 1)[0] - (x as f32 - 3.0)).abs() < 1e-5, "x {x}");
    }
    assert_eq!(out.pixel(0, 1)[0], 0.0, "clamped at the left border");
    // Half a map value is half the amount; a negative value moves the other way.
    let half = displace(&img, &uniform(16, 4, [-0.5, 0.0, 0.0, 1.0]), &params(false, 4.0, Edges::Clamp));
    assert!((half.pixel(5, 0)[0] - 7.0).abs() < 1e-5);
    // G moves vertically.
    let down = displace(&img, &uniform(16, 4, [0.0, 1.0, 0.0, 1.0]), &params(false, 1.0, Edges::Clamp));
    assert!((down.pixel(2, 2)[1] - 0.5).abs() < 1e-5, "row 2 shows row 1");
}

#[test]
fn edge_modes() {
    let img = ramp(8, 2);
    let map = uniform(8, 2, [1.0, 0.0, 0.0, 1.0]);
    let clamp = displace(&img, &map, &params(false, 2.0, Edges::Clamp));
    assert_eq!((clamp.pixel(0, 0)[0], clamp.pixel(1, 0)[0], clamp.pixel(0, 0)[3]), (0.0, 0.0, 1.0));
    let mirror = displace(&img, &map, &params(false, 2.0, Edges::Mirror));
    // in(-2) mirrors to in(1), in(-1) to in(0).
    assert_eq!((mirror.pixel(0, 0)[0], mirror.pixel(1, 0)[0]), (1.0, 0.0));
    let transparent = displace(&img, &map, &params(false, 2.0, Edges::Transparent));
    assert_eq!((transparent.pixel(0, 0)[3], transparent.pixel(1, 0)[3], transparent.pixel(2, 0)[3]), (0.0, 0.0, 1.0));
}

#[test]
fn direction_mode_uses_hue_as_angle_and_brightness_as_strength() {
    let img = ramp(16, 16);
    // Red = hue 0 = to the right, brightness 0.5 -> 2 px of 4.
    let right = displace(&img, &uniform(16, 16, [0.5, 0.0, 0.0, 1.0]), &params(true, 4.0, Edges::Clamp));
    assert!((right.pixel(8, 8)[0] - 6.0).abs() < 1e-5);
    // Hue 90 degrees (between yellow 60 and green 120) points down (y grows): colour (0.5, 1, 0) is hue 90.
    let down = displace(&img, &uniform(16, 16, [0.5, 1.0, 0.0, 1.0]), &params(true, 2.0, Edges::Clamp));
    assert!((down.pixel(8, 8)[1] - (8.0 - 2.0) * 0.5).abs() < 1e-4, "{:?}", down.pixel(8, 8));
    assert!((down.pixel(8, 8)[0] - 8.0).abs() < 1e-4, "no horizontal part");
}

#[test]
fn a_map_of_another_size_is_resampled() {
    let img = ramp(16, 8);
    let small = uniform(2, 1, [1.0, 0.0, 0.0, 1.0]);
    let a = displace(&img, &small, &params(false, 2.0, Edges::Clamp));
    let b = displace(&img, &uniform(16, 8, [1.0, 0.0, 0.0, 1.0]), &params(false, 2.0, Edges::Clamp));
    assert_eq!(a, b);
}

#[test]
fn bicubic_matches_bilinear_on_a_linear_ramp() {
    let img = ramp(32, 8);
    let map = uniform(32, 8, [0.5, 0.0, 0.0, 1.0]);
    let lin = displace(&img, &map, &params(false, 3.0, Edges::Clamp));
    let cub = displace(&img, &map, &DisplaceParams { bicubic: true, ..params(false, 3.0, Edges::Clamp) });
    for x in 4..28 {
        assert!((lin.pixel(x, 3)[0] - cub.pixel(x, 3)[0]).abs() < 1e-4);
    }
}

// ---------------------------------------------------------------- liquify

fn field_at(f: &ImageBuf, x: u32, y: u32) -> (f32, f32) {
    let p = f.pixel(x, y);
    (p[0], p[1])
}

#[test]
fn push_writes_the_stroke_direction_and_moves_content_that_way() {
    let field = liquify_field(64, 64, &[stroke(&[[0.4, 0.5], [0.6, 0.5]], 0.15, 0)]);
    let (dx, dy) = field_at(&field, 32, 32);
    assert!(dx > 0.0 && dy.abs() < 1e-6, "{dx} {dy}");
    assert_eq!(field.pixel(0, 0), [0.0, 0.0, 0.0, 1.0], "outside the brush nothing moves");
    // Pushing right moves the content right.
    let img = ramp(64, 64);
    let out = displace(&img, &field, &params(false, 0.1 * 64.0, Edges::Clamp));
    assert!(out.pixel(32, 32)[0] < img.pixel(32, 32)[0], "content from the left now sits at x = 32");
}

#[test]
fn two_pushes_are_the_advected_sum() {
    let a = stroke(&[[0.5, 0.5], [0.52, 0.5]], 0.2, 0);
    let b = stroke(&[[0.5, 0.5], [0.5, 0.52]], 0.2, 0);
    let both = liquify_field(64, 64, &[a.clone(), b.clone()]);
    let fa = liquify_field(64, 64, std::slice::from_ref(&a));
    let fb = liquify_field(64, 64, std::slice::from_ref(&b));
    let (ax, ay) = field_at(&fa, 32, 32);
    let (bx, by) = field_at(&fb, 32, 32);
    let (cx, cy) = field_at(&both, 32, 32);
    // Small moves: the sum, up to the advection correction (second order).
    assert!((cx - (ax + bx)).abs() < 0.01 && (cy - (ay + by)).abs() < 0.01, "{cx},{cy} vs {},{}", ax + bx, ay + by);
    // The order matters near the edge of the brush, where the advection moves values.
    let ab = liquify_field(64, 64, &[a.clone(), b.clone()]);
    let ba = liquify_field(64, 64, &[b, a]);
    assert!(ab != ba);
}

#[test]
fn a_second_stroke_moves_already_moved_content() {
    // A large push to the right, then a second identical one: the field exceeds one push (it carries the first).
    let one = stroke(&[[0.3, 0.5], [0.45, 0.5]], 0.2, 0);
    let f1 = liquify_field(64, 64, std::slice::from_ref(&one));
    let f2 = liquify_field(64, 64, &[one.clone(), one]);
    assert!(field_at(&f2, 32, 32).0 > field_at(&f1, 32, 32).0 * 1.5);
}

#[test]
fn incremental_application_equals_a_rebuild() {
    let strokes = vec![
        stroke(&[[0.3, 0.3], [0.5, 0.4], [0.6, 0.6]], 0.15, 0),
        stroke(&[[0.5, 0.5]], 0.2, BRUSH_TOOL_TWIRL_CW),
        stroke(&[[0.4, 0.6], [0.5, 0.7]], 0.1, 0),
    ];
    let full = liquify_field(48, 48, &strokes);
    // Stroke list grew by one.
    let mut f = liquify_field(48, 48, &strokes[..2]);
    let (s, p) = liquify_resume(&strokes[..2], &strokes).unwrap();
    assert_eq!((s, p), (2, 0));
    liquify_apply(&mut f, &strokes, s, p);
    assert_eq!(f, full);
    // The last stroke grew by one point.
    let mut partial = strokes.clone();
    partial[2].points = vec![[0.4, 0.6]].into();
    let mut g = liquify_field(48, 48, &partial);
    let (s, p) = liquify_resume(&partial, &strokes).unwrap();
    assert_eq!((s, p), (2, 1));
    liquify_apply(&mut g, &strokes, s, p);
    assert_eq!(g, full);
    // A changed earlier stroke needs a rebuild.
    let mut changed = strokes.clone();
    changed[0].radius = 0.2;
    assert_eq!(liquify_resume(&strokes, &changed), None);
    assert_eq!(liquify_resume(&strokes, &strokes[..1]), None);
}

#[test]
fn twirl_bloat_pucker_directions() {
    let at = |tool| liquify_field(64, 64, &[stroke(&[[0.5, 0.5]], 0.3, tool)]);
    // Right of the centre: bloat moves content away (+x), pucker towards (-x).
    assert!(field_at(&at(BRUSH_TOOL_BLOAT), 44, 32).0 > 0.0);
    assert!(field_at(&at(BRUSH_TOOL_PUCKER), 44, 32).0 < 0.0);
    // Clockwise on screen (y down): right of the centre moves down.
    let tw = at(BRUSH_TOOL_TWIRL_CW);
    let (tx, ty) = field_at(&tw, 44, 32);
    assert!(ty > 0.0 && ty.abs() > tx.abs());
    assert!(field_at(&tw, 20, 32).1 < 0.0, "left of the centre moves up");
}

#[test]
fn reconstruct_reduces_the_field_and_erase_resets_it() {
    let push = stroke(&[[0.45, 0.5], [0.55, 0.5]], 0.2, 0);
    let pushed = liquify_field(64, 64, std::slice::from_ref(&push));
    let sum = |f: &ImageBuf| f.data().chunks_exact(4).map(|p| p[0].abs() + p[1].abs()).sum::<f32>();
    let recon = stroke(&[[0.55, 0.5]], 0.2, BRUSH_TOOL_RECONSTRUCT);
    let after = liquify_field(64, 64, &[push.clone(), recon]);
    assert!(sum(&after) < sum(&pushed) * 0.95, "{} vs {}", sum(&after), sum(&pushed));
    let mut reset = stroke(&[[0.5, 0.5]], 0.5, 0);
    reset.erase = true;
    let cleared = liquify_field(64, 64, &[push, reset]);
    assert!(sum(&cleared) < sum(&pushed) * 0.01);
}

// ---------------------------------------------------------------- colour

fn colour_stroke(points: &[[f32; 2]], colour: [f32; 4], erase: bool) -> BrushStroke {
    BrushStroke { points: points.to_vec().into(), radius: 0.2, hardness: 1.0, flow: 1.0, erase, tool: 0, colour: Some(colour) }
}

#[test]
fn colour_strokes_composite_over_in_order() {
    let red = colour_stroke(&[[0.5, 0.5]], [1.0, 0.0, 0.0, 1.0], false);
    let layer = paint_layer(32, 32, std::slice::from_ref(&red));
    assert_eq!(layer.pixel(16, 16), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(layer.pixel(0, 0), [0.0; 4], "transparent outside");
    // Half opaque blue over opaque red: 50 % mix, alpha stays 1.
    let blue = colour_stroke(&[[0.5, 0.5]], [0.0, 0.0, 1.0, 0.5], false);
    let layer = paint_layer(32, 32, &[red.clone(), blue.clone()]);
    let p = layer.pixel(16, 16);
    assert!((p[0] - 0.5).abs() < 1e-6 && (p[2] - 0.5).abs() < 1e-6 && (p[3] - 1.0).abs() < 1e-6, "{p:?}");
    // Half opaque on nothing keeps the straight colour with alpha 0.5.
    let p = paint_layer(32, 32, &[blue]).pixel(16, 16);
    assert!((p[2] - 1.0).abs() < 1e-6 && (p[3] - 0.5).abs() < 1e-6, "{p:?}");
    // Flow scales the coverage.
    let mut soft = red.clone();
    soft.flow = 0.25;
    assert!((paint_layer(32, 32, &[soft]).pixel(16, 16)[3] - 0.25).abs() < 1e-6);
    // No colour = opaque white.
    let mut white = red;
    white.colour = None;
    assert_eq!(paint_layer(32, 32, &[white]).pixel(16, 16), [1.0; 4]);
}

#[test]
fn erase_removes_paint() {
    let red = colour_stroke(&[[0.5, 0.5]], [1.0, 0.0, 0.0, 1.0], false);
    let red = BrushStroke { radius: 0.4, ..red };
    let mut erase = colour_stroke(&[[0.5, 0.5]], [0.0; 4], true);
    erase.radius = 0.1;
    let layer = paint_layer(32, 32, &[red, erase]);
    assert_eq!(layer.pixel(16, 16)[3], 0.0);
    assert_eq!(layer.pixel(8, 16), [1.0, 0.0, 0.0, 1.0], "outside the eraser the paint stays");
}

#[test]
fn paint_over_a_picture() {
    let base = uniform(32, 32, [0.2, 0.4, 0.6, 1.0]);
    let layer = paint_layer(32, 32, &[colour_stroke(&[[0.5, 0.5]], [1.0, 0.0, 0.0, 0.5], false)]);
    let out = paint_over(&base, &layer);
    let p = out.pixel(16, 16);
    assert!((p[0] - 0.6).abs() < 1e-6 && (p[1] - 0.2).abs() < 1e-6 && (p[2] - 0.3).abs() < 1e-6 && p[3] == 1.0, "{p:?}");
    assert_eq!(out.pixel(0, 0), base.pixel(0, 0));
}
