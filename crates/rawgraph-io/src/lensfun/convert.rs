//! Conversion of an interpolated lensfun calibration to the engine's [`LensfunProfile`].
//!
//! # Derivation (sources: lensfun `modifier.cpp`, `mod-coord.cpp`, `mod-subpix.cpp`, `mod-color.cpp`)
//!
//! lensfun works in "normalised" coordinates in units of the real focal length `F`:
//! `r_n = r_mm / F`; a pixel at distance `r_px` from the centre has
//! `r_n = r_px * NormScale` with `NormScale = hypot(36, 24) / crop / hypot(W, H) / F`
//! (`W`, `H` the image size, `crop` the crop factor of the camera). The engine's radius is
//! `rho = r_px / (hypot(W, H) / 2)` (1 = corner), hence
//!
//! ```text
//! r_n = rho * K,   K = hypot(36, 24) / (2 * crop * F)
//! ```
//!
//! The Hugin models (`ptlens`, `poly3`, `poly5`, TCA `linear` / `poly3`) are written in Hugin units
//! where `r = 1` is half the *short* side of the calibration sensor, `r_h = r_n * s` with
//! `s = F / (hypot(36, 24) / cal_crop / hypot(aspect, 1) / 2)` (`rescale_polynomial_coefficients`).
//! The product `s * K` does not depend on `F`:
//!
//! ```text
//! q = s * K = cal_crop * hypot(aspect, 1) / crop        (vignetting: q_v = cal_crop / crop)
//! ```
//!
//! so a calibration made on another sensor size is carried over by the ratio of crop factors, and the
//! real focal length drops out. For correction lensfun maps every *output* (corrected) position `Ru`
//! to the *source* (distorted) position `Rd`; that is the direction of the engine's warp.
//!
//! * `ptlens`: `Rd = Ru (a Ru^3 + b Ru^2 + c Ru + d)`, `d = 1 - a - b - c`. lensfun keeps the focal
//!   length (the image centre scale) by substituting `Ru -> Ru / d`, i.e. `a' = a / d^4`,
//!   `b' = b / d^3`, `c' = c / d^2` (in Hugin units) and then `Rd = Ru (1 + c' Ru + b' Ru^2 + a' Ru^3)`.
//!   In `rho`: `f(rho) = Rd / Ru = 1 + c' q rho + b' q^2 rho^2 + a' q^3 rho^3`.
//! * `poly3`: `Rd = Ru (1 - k1 + k1 Ru^2)` is `ptlens` with `a = c = 0`, `b = k1`.
//! * `poly5`: `Rd = Ru (1 + k1 Ru^2 + k2 Ru^4)`, no `d`: `f = 1 + k1 q^2 rho^2 + k2 q^4 rho^4`.
//! * TCA (applied after the distortion, to the green source radius `r_g`): `linear`
//!   `Rd = Ru k`; `poly3` `Rd = Ru (b Ru^2 + c Ru + v)`. In `rho`: `v + c q rho + b q^2 rho^2`.
//! * Vignetting `pa`: `Cd = Cs (1 + k1 r^2 + k2 r^4 + k3 r^6)` with `r = 1` at the corner of the
//!   calibration sensor; in the engine's `rho`: `k_i * q_v^(2i)`. The correction divides by it.

use super::interp::{interpolate_distortion, interpolate_tca, interpolate_vignetting};
use super::model::{DistModel, Lens, TcaModel};
use rawgraph_core::LensfunProfile;

/// "Focused at infinity" in lensfun's vignetting calibrations (metres).
pub const FAR: f64 = 1000.0;

/// Smallest `d` that is still a usable normalisation.
const MIN_D: f64 = 1e-3;

fn finite3(c: [f64; 3]) -> bool {
    c.iter().all(|v| v.is_finite())
}

