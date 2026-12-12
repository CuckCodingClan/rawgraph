//! Coefficient interpolation, ported from lensfun (`lens.cpp`: `lfLens::InterpolateDistortion`,
//! `InterpolateTCA`, `InterpolateVignetting`; `auxfun.cpp`: `_lf_interpolate`).
//!
//! * Distortion and TCA: a Hermite spline (Catmull-Rom tangents) over focal length through the
//!   two calibrations on either side of the requested focal length (plus one further out on each
//!   side for the tangents); outside the calibrated range the nearest calibration is used
//!   unchanged; an exact focal length returns its calibration. Only the model of the first entry
//!   counts, entries of another model are skipped. TCA coefficients `c` and `b` (index >= 2)
//!   are multiplied by their focal length before and divided by the target focal length after the
//!   interpolation (lensfun's `__parameter_scales`), the `v` terms are interpolated as they are.
//! * Vignetting: inverse distance weighting (power 3.5) over the calibrations in the normalised
//!   space `((f - fmin) / (fmax - fmin), 4 / aperture, 0.1 / distance)`; a point closer than
//!   0.0001 is returned as it is, and no result when the nearest point is farther than 1.
//!   lensfun takes `fmin` / `fmax` from the lens name's focal range; this port uses the smallest
//!   and largest focal length of all calibrations of the lens (the same for every lens in the
//!   bundled files that has a calibration at both ends).
//!
//! A calibration made at crop factor `c` serves a body with crop factor `k` only when
//! `k / c >= 0.96` (lensfun's rule: no use of a smaller sensor's calibration on a larger one).

use super::model::{DistModel, Distortion, Lens, Tca, TcaModel, Vignetting};

/// lensfun's cutoff for using a calibration on a body.
const MIN_CROP_RATIO: f64 = 0.96;

fn crop_ok(lens: &Lens, camera_crop: f64) -> bool {
    camera_crop / lens.crop >= MIN_CROP_RATIO
}

/// `_lf_interpolate`: Hermite spline between `y2` and `y3` at `t` (0..1); a missing outer point
/// makes the tangent the plain difference.
fn hermite(y: [Option<f64>; 4], t: f64) -> f64 {
    let (y2, y3) = (y[1].unwrap_or(0.0), y[2].unwrap_or(0.0));
    let tg2 = y[0].map_or(y3 - y2, |y1| (y3 - y1) * 0.5);
    let tg3 = y[3].map_or(y3 - y2, |y4| (y4 - y2) * 0.5);
    let (t2, t3) = (t * t, t * t * t);
    (2.0 * t3 - 3.0 * t2 + 1.0) * y2 + (t3 - 2.0 * t2 + t) * tg2 + (-2.0 * t3 + 3.0 * t2) * y3 + (t3 - t2) * tg3
}

/// Entries `[2 below, 1 below, 1 above, 2 above]` the requested focal length, nearest first
/// inward: `[0]` is the second nearest below, `[1]` the nearest below, `[2]` the nearest above,
/// `[3]` the second nearest above. An entry at exactly `focal` is returned as `Err`.
type Neighbours<'a, T> = [Option<&'a T>; 4];

fn neighbours<'a, T>(items: impl Iterator<Item = (f64, &'a T)>, focal: f64) -> Result<Neighbours<'a, T>, &'a T> {
    let mut below: Vec<(f64, &T)> = Vec::new();
    let mut above: Vec<(f64, &T)> = Vec::new();
    for (f, item) in items {
        if f == focal {
            return Err(item);
        }
        if f < focal {
            below.push((f, item));
        } else {
            above.push((f, item));
        }
    }
    below.sort_by(|a, b| b.0.total_cmp(&a.0));
    above.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok([below.get(1).map(|e| e.1), below.first().map(|e| e.1), above.first().map(|e| e.1), above.get(1).map(|e| e.1)])
}

/// Terms of a distortion model, the model's own order (`k1` / `k1 k2` / `a b c`).
fn dist_terms(m: DistModel) -> [f64; 3] {
    match m {
        DistModel::Poly3 { k1 } => [k1, 0.0, 0.0],
        DistModel::Poly5 { k1, k2 } => [k1, k2, 0.0],
        DistModel::PtLens { a, b, c } => [a, b, c],
    }
}

fn dist_from_terms(like: DistModel, t: [f64; 3]) -> DistModel {
    match like {
        DistModel::Poly3 { .. } => DistModel::Poly3 { k1: t[0] },
        DistModel::Poly5 { .. } => DistModel::Poly5 { k1: t[0], k2: t[1] },
        DistModel::PtLens { .. } => DistModel::PtLens { a: t[0], b: t[1], c: t[2] },
    }
}

