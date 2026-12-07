//! Interpolation of a scalar between keyframes, with optional smoothing.
//!
//! Keys are `(frame index, value)` pairs. Outside the first and last key the value is held.
//!
//! # Smoothing (decision)
//!
//! `smoothing` in 0..=1 blends the interpolated curve with a Gaussian-smoothed copy of itself
//! (sigma = `smoothing` x half the mean key spacing, ends mirrored). The blend weight is
//! `smoothing x taper`, where the taper is 0 at a keyframe and rises (smoothstep) to 1 one sigma
//! away. So for `smoothing <= 0.95` ([`SMOOTHING_RELEASE_FROM`]) **every keyframe is hit exactly**
//! and only the stretches between them are rounded off (the user's keyframes stay the user's
//! values). Over 0.95..1.0 the pin fades out, so at exactly 1.0 the whole curve is smoothed, keys
//! included, without a jump in the slider. 0 is the plain interpolation.

use serde::{Deserialize, Serialize};

/// Above this smoothing the exact-keyframe pin fades out (see the module docs).
pub const SMOOTHING_RELEASE_FROM: f32 = 0.95;

/// How values run between two keyframes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Interp {
    /// Straight line.
    Linear,
    /// Step: the value of the previous keyframe.
    Hold,
    /// Smoothstep between neighbours (flat at each key).
    Ease,
    /// Catmull-Rom spline: smooth, may overshoot.
    CatmullRom,
    /// Monotone cubic (PCHIP, Fritsch-Carlson): smooth and never overshoots the key values.
    #[default]
    Pchip,
}

impl Interp {
    pub const ALL: [Interp; 5] = [Interp::Linear, Interp::Hold, Interp::Ease, Interp::CatmullRom, Interp::Pchip];

    pub fn label(self) -> &'static str {
        match self {
            Interp::Linear => "Linear",
            Interp::Hold => "Hold",
            Interp::Ease => "Ease",
            Interp::CatmullRom => "Catmull-Rom",
            Interp::Pchip => "Smooth (monotone)",
        }
    }
}

/// The axis a parameter is interpolated on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Scale {
    #[default]
    Linear,
    /// The value is already in EV (stops): linear in EV is geometric in light.
    Ev,
    /// Colour temperature in kelvin, interpolated in mired (1e6 / K). Falls back to linear if a key is not positive.
    Mired,
    /// Positive quantity interpolated geometrically (natural log). Falls back to linear if a key is not positive.
    Log,
}

impl Scale {
    /// Scale for a parameter from its unit and logarithmic slider hint: kelvin -> mired, EV -> EV,
    /// logarithmic sliders -> log, everything else linear.
    pub fn for_param(unit: &str, logarithmic: bool) -> Scale {
        match unit {
            "K" => Scale::Mired,
            "EV" => Scale::Ev,
            _ if logarithmic => Scale::Log,
            _ => Scale::Linear,
        }
    }

    fn forward(self, keys: &[(usize, f32)]) -> (Vec<f64>, Scale) {
        let positive = keys.iter().all(|k| k.1 > 0.0 && k.1.is_finite());
        match self {
            Scale::Mired if positive => (keys.iter().map(|k| 1.0e6 / k.1 as f64).collect(), Scale::Mired),
            Scale::Log if positive => (keys.iter().map(|k| (k.1 as f64).ln()).collect(), Scale::Log),
            _ => (keys.iter().map(|k| k.1 as f64).collect(), Scale::Linear),
        }
    }
}

fn inverse(scale: Scale, y: f64) -> f32 {
    (match scale {
        Scale::Mired => 1.0e6 / y,
        Scale::Log => y.exp(),
        _ => y,
    }) as f32
}

struct Curve {
    xs: Vec<f64>,
    ys: Vec<f64>,
    m: Vec<f64>,
    interp: Interp,
    scale: Scale,
}