/// `[c0..c4]` of `f(rho)` for a distortion model; `None` for a degenerate one.
pub fn distortion_poly(model: DistModel, q: f64) -> Option<[f64; 5]> {
    let out = match model {
        DistModel::PtLens { a, b, c } => {
            let d = 1.0 - a - b - c;
            if d < MIN_D {
                return None;
            }
            [1.0, c * q / d.powi(2), b * q.powi(2) / d.powi(3), a * q.powi(3) / d.powi(4), 0.0]
        }
        DistModel::Poly3 { k1 } => {
            let d = 1.0 - k1;
            if d < MIN_D {
                return None;
            }
            [1.0, 0.0, k1 * q.powi(2) / d.powi(3), 0.0, 0.0]
        }
        DistModel::Poly5 { k1, k2 } => [1.0, 0.0, k1 * q.powi(2), 0.0, k2 * q.powi(4)],
    };
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// `[t0, t1, t2]` of the red and blue channel factor `t0 + t1 rho + t2 rho^2`.
fn tca_poly(model: TcaModel, q: f64) -> [[f64; 3]; 2] {
    match model {
        TcaModel::Linear { kr, kb } => [[kr, 0.0, 0.0], [kb, 0.0, 0.0]],
        TcaModel::Poly3 { vr, vb, cr, cb, br, bb } => [[vr, cr * q, br * q * q], [vb, cb * q, bb * q * q]],
    }
}

/// The engine profile of `lens` for a body with `camera_crop`, at `focal` mm and `aperture`
/// (f-number; `None` leaves the vignetting out). Parts the lens has no data for are `None`.
pub fn profile(lens: &Lens, camera_crop: f64, focal: f64, aperture: Option<f64>) -> LensfunProfile {
    let q = lens.crop * lens.aspect.hypot(1.0) / camera_crop;
    let q_v = lens.crop / camera_crop;
    let distortion = interpolate_distortion(lens, camera_crop, focal).and_then(|d| distortion_poly(d.model, q));
    let tca = interpolate_tca(lens, camera_crop, focal).map(|t| tca_poly(t.model, q)).filter(|t| t.iter().all(|p| finite3(*p)));
    let vignette = aperture
        .and_then(|a| interpolate_vignetting(lens, camera_crop, focal, a, FAR))
        .map(|v| [v.k[0] * q_v.powi(2), v.k[1] * q_v.powi(4), v.k[2] * q_v.powi(6)])
        .filter(|k| finite3(*k));
    LensfunProfile { distortion, tca, vignette }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lensfun::model::{Calibration, Distortion, Tca, Vignetting};

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    fn f(c: [f64; 5], rho: f64) -> f64 {
        c[0] + rho * (c[1] + rho * (c[2] + rho * (c[3] + rho * c[4])))
    }

    /// The lensfun chain written out directly: Hugin units, `Ru -> Ru / d` substitution.
    fn lensfun_factor(m: DistModel, rho: f64, q: f64) -> f64 {
        let x = rho * q; // output radius in Hugin units
        match m {
            DistModel::PtLens { a, b, c } => {
                let d = 1.0 - a - b - c;
                let ru = x / d;
                ru * (a * ru.powi(3) + b * ru.powi(2) + c * ru + d) / x
            }
            DistModel::Poly3 { k1 } => {
                let d = 1.0 - k1;
                let ru = x / d;
                ru * (1.0 - k1 + k1 * ru * ru) / x
            }
            DistModel::Poly5 { k1, k2 } => 1.0 + k1 * x * x + k2 * x.powi(4),
        }
    }

    #[test]
    fn distortion_polynomials_equal_the_lensfun_chain() {
        let q = 1.5f64.hypot(1.0);
        for m in [
            DistModel::PtLens { a: 0.0292822, b: -0.0853438, c: 0.0546903 },
            DistModel::Poly3 { k1: -0.03 },
            DistModel::Poly5 { k1: 0.02, k2: -0.01 },
        ] {
            let c = distortion_poly(m, q).expect("poly");
            for rho in [0.1, 0.4, 0.75, 1.0] {
                assert!(close(f(c, rho), lensfun_factor(m, rho, q)), "{m:?} at {rho}");
            }
            assert!(close(f(c, 0.0), 1.0), "the centre never moves");
        }
        assert!(distortion_poly(DistModel::PtLens { a: 0.5, b: 0.3, c: 0.3 }, q).is_none(), "d <= 0");
    }

    #[test]
    fn the_crop_ratio_scales_the_radius() {
        // A calibration at crop 1 used on a crop 1.6 body: the same polynomial at q * (1 / 1.6).
        let m = DistModel::PtLens { a: 0.01, b: -0.03, c: 0.02 };
        let full = distortion_poly(m, 1.8).expect("poly");
        let apsc = distortion_poly(m, 1.8 / 1.6).expect("poly");
        // Corner of the smaller frame sees the same lens radius as 1/1.6 of the full-frame corner.
        let d: f64 = 1.0 - 0.01 + 0.03 - 0.02;
        let r_lens: f64 = 1.0 / 1.6;
        let expect = (1.0 + 0.02 * 1.8 * r_lens / d.powi(2) + (-0.03) * (1.8 * r_lens).powi(2) / d.powi(3) + 0.01 * (1.8 * r_lens).powi(3) / d.powi(4)) - 1.0;
        assert!(close(f(apsc, 1.0) - 1.0, expect));
        assert!((f(full, 1.0) - f(apsc, 1.0)).abs() > 1e-6);
    }

    #[test]
    fn tca_and_vignetting_scale_by_the_same_rules() {
        let t = tca_poly(TcaModel::Poly3 { vr: 1.0001, vb: 0.9999, cr: 0.002, cb: -0.001, br: 0.0003, bb: 0.0 }, 2.0);
        assert_eq!(t[0], [1.0001, 0.004, 0.0012]);
        assert_eq!(t[1], [0.9999, -0.002, 0.0]);
        assert_eq!(tca_poly(TcaModel::Linear { kr: 1.001, kb: 0.999 }, 2.0), [[1.001, 0.0, 0.0], [0.999, 0.0, 0.0]]);
    }

    #[test]
    fn profile_of_a_synthetic_lens() {
        let lens = Lens {
            maker: "T".into(),
            models: vec!["T".into()],
            mounts: vec!["M".into()],
            crop: 1.0,
            aspect: 1.5,
            calib: Calibration {
                distortion: vec![Distortion { focal: 50.0, real_focal: None, model: DistModel::Poly5 { k1: 0.1, k2: 0.0 } }],
                tca: vec![Tca { focal: 50.0, model: TcaModel::Linear { kr: 1.001, kb: 0.999 } }],
                vignetting: vec![Vignetting { focal: 50.0, aperture: 4.0, distance: 1000.0, k: [-0.5, 0.2, -0.1] }],
            },
        };
        let p = profile(&lens, 1.0, 50.0, Some(4.0));
        let q2 = 1.5f64.hypot(1.0).powi(2);
        assert!(close(p.distortion.expect("distortion")[2], 0.1 * q2));
        assert!(close(p.tca.expect("tca")[0][0], 1.001));
        assert_eq!(p.vignette, Some([-0.5, 0.2, -0.1]));
        assert!(profile(&lens, 1.0, 50.0, None).vignette.is_none(), "no aperture, no vignetting");
        // Crop 1.5 body: the lens radius at the corner is 1 / 1.5 of the calibrated corner.
        let c = profile(&lens, 1.5, 50.0, Some(4.0)).vignette.expect("vignette");
        assert!(close(c[0], -0.5 / 1.5f64.powi(2)));
    }
}