/// Distortion calibration of `lens` at `focal` (nominal millimetres) for a body with
/// `camera_crop`. `real_focal` of the result is always set (the nominal focal length where the
/// file gives none). `None`: the lens has no usable distortion data.
pub fn interpolate_distortion(lens: &Lens, camera_crop: f64, focal: f64) -> Option<Distortion> {
    if !crop_ok(lens, camera_crop) {
        return None;
    }
    let first = lens.calib.distortion.first()?.model;
    let same = |m: DistModel| std::mem::discriminant(&m) == std::mem::discriminant(&first);
    let items = lens.calib.distortion.iter().filter(|d| same(d.model)).map(|d| (d.focal, d));
    let with_real = |d: &Distortion| Distortion { real_focal: Some(d.real_focal.unwrap_or(d.focal)), ..*d };
    let n = match neighbours(items, focal) {
        Err(exact) => return Some(with_real(exact)),
        Ok(n) => n,
    };
    let (Some(lo), Some(hi)) = (n[1], n[2]) else {
        return n[1].or(n[2]).map(with_real);
    };
    let t = (focal - lo.focal) / (hi.focal - lo.focal);
    let real = |d: &Distortion| d.real_focal.unwrap_or(d.focal);
    let pick = |f: &dyn Fn(&Distortion) -> f64| hermite([n[0].map(f), n[1].map(f), n[2].map(f), n[3].map(f)], t);
    let terms: [f64; 3] = std::array::from_fn(|i| pick(&|d: &Distortion| dist_terms(d.model)[i]));
    Some(Distortion { focal, real_focal: Some(pick(&real)), model: dist_from_terms(first, terms) })
}

/// TCA terms `[vr, vb, cr, cb, br, bb]` (a linear model fills only `vr`, `vb`).
fn tca_terms(m: TcaModel) -> [f64; 6] {
    match m {
        TcaModel::Linear { kr, kb } => [kr, kb, 0.0, 0.0, 0.0, 0.0],
        TcaModel::Poly3 { vr, vb, cr, cb, br, bb } => [vr, vb, cr, cb, br, bb],
    }
}

/// TCA calibration of `lens` at `focal`; `None` without usable data.
pub fn interpolate_tca(lens: &Lens, camera_crop: f64, focal: f64) -> Option<Tca> {
    if !crop_ok(lens, camera_crop) {
        return None;
    }
    let first = lens.calib.tca.first()?.model;
    let linear = matches!(first, TcaModel::Linear { .. });
    let items = lens.calib.tca.iter().filter(|t| matches!(t.model, TcaModel::Linear { .. }) == linear).map(|t| (t.focal, t));
    let n = match neighbours(items, focal) {
        Err(exact) => return Some(*exact),
        Ok(n) => n,
    };
    let (Some(lo), Some(hi)) = (n[1], n[2]) else { return n[1].or(n[2]).copied() };
    let t = (focal - lo.focal) / (hi.focal - lo.focal);
    let terms: [f64; 6] = std::array::from_fn(|i| {
        // c and b terms are interpolated as `term * focal`, then divided by the target focal.
        let scale = |tca: &Tca| if i < 2 { 1.0 } else { tca.focal };
        let v = |tca: Option<&Tca>| tca.map(|x| tca_terms(x.model)[i] * scale(x));
        let target = if i < 2 { 1.0 } else { focal };
        hermite([v(n[0]), v(n[1]), v(n[2]), v(n[3])], t) / target
    });
    let model = if linear {
        TcaModel::Linear { kr: terms[0], kb: terms[1] }
    } else {
        TcaModel::Poly3 { vr: terms[0], vb: terms[1], cr: terms[2], cb: terms[3], br: terms[4], bb: terms[5] }
    };
    Some(Tca { focal, model })
}

/// Smallest and largest focal length among all calibrations of `lens`.
fn focal_range(lens: &Lens) -> (f64, f64) {
    let c = &lens.calib;
    let all = c.distortion.iter().map(|d| d.focal).chain(c.tca.iter().map(|t| t.focal)).chain(c.vignetting.iter().map(|v| v.focal));
    all.fold((f64::MAX, f64::MIN), |(lo, hi), f| (lo.min(f), hi.max(f)))
}

