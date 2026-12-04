//! ACES 2.0 tests. No published numeric reference is available offline, so the expectations are
//! properties of the transform (cited: OCIO `ACES2/Transform.cpp`, `init_ToneScaleParams`:
//! c_d = 10.013 nits for 18 % grey at 100 nits) plus round trips.

use crate::aces2::*;
use crate::aces2_lut::*;
use rawgraph_core::color::{acescg_to_rec709, mul_vec, rec709_to_acescg, srgb_eotf, srgb_oetf, to_f32};

fn exact_encoded(acescg: [f32; 3]) -> [f32; 3] {
    let t = sdr_rec709();
    t.limiting_to_rec709(t.forward(acescg)).map(|v| srgb_oetf(v.clamp(0.0, 1.0)))
}

fn from_code(code: [f32; 3]) -> [f32; 3] {
    let m = to_f32(&rec709_to_acescg());
    let l = code.map(srgb_eotf);
    std::array::from_fn(|r| m[r][0] * l[0] + m[r][1] * l[1] + m[r][2] * l[2])
}

#[test]
fn exact_black_and_neutral() {
    let t = sdr_rec709();
    assert_eq!(t.forward([0.0; 3]), [0.0; 3]);
    for v in [0.001f32, 0.0178, 0.18, 1.0, 4.0, 50.0] {
        let o = t.forward([v; 3]);
        let tol = 2e-4 * o[1].max(1e-3) + 1e-5;
        assert!((o[0] - o[1]).abs() < tol && (o[2] - o[1]).abs() < tol, "{v}: {o:?}");
        assert!(o.iter().all(|c| (0.0..=1.0).contains(c)));
    }
}

#[test]
fn exact_grey_ramp_is_monotonic_and_18_percent_is_about_10_nits() {
    let t = sdr_rec709();
    let mut prev = -1.0;
    for i in 0..=400 {
        let v = 1e-4 * 1.04f32.powi(i);
        let y = t.forward([v; 3])[1];
        assert!(y >= prev, "not monotonic at {v}: {y} < {prev}");
        prev = y;
    }
    let grey = t.forward([0.18; 3])[1] * 100.0;
    // c_d = 10.013 nits is the design target of the tone scale; the CAM round trip keeps it
    // within a fraction of a nit.
    assert!((grey - 10.013).abs() < 0.5, "18% grey -> {grey} nits");
    assert!(t.forward([1000.0; 3])[1] > 0.995);
}

#[test]
fn exact_inverse_round_trips_display_values() {
    let t = sdr_rec709();
    // Display-linear in, ACEScg out and back: neutrals, white, 75 % bars and a few saturated values.
    let mut cases: Vec<[f32; 3]> = vec![[1.0; 3], [0.5; 3], [0.2; 3], [0.05; 3]];
    for c in [[0.75, 0.75, 0.0], [0.0, 0.75, 0.75], [0.75, 0.0, 0.75], [0.75, 0.0, 0.0], [0.0, 0.0, 0.75], [0.0, 0.75, 0.0], [0.6, 0.3, 0.2]] {
        cases.push(c.map(srgb_eotf));
    }
    for d in cases {
        let back = t.forward(t.inverse(d));
        for k in 0..3 {
            assert!((back[k] - d[k]).abs() < 2e-3, "{d:?} -> {back:?}");
        }
    }
}

#[test]
fn lut_agrees_with_the_exact_transform() {
    let l = view_lut();
    let mut worst = 0.0f32;
    // Neutrals over the full range plus a coloured grid, compared in encoded code values.
    for i in 0..=200 {
        let v = 1e-3 * 1.06f32.powi(i);
        let (a, b) = (forward_encoded(l, [v; 3]), exact_encoded([v; 3]));
        for k in 0..3 {
            worst = worst.max((a[k] - b[k]).abs());
        }
    }
    for r in [0.02f32, 0.18, 0.6, 2.0] {
        for g in [0.0f32, 0.05, 0.4, 1.5] {
            for b in [0.0f32, 0.1, 0.8, 3.0] {
                let (x, y) = (forward_encoded(l, [r, g, b]), exact_encoded([r, g, b]));
                for k in 0..3 {
                    worst = worst.max((x[k] - y[k]).abs());
                }
            }
        }
    }
    println!("forward LUT vs exact: worst encoded difference {worst}");
    assert!(worst < 0.01, "{worst}");
}

#[test]
fn lut_inverse_round_trips_display_codes() {
    let l = view_lut();
    // Tolerance 0.01 in sRGB code value (about 2.5 8-bit codes); the table is 65^3.
    let mut cases: Vec<[f32; 3]> = (0..=20).map(|i| [i as f32 / 20.0; 3]).collect();
    cases.extend([[0.75, 0.75, 0.0], [0.0, 0.75, 0.75], [0.75, 0.0, 0.75], [0.75, 0.0, 0.0], [0.0, 0.0, 0.75], [0.0, 0.75, 0.0]]);
    for code in cases {
        let back = forward_encoded(l, inverse_encoded(l, code));
        for k in 0..3 {
            assert!((back[k] - code[k]).abs() < 0.01, "{code:?} -> {back:?}");
        }
    }
    let white = forward_encoded(l, inverse_encoded(l, [1.0; 3]));
    assert!(white.iter().all(|v| *v > 0.995), "{white:?}");
}

#[test]
fn lut_output_is_bounded_and_handles_extremes() {
    let l = view_lut();
    for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0, 1e30, 1e-30] {
        for c in forward_encoded(l, [v; 3]) {
            assert!((0.0..=1.0).contains(&c), "{v}: {c}");
        }
    }
    // Rec.709 -> ACEScg matrices stay consistent for the round-trip helper.
    let m = acescg_to_rec709();
    let w = mul_vec(&m, [1.0, 1.0, 1.0]);
    assert!((w[0] - 1.0).abs() < 1e-3);
    let _ = from_code([0.5; 3]);
}