fn smoothstep(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Curve {
    fn new(keys: &[(usize, f32)], interp: Interp, scale: Scale) -> Curve {
        // Sorted by index; a repeated index keeps the last value.
        let mut k: Vec<(usize, f32)> = Vec::with_capacity(keys.len());
        let mut sorted = keys.to_vec();
        sorted.sort_by_key(|p| p.0);
        for p in sorted {
            match k.last_mut() {
                Some(l) if l.0 == p.0 => *l = p,
                _ => k.push(p),
            }
        }
        let (ys, scale) = scale.forward(&k);
        let xs: Vec<f64> = k.iter().map(|p| p.0 as f64).collect();
        let m = tangents(&xs, &ys, interp);
        Curve { xs, ys, m, interp, scale }
    }

    fn base(&self, x: f64) -> f64 {
        let n = self.xs.len();
        if n == 1 || x <= self.xs[0] {
            return self.ys[0];
        }
        if x >= self.xs[n - 1] {
            return self.ys[n - 1];
        }
        let k = self.xs.partition_point(|v| *v <= x) - 1;
        let (x0, x1, y0, y1) = (self.xs[k], self.xs[k + 1], self.ys[k], self.ys[k + 1]);
        let h = x1 - x0;
        let t = (x - x0) / h;
        match self.interp {
            Interp::Hold => y0,
            Interp::Linear => y0 + (y1 - y0) * t,
            Interp::Ease => y0 + (y1 - y0) * smoothstep(t),
            Interp::CatmullRom | Interp::Pchip => {
                let (t2, t3) = (t * t, t * t * t);
                (2.0 * t3 - 3.0 * t2 + 1.0) * y0 + (t3 - 2.0 * t2 + t) * h * self.m[k] + (-2.0 * t3 + 3.0 * t2) * y1 + (t3 - t2) * h * self.m[k + 1]
            }
        }
    }

    fn value(&self, idx: usize, n: usize, smoothing: f32) -> f32 {
        let s = if smoothing.is_finite() { smoothing.clamp(0.0, 1.0) as f64 } else { 0.0 };
        let keys = self.xs.len();
        if s <= 0.0 || keys < 2 {
            return inverse(self.scale, self.base(idx as f64));
        }
        let gap = (self.xs[keys - 1] - self.xs[0]) / (keys - 1) as f64;
        let sigma = s * gap * 0.5;
        let base = self.base(idx as f64);
        if sigma < 1e-3 || n == 0 {
            return inverse(self.scale, base);
        }
        let radius = (sigma * 3.0).ceil() as isize;
        let (mut sum, mut wsum) = (0.0, 0.0);
        for k in -radius..=radius {
            let w = (-(k as f64).powi(2) / (2.0 * sigma * sigma)).exp();
            let j = mirror(idx as isize + k, n);
            sum += w * self.base(j as f64);
            wsum += w;
        }
        let smooth = sum / wsum;
        let dist = {
            let p = self.xs.partition_point(|v| *v < idx as f64);
            let a = if p < keys { (self.xs[p] - idx as f64).abs() } else { f64::MAX };
            let b = if p > 0 { (idx as f64 - self.xs[p - 1]).abs() } else { f64::MAX };
            a.min(b)
        };
        let pin = ((1.0 - s) / (1.0 - SMOOTHING_RELEASE_FROM as f64)).clamp(0.0, 1.0);
        let taper = 1.0 + (smoothstep(dist / sigma) - 1.0) * pin;
        inverse(self.scale, base + (smooth - base) * s * taper)
    }
}

fn mirror(i: isize, n: usize) -> usize {
    let n = n as isize;
    let m = i.rem_euclid(2 * n);
    (if m < n { m } else { 2 * n - 1 - m }) as usize
}

/// Tangents (dy/dx) at the keys for the cubic modes.
fn tangents(xs: &[f64], ys: &[f64], interp: Interp) -> Vec<f64> {
    let n = xs.len();
    if n < 2 || !matches!(interp, Interp::CatmullRom | Interp::Pchip) {
        return vec![0.0; n];
    }
    let d: Vec<f64> = (0..n - 1).map(|k| (ys[k + 1] - ys[k]) / (xs[k + 1] - xs[k])).collect();
    let mut m = vec![0.0; n];
    m[0] = d[0];
    m[n - 1] = d[n - 2];
    for k in 1..n - 1 {
        m[k] = (ys[k + 1] - ys[k - 1]) / (xs[k + 1] - xs[k - 1]);
    }
    if interp == Interp::Pchip {
        // Fritsch-Carlson: flat where the data is flat, and keep (alpha, beta) inside the radius-3 circle.
        for k in 0..n - 1 {
            if d[k] == 0.0 {
                m[k] = 0.0;
                m[k + 1] = 0.0;
                continue;
            }
            let (mut a, mut b) = (m[k] / d[k], m[k + 1] / d[k]);
            if a < 0.0 {
                a = 0.0;
            }
            if b < 0.0 {
                b = 0.0;
            }
            let r = a * a + b * b;
            if r > 9.0 {
                let tau = 3.0 / r.sqrt();
                a *= tau;
                b *= tau;
            }
            m[k] = a * d[k];
            m[k + 1] = b * d[k];
        }
    }
    m
}

/// Value of the curve through `keys` at frame `idx` of a sequence of `n` frames. `keys` need not be
/// sorted; an empty list gives 0.
pub fn sample(keys: &[(usize, f32)], n: usize, idx: usize, interp: Interp, scale: Scale, smoothing: f32) -> f32 {
    if keys.is_empty() {
        return 0.0;
    }
    Curve::new(keys, interp, scale).value(idx.min(n.saturating_sub(1)), n, smoothing)
}

/// The curve at every frame `0..n`.
pub fn series(keys: &[(usize, f32)], n: usize, interp: Interp, scale: Scale, smoothing: f32) -> Vec<f32> {
    if keys.is_empty() {
        return vec![0.0; n];
    }
    let c = Curve::new(keys, interp, scale);
    (0..n).map(|i| c.value(i, n, smoothing)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: [(usize, f32); 4] = [(0, 0.0), (10, 4.0), (20, 1.0), (40, 3.0)];

    #[test]
    fn every_mode_hits_the_keys() {
        for interp in Interp::ALL {
            for smoothing in [0.0, 0.3, 0.9] {
                for (i, v) in KEYS {
                    let got = sample(&KEYS, 41, i, interp, Scale::Linear, smoothing);
                    assert!((got - v).abs() < 1e-4, "{interp:?} s={smoothing} at {i}: {got}");
                }
            }
        }
    }

    #[test]
    fn linear_hold_ease_basics() {
        let k = [(0, 0.0), (10, 10.0)];
        assert_eq!(sample(&k, 11, 5, Interp::Linear, Scale::Linear, 0.0), 5.0);
        assert_eq!(sample(&k, 11, 9, Interp::Hold, Scale::Linear, 0.0), 0.0);
        assert_eq!(sample(&k, 11, 10, Interp::Hold, Scale::Linear, 0.0), 10.0);
        assert!((sample(&k, 11, 5, Interp::Ease, Scale::Linear, 0.0) - 5.0).abs() < 1e-5);
        assert!(sample(&k, 11, 2, Interp::Ease, Scale::Linear, 0.0) < 2.0);
        assert!(sample(&k, 11, 8, Interp::Ease, Scale::Linear, 0.0) > 8.0);
    }

    #[test]
    fn outside_the_keys_the_value_is_held() {
        let k = [(5, 1.0), (15, 3.0)];
        for interp in Interp::ALL {
            assert_eq!(sample(&k, 30, 0, interp, Scale::Linear, 0.0), 1.0);
            assert_eq!(sample(&k, 30, 29, interp, Scale::Linear, 0.0), 3.0);
        }
    }

    #[test]
    fn pchip_never_overshoots_catmull_rom_does() {
        let k = [(0, 0.0), (10, 0.0), (12, 10.0), (22, 10.0)];
        let (mut pmin, mut pmax, mut cmax) = (f32::MAX, f32::MIN, f32::MIN);
        for i in 0..=22 {
            let p = sample(&k, 23, i, Interp::Pchip, Scale::Linear, 0.0);
            pmin = pmin.min(p);
            pmax = pmax.max(p);
            cmax = cmax.max(sample(&k, 23, i, Interp::CatmullRom, Scale::Linear, 0.0));
        }
        assert!(pmin >= -1e-5 && pmax <= 10.0 + 1e-5, "{pmin} {pmax}");
        assert!(cmax > 10.0);
    }

    #[test]
    fn pchip_is_monotone_on_monotone_data() {
        let k = [(0, 0.0), (3, 0.1), (4, 5.0), (12, 5.2), (30, 9.0)];
        let s = series(&k, 31, Interp::Pchip, Scale::Linear, 0.0);
        assert!(s.windows(2).all(|w| w[1] >= w[0] - 1e-5), "{s:?}");
    }

    #[test]
    fn mired_and_log_scales() {
        let k = [(0, 2000.0), (10, 10000.0)];
        let mid = sample(&k, 11, 5, Interp::Linear, Scale::Mired, 0.0);
        assert!((mid - 1.0e6 / 300.0).abs() < 0.5, "{mid}");
        let lin = sample(&k, 11, 5, Interp::Linear, Scale::Linear, 0.0);
        assert!((lin - 6000.0).abs() < 0.1);
        let g = sample(&[(0, 1.0), (10, 100.0)], 11, 5, Interp::Linear, Scale::Log, 0.0);
        assert!((g - 10.0).abs() < 1e-3);
        // Non-positive keys fall back to linear instead of producing NaN.
        let f = sample(&[(0, -1.0), (10, 1.0)], 11, 5, Interp::Linear, Scale::Log, 0.0);
        assert!(f.abs() < 1e-6);
        let ev = sample(&[(0, 0.0), (10, 2.0)], 11, 5, Interp::Linear, Scale::Ev, 0.0);
        assert!((ev - 1.0).abs() < 1e-6);
    }

    #[test]
    fn scale_from_param_spec() {
        assert_eq!(Scale::for_param("K", true), Scale::Mired);
        assert_eq!(Scale::for_param("EV", false), Scale::Ev);
        assert_eq!(Scale::for_param("px", true), Scale::Log);
        assert_eq!(Scale::for_param("", false), Scale::Linear);
    }

    #[test]
    fn smoothing_rounds_corners_but_not_keys() {
        let k = [(0, 0.0), (20, 10.0), (40, 0.0)];
        let plain = sample(&k, 41, 19, Interp::Linear, Scale::Linear, 0.0);
        let smooth = sample(&k, 41, 19, Interp::Linear, Scale::Linear, 0.8);
        assert!(smooth < plain, "{smooth} {plain}");
        assert!((sample(&k, 41, 20, Interp::Linear, Scale::Linear, 0.8) - 10.0).abs() < 1e-4);
        // Full smoothing may move the key itself.
        assert!(sample(&k, 41, 20, Interp::Linear, Scale::Linear, 1.0) < 9.9);
        // Continuity of the slider near 1.
        let a = sample(&k, 41, 20, Interp::Linear, Scale::Linear, 0.99);
        let b = sample(&k, 41, 20, Interp::Linear, Scale::Linear, 1.0);
        assert!((a - b).abs() < 1.5, "{a} {b}");
    }

    #[test]
    fn series_matches_sample_and_handles_edges() {
        let s = series(&KEYS, 41, Interp::Pchip, Scale::Linear, 0.5);
        assert_eq!(s.len(), 41);
        for i in [0usize, 7, 20, 33, 40] {
            assert_eq!(s[i], sample(&KEYS, 41, i, Interp::Pchip, Scale::Linear, 0.5));
        }
        assert_eq!(series(&[], 3, Interp::Linear, Scale::Linear, 0.0), vec![0.0; 3]);
        assert_eq!(series(&[(2, 7.0)], 4, Interp::Pchip, Scale::Linear, 1.0), vec![7.0; 4]);
        // Unsorted and repeated keys.
        let u = sample(&[(10, 2.0), (0, 0.0), (10, 4.0)], 11, 10, Interp::Linear, Scale::Linear, 0.0);
        assert_eq!(u, 4.0);
        assert!(sample(&KEYS, 41, 3, Interp::Linear, Scale::Linear, f32::NAN).is_finite());
        assert_eq!(sample(&KEYS, 41, 3, Interp::Linear, Scale::Linear, -3.0), sample(&KEYS, 41, 3, Interp::Linear, Scale::Linear, 0.0));
    }

    #[test]
    fn serde_names_are_stable() {
        assert_eq!(serde_json::to_string(&Interp::CatmullRom).unwrap(), "\"CatmullRom\"");
        assert_eq!(serde_json::from_str::<Interp>("\"Pchip\"").unwrap(), Interp::Pchip);
        assert_eq!(Interp::default(), Interp::Pchip);
    }
}