/// Vignetting calibration of `lens` at `focal`, `aperture` (f-number) and focus `distance`
/// (metres; 1000 = infinity); `None` without data close enough (see the module docs).
pub fn interpolate_vignetting(lens: &Lens, camera_crop: f64, focal: f64, aperture: f64, distance: f64) -> Option<Vignetting> {
    if !crop_ok(lens, camera_crop) || lens.calib.vignetting.is_empty() || aperture <= 0.0 || distance <= 0.0 {
        return None;
    }
    let (fmin, fmax) = focal_range(lens);
    let df = fmax - fmin;
    let norm = |f: f64| if df != 0.0 { (f - fmin) / df } else { f - fmin };
    let dist = |v: &Vignetting| {
        let d = [norm(v.focal) - norm(focal), 4.0 / v.aperture - 4.0 / aperture, 0.1 / v.distance - 0.1 / distance];
        d.iter().map(|x| x * x).sum::<f64>().sqrt()
    };
    let (mut sum, mut total, mut nearest) = ([0.0f64; 3], 0.0f64, f64::MAX);
    for v in &lens.calib.vignetting {
        let d = dist(v);
        if d < 0.0001 {
            return Some(*v);
        }
        nearest = nearest.min(d);
        let w = (1.0 / d.powf(3.5)).abs();
        for (s, k) in sum.iter_mut().zip(v.k) {
            *s += w * k;
        }
        total += w;
    }
    if nearest > 1.0 || total <= 0.0 || !total.is_finite() {
        return None;
    }
    Some(Vignetting { focal, aperture, distance, k: sum.map(|s| s / total) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lensfun::model::Calibration;

    macro_rules! assert_abs_diff_eq {
        ($a:expr, $b:expr, epsilon = $e:expr) => {{
            let (a, b): (f64, f64) = ($a, $b);
            assert!((a - b).abs() <= $e, "{a} vs {b}");
        }};
    }

    fn lens(calib: Calibration) -> Lens {
        Lens { maker: "T".into(), models: vec!["T 1".into()], mounts: vec!["M".into()], crop: 1.0, aspect: 1.5, calib }
    }

    fn pt(focal: f64, a: f64) -> Distortion {
        Distortion { focal, real_focal: None, model: DistModel::PtLens { a, b: 0.0, c: 0.0 } }
    }

    #[test]
    fn distortion_exact_edges_and_linear_middle() {
        let l = lens(Calibration { distortion: vec![pt(70.0, 0.4), pt(28.0, 0.0), pt(50.0, 0.2)], ..Calibration::default() });
        let at = |f: f64| match interpolate_distortion(&l, 1.0, f).expect("some").model {
            DistModel::PtLens { a, .. } => a,
            m => panic!("{m:?}"),
        };
        assert_abs_diff_eq!(at(50.0), 0.2, epsilon = 1e-12);
        assert_abs_diff_eq!(at(20.0), 0.0, epsilon = 1e-12);
        assert_abs_diff_eq!(at(100.0), 0.4, epsilon = 1e-12);
        // Equal tangents on both sides (hand computed): the midpoints.
        assert_abs_diff_eq!(at(39.0), 0.1, epsilon = 1e-12);
        assert_abs_diff_eq!(at(60.0), 0.3, epsilon = 1e-12);
        let d = interpolate_distortion(&l, 1.0, 60.0).expect("some");
        // The real focal length goes through the same spline: tangents (70-28)/2 and 70-50.
        assert_abs_diff_eq!(d.real_focal.expect("real"), 60.125, epsilon = 1e-9);
    }

    #[test]
    fn crop_ratio_rule() {
        let l = lens(Calibration { distortion: vec![pt(50.0, 0.2)], ..Calibration::default() });
        assert!(interpolate_distortion(&l, 1.0, 50.0).is_some());
        assert!(interpolate_distortion(&l, 1.6, 50.0).is_some(), "a crop body may use a full frame calibration");
        let mut crop = l.clone();
        crop.crop = 1.6;
        assert!(interpolate_distortion(&crop, 1.0, 50.0).is_none(), "but not the reverse");
    }

    #[test]
    fn tca_v_terms_are_plain_and_c_terms_scale_with_focal() {
        let p = |focal: f64, vr: f64, cr: f64| Tca { focal, model: TcaModel::Poly3 { vr, vb: 1.0, cr, cb: 0.0, br: 0.0, bb: 0.0 } };
        let l = lens(Calibration { tca: vec![p(20.0, 1.0, 0.002), p(40.0, 1.002, 0.001)], ..Calibration::default() });
        let Some(Tca { model: TcaModel::Poly3 { vr, cr, .. }, .. }) = interpolate_tca(&l, 1.0, 30.0) else { panic!("poly3") };
        assert_abs_diff_eq!(vr, 1.001, epsilon = 1e-12);
        // c * f goes 0.04 -> 0.04: constant, so c(30) = 0.04 / 30.
        assert_abs_diff_eq!(cr, 0.04 / 30.0, epsilon = 1e-12);
    }

    #[test]
    fn vignetting_idw_exact_and_between() {
        let v = |focal: f64, aperture: f64, k1: f64| Vignetting { focal, aperture, distance: 1000.0, k: [k1, 0.0, 0.0] };
        let l = lens(Calibration { vignetting: vec![v(28.0, 2.0, -0.8), v(28.0, 4.0, -0.4), v(70.0, 2.0, -0.6)], ..Calibration::default() });
        assert_abs_diff_eq!(interpolate_vignetting(&l, 1.0, 28.0, 2.0, 1000.0).expect("exact").k[0], -0.8, epsilon = 1e-12);
        let mid = interpolate_vignetting(&l, 1.0, 28.0, 2.8, 1000.0).expect("between").k[0];
        assert!((-0.8..-0.4).contains(&mid), "{mid}");
        // Far away from every calibration (1 / 0.1 apart in 4/aperture): nothing.
        assert!(interpolate_vignetting(&l, 1.0, 28.0, 0.5, 1000.0).is_none());
        assert!(interpolate_vignetting(&l, 1.0, 28.0, 0.0, 1000.0).is_none());
    }
}
