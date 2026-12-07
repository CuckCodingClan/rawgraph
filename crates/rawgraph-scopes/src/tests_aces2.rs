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
    // The inverse table inverts the forward table: within 0.002 code value (half an 8-bit code)
    // for neutrals, white and the 75 % bars.
    let mut cases: Vec<[f32; 3]> = (0..=20).map(|i| [i as f32 / 20.0; 3]).collect();
    cases.extend([[0.75, 0.75, 0.0], [0.0, 0.75, 0.75], [0.75, 0.0, 0.75], [0.75, 0.0, 0.0], [0.0, 0.0, 0.75], [0.0, 0.75, 0.0]]);
    for code in cases {
        let back = forward_encoded(l, inverse_encoded(l, code));
        for k in 0..3 {
            assert!((back[k] - code[k]).abs() < 0.002, "{code:?} -> {back:?}");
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

/// OpenColorIO 2.6 reference values (built-in studio config, "sRGB - Display" /
/// "ACES 2.0 - SDR 100 nits (Rec.709)"), made by `tests/data/make_aces2_reference.py`.
fn ocio_reference() -> Vec<(char, [f32; 3], [f32; 3])> {
    include_str!("../tests/data/aces2_reference.txt")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let mut it = l.split_whitespace();
            let kind = it.next().unwrap().chars().next().unwrap();
            let v: Vec<f32> = it.map(|x| x.parse().unwrap()).collect();
            (kind, [v[0], v[1], v[2]], [v[3], v[4], v[5]])
        })
        .collect()
}

#[test]
fn exact_forward_matches_opencolorio() {
    let mut worst = 0.0f32;
    for (kind, scene, want) in ocio_reference() {
        if kind != 'F' { continue; }
        let got = exact_encoded(scene);
        for c in 0..3 {
            let d = (got[c] - want[c]).abs();
            worst = worst.max(d);
            assert!(d < 2e-3, "{scene:?}: {got:?} != OCIO {want:?}");
        }
    }
    eprintln!("exact forward vs OCIO: worst {worst:e}");
}

#[test]
fn lut_forward_matches_opencolorio() {
    let mut worst = 0.0f32;
    for (kind, scene, want) in ocio_reference() {
        if kind != 'F' { continue; }
        let got = forward_encoded(view_lut(), scene);
        for c in 0..3 {
            let d = (got[c] - want[c]).abs();
            worst = worst.max(d);
            assert!(d < 4e-3, "{scene:?}: {got:?} != OCIO {want:?}");
        }
    }
    eprintln!("LUT forward vs OCIO: worst {worst:e}");
}

#[test]
fn inverse_matches_opencolorio() {
    let t = sdr_rec709();
    for (kind, code, want) in ocio_reference() {
        if kind != 'I' { continue; }
        let exact = t.inverse(code.map(srgb_eotf));
        let lut = inverse_encoded(view_lut(), code);
        for c in 0..3 {
            let rel = |v: f32| (v - want[c]).abs() / want[c].abs().max(0.05);
            assert!(rel(exact[c]) < 5e-3, "exact {code:?}: {exact:?} != OCIO {want:?}");
            // The table inverse inverts the baked forward table (what the viewer shows), not the
            // exact transform, so its scene values differ by up to ~10 % at the gamut edge; the
            // on-screen round trip is checked in `lut_inverse_round_trips_display_codes`.
            assert!(rel(lut[c]) < 0.1, "LUT {code:?}: {lut:?} != OCIO {want:?}");
        }
    }
}

#[test]
#[ignore]
fn bench_exact_and_lut() {
    let t = sdr_rec709();
    let n = 200_000;
    let px: Vec<[f32; 3]> = (0..n).map(|i| { let f = i as f32 / n as f32; [f * 4.0, (f * 7.3).fract() * 2.0, (f * 13.1).fract() * 8.0] }).collect();
    let s = std::time::Instant::now();
    let mut acc = 0.0;
    for p in &px { acc += t.forward(*p)[0]; }
    let fwd = s.elapsed().as_secs_f64() / n as f64 * 1e9;
    let s = std::time::Instant::now();
    for p in &px { acc += t.inverse(p.map(|v| (v / 8.0).min(1.0)))[0]; }
    let inv = s.elapsed().as_secs_f64() / n as f64 * 1e9;
    let l = view_lut();
    let s = std::time::Instant::now();
    for p in &px { acc += forward_encoded(l, *p)[0]; }
    let lut = s.elapsed().as_secs_f64() / n as f64 * 1e9;
    println!("ns/pixel single thread: exact forward {fwd:.0}, exact inverse {inv:.0}, LUT {lut:.0} ({acc})");
}

#[test]
#[ignore]
fn bench_table_build() {
    let s = std::time::Instant::now();
    let l = view_lut();
    println!("table build {:.2} s ({} + {} floats)", s.elapsed().as_secs_f64(), l.forward.len(), l.inverse.len());
}

/// Regression: the first use of the tables from inside many parallel pixel jobs at once (the
/// display pass of a first frame) must not deadlock (passes trivially if another test built them).
#[test]
fn first_use_from_parallel_jobs_does_not_deadlock() {
    use rayon::prelude::*;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let sum: f32 = (0..4096).into_par_iter().map(|i| forward_encoded(view_lut(), [i as f32 / 4096.0; 3])[1]).sum();
        let _ = tx.send(sum);
    });
    let sum = rx.recv_timeout(std::time::Duration::from_secs(60)).expect("table build deadlocked");
    assert!(sum.is_finite() && sum > 0.0);
}
