//! Interpolation of a scalar between keyframes, with optional smoothing.
//!
//! Keys are `(frame index, value)` pairs. Outside the first and last key the value is held.
//!
//! # Smoothing (decision)
//!
//! `smoothing` in 0..=1 blends the interpolated curve with a Gaussian-smoothed copy of itself
//! (sigma = `smoothing` x half the mean key spacing, ends mirrored). The smoothed copy is corrected
//! through the keys (the PCHIP of `base - smooth` at the keys is added), so **every keyframe is hit
//! exactly at every smoothing** and only the stretches between them are rounded off: the user's
//! keyframes stay the user's values. The result stays between the neighbouring keys (for
//! Catmull-Rom: inside the range the plain spline takes in that segment) and, for the modes with
//! monotone segments, monotone inside each segment. 0 is the plain interpolation.

use serde::{Deserialize, Serialize};

/// Kept for compatibility: keys used to be released above this smoothing. They are now pinned at
/// every smoothing (releasing them made the end frames jump), so this has no effect any more.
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

    /// The range the curve may take at `x`: the values of the two keys around it (the end key outside).
    fn bounds(&self, x: f64) -> (f64, f64) {
        let n = self.xs.len();
        if x <= self.xs[0] {
            return (self.ys[0], self.ys[0]);
        }
        if x >= self.xs[n - 1] {
            return (self.ys[n - 1], self.ys[n - 1]);
        }
        let k = self.xs.partition_point(|v| *v <= x) - 1;
        (self.ys[k].min(self.ys[k + 1]), self.ys[k].max(self.ys[k + 1]))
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
        let v = match self.interp {
            Interp::Hold => y0,
            Interp::Linear => y0 + (y1 - y0) * t,
            Interp::Ease => y0 + (y1 - y0) * smoothstep(t),
            Interp::CatmullRom | Interp::Pchip => {
                let (t2, t3) = (t * t, t * t * t);
                (2.0 * t3 - 3.0 * t2 + 1.0) * y0 + (t3 - 2.0 * t2 + t) * h * self.m[k] + (-2.0 * t3 + 3.0 * t2) * y1 + (t3 - t2) * h * self.m[k + 1]
            }
        };
        // Mired and log values must stay positive (they become kelvin / a quantity again): a spline
        // that swings out may not leave the range of its neighbours there.
        if self.interp == Interp::CatmullRom && matches!(self.scale, Scale::Mired | Scale::Log) {
            return v.clamp(y0.min(y1), y0.max(y1));
        }
        v
    }

    /// Gaussian-smoothed base at `i` (mirrored ends); `at(j)` is the base at frame `j`.
    fn smooth_at(i: usize, n: usize, kernel: &[f64], at: &dyn Fn(usize) -> f64) -> f64 {
        let radius = (kernel.len() / 2) as isize;
        let (mut sum, mut wsum) = (0.0, 0.0);
        for (k, w) in kernel.iter().enumerate() {
            sum += w * at(mirror(i as isize + k as isize - radius, n));
            wsum += w;
        }
        sum / wsum
    }

    fn kernel(sigma: f64) -> Vec<f64> {
        let radius = (sigma * 3.0).ceil() as isize;
        (-radius..=radius).map(|k| (-(k as f64).powi(2) / (2.0 * sigma * sigma)).exp()).collect()
    }

    /// Smoothing parameters: `Some((s, sigma))`, or `None` when the plain curve is meant.
    fn smoothing_params(&self, smoothing: f32, n: usize) -> Option<(f64, f64)> {
        let s = if smoothing.is_finite() { smoothing.clamp(0.0, 1.0) as f64 } else { 0.0 };
        let keys = self.xs.len();
        if s <= 0.0 || keys < 2 || n == 0 {
            return None;
        }
        let gap = (self.xs[keys - 1] - self.xs[0]) / (keys - 1) as f64;
        let sigma = s * gap * 0.5;
        if sigma < 1e-3 {
            return None;
        }
        Some((s, sigma))
    }

    /// The curve at every frame, smoothed when asked. Smoothing folds the Gaussian kernel once over the
    /// sampled curve (O(n * kernel)) and adds `D`, the PCHIP through the per-key differences
    /// `base - smooth`, so the keys keep their values and the curve does not pump around them. The
    /// result is blended with the plain curve, clamped to the segment's range and, for the modes whose
    /// segments are monotone, made monotone again inside every segment.
    fn series(&self, n: usize, smoothing: f32) -> Vec<f32> {
        let Some((s, sigma)) = self.smoothing_params(smoothing, n) else {
            return (0..n).map(|i| inverse(self.scale, self.base(i as f64))).collect();
        };
        let base: Vec<f64> = (0..n).map(|i| self.base(i as f64)).collect();
        let smooth = gaussian_mirrored(&base, sigma);
        let keys = self.xs.len();
        let diffs: Vec<f64> = (0..keys).map(|k| self.ys[k] - smooth[(self.xs[k] as usize).min(n - 1)]).collect();
        let correction = Curve { xs: self.xs.clone(), ys: diffs.clone(), m: tangents(&self.xs, &diffs, Interp::Pchip), interp: Interp::Pchip, scale: Scale::Linear };
        // Catmull-Rom may swing past its keys by design: there a segment's range is what the plain
        // spline takes in it (keys included), so smoothing keeps the overshoot instead of cutting it.
        let spline_range = |i: usize| -> (f64, f64) {
            let x = i as f64;
            if keys < 2 || x <= self.xs[0] || x >= self.xs[keys - 1] {
                return self.bounds(x);
            }
            let k = self.xs.partition_point(|v| *v <= x) - 1;
            let (a, b) = (self.xs[k] as usize, (self.xs[k + 1] as usize).min(n - 1));
            base[a..=b].iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(*v), hi.max(*v)))
        };
        let mut out: Vec<f64> = (0..n)
            .map(|i| {
                let smoothed = smooth[i] + correction.base(i as f64);
                let v = base[i] + (smoothed - base[i]) * s;
                let (lo, hi) = if self.interp == Interp::CatmullRom { spline_range(i) } else { self.bounds(i as f64) };
                v.clamp(lo, hi)
            })
            .collect();
        if matches!(self.interp, Interp::Linear | Interp::Hold | Interp::Ease | Interp::Pchip) {
            for k in 0..keys - 1 {
                let (a, b) = (self.xs[k] as usize, (self.xs[k + 1] as usize).min(n - 1));
                let rising = self.ys[k + 1] >= self.ys[k];
                for i in a + 1..=b.max(a) {
                    if i < n {
                        out[i] = if rising { out[i].max(out[i - 1]) } else { out[i].min(out[i - 1]) };
                    }
                }
                // Do not let the running extreme overshoot the end key of the segment.
                let (lo, hi) = (self.ys[k].min(self.ys[k + 1]), self.ys[k].max(self.ys[k + 1]));
                for v in &mut out[a.min(n - 1)..=b] {
                    *v = v.clamp(lo, hi);
                }
            }
        }
        out.into_iter().map(|y| inverse(self.scale, y)).collect()
    }
}

/// Gaussian smoothing with mirrored ends. Small sigmas fold the exact kernel; from sigma 4 on three
/// running box filters of matching variance stand in for it, so the cost is O(n) whatever the sigma
/// (a wide kernel over thousands of frames would otherwise cost seconds per evaluation).
fn gaussian_mirrored(values: &[f64], sigma: f64) -> Vec<f64> {
    let n = values.len();
    if sigma < 4.0 {
        let kernel = Curve::kernel(sigma);
        let at = |j: usize| values[j];
        return (0..n).map(|i| Curve::smooth_at(i, n, &kernel, &at)).collect();
    }
    // Three boxes of half-width r have variance 3 * ((2r+1)^2 - 1) / 12 = r (r + 1).
    let r = ((0.25 + sigma * sigma).sqrt() - 0.5).round().max(1.0) as usize;
    let mut cur = values.to_vec();
    for _ in 0..3 {
        cur = box_mirrored(&cur, r);
    }
    cur
}

/// Running mean over `2r + 1` frames, the ends mirrored (any r).
fn box_mirrored(values: &[f64], r: usize) -> Vec<f64> {
    let n = values.len();
    let ri = r as isize;
    let at = |i: isize| values[mirror(i, n)];
    let width = (2 * r + 1) as f64;
    let mut sum: f64 = (-ri..=ri).map(at).sum();
    let mut out = Vec::with_capacity(n);
    for i in 0..n as isize {
        out.push(sum / width);
        sum += at(i + ri + 1) - at(i - ri);
    }
    out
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
/// sorted; an empty list gives 0. With smoothing this builds the whole [`series`] (O(n * kernel)).
pub fn sample(keys: &[(usize, f32)], n: usize, idx: usize, interp: Interp, scale: Scale, smoothing: f32) -> f32 {
    if keys.is_empty() {
        return 0.0;
    }
    let c = Curve::new(keys, interp, scale);
    let i = idx.min(n.saturating_sub(1));
    if c.smoothing_params(smoothing, n).is_none() {
        return inverse(c.scale, c.base(i as f64));
    }
    // Smoothing needs the whole curve; callers that sample many frames should use `series` once.
    c.series(n, smoothing)[i]
}

/// The curve at every frame `0..n`.
pub fn series(keys: &[(usize, f32)], n: usize, interp: Interp, scale: Scale, smoothing: f32) -> Vec<f32> {
    if keys.is_empty() {
        return vec![0.0; n];
    }
    Curve::new(keys, interp, scale).series(n, smoothing)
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
        assert!((smooth - plain).abs() > 1e-3 && smooth <= 10.0, "{smooth} {plain}");
        assert!((sample(&k, 41, 20, Interp::Linear, Scale::Linear, 0.8) - 10.0).abs() < 1e-4);
        // Even full smoothing keeps the key (releasing it made the end frames jump).
        assert!((sample(&k, 41, 20, Interp::Linear, Scale::Linear, 1.0) - 10.0).abs() < 1e-4);
        let full = sample(&k, 41, 19, Interp::Linear, Scale::Linear, 1.0);
        assert!((full - plain).abs() > 1e-3 && full <= 10.0, "{full} {plain}");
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

    #[test]
    fn monotone_stays_monotone_with_smoothing() {
        for keys in [vec![(0usize, 0.0f32), (100, 2.0), (200, 2.0), (300, 2.0)], vec![(0, 0.0), (50, 0.1), (60, 5.0), (140, 5.2), (300, 9.0)], vec![(0, 9.0), (80, 3.0), (150, 3.0), (300, -1.0)]] {
            let rising = keys.last().unwrap().1 > keys[0].1;
            for interp in Interp::ALL {
                for smoothing in [0.1f32, 0.5, 0.9, 0.97, 1.0] {
                    let s = series(&keys, 301, interp, Scale::Linear, smoothing);
                    // Catmull-Rom may swing as far as the plain spline does; the others stay inside the keys.
                    let range = if interp == Interp::CatmullRom { series(&keys, 301, interp, Scale::Linear, 0.0) } else { keys.iter().map(|k| k.1).collect() };
                    let lo = range.iter().copied().fold(f32::MAX, f32::min);
                    let hi = range.iter().copied().fold(f32::MIN, f32::max);
                    assert!(s.iter().all(|v| *v >= lo - 1e-4 && *v <= hi + 1e-4), "{interp:?} {smoothing}");
                    if matches!(interp, Interp::Linear | Interp::Pchip | Interp::Ease | Interp::Hold) {
                        let ok = s.windows(2).all(|w| if rising { w[1] >= w[0] - 1e-3 } else { w[1] <= w[0] + 1e-3 });
                        assert!(ok, "{interp:?} s={smoothing} not monotone: {:?}", &s[95..125]);
                    }
                }
            }
        }
    }

    #[test]
    fn smoothing_does_not_pump_after_a_key() {
        let k = [(0usize, 0.0f32), (100, 2.0), (200, 2.0), (300, 2.0)];
        let s = series(&k, 301, Interp::Pchip, Scale::Linear, 0.9);
        assert!(s[101..].iter().all(|v| *v <= 2.0 + 1e-4), "{}", s[101..].iter().cloned().fold(0.0, f32::max));
        assert!((s[100] - 2.0).abs() < 1e-4);
    }

    #[test]
    fn catmull_rom_on_mired_never_goes_negative() {
        let k = [(0usize, 2000.0f32), (2, 20000.0), (4, 2000.0), (6, 25000.0), (8, 2000.0)];
        for smoothing in [0.0f32, 0.5, 1.0] {
            let s = series(&k, 9, Interp::CatmullRom, Scale::Mired, smoothing);
            assert!(s.iter().all(|v| v.is_finite() && *v >= 1999.0 && *v <= 25001.0), "{s:?}");
        }
        let k = [(0usize, 1.0f32), (1, 1000.0), (2, 1.0)];
        assert!(series(&k, 3, Interp::CatmullRom, Scale::Log, 0.0).iter().all(|v| *v >= 1.0 - 1e-5));
    }
    #[test]
    fn strong_smoothing_does_not_jump_at_the_ends_or_keys() {
        // Fable R2 B2: with the pin released, frame 0 stayed on the key while frame 1 jumped.
        for keys in [vec![(0, 0.0), (100, 4.0), (200, 5.0)], vec![(0, 0.0), (100, 1.0), (200, 5.0)], vec![(0, 0.0), (50, 0.1), (60, 5.0), (140, 5.2), (300, 9.0)]] {
            let n = keys.last().unwrap().0 + 1;
            for interp in Interp::ALL {
                for s in [0.9_f32, 0.96, 0.975, 1.0] {
                    let plain = series(&keys, n, interp, Scale::Linear, 0.0);
                    let out = series(&keys, n, interp, Scale::Linear, s);
                    let plain_step = plain.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0_f32, f32::max);
                    let step = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0_f32, f32::max);
                    assert!(step <= 2.0 * plain_step + 1e-3, "{interp:?} s={s}: step {step} > plain {plain_step}");
                    for (x, y) in &keys {
                        assert!((out[*x] - y).abs() < 1e-4, "{interp:?} s={s}: key {x} {} != {y}", out[*x]);
                    }
                }
            }
        }
    }

    #[test]
    fn catmull_rom_keeps_its_overshoot_when_smoothed_a_little() {
        // Fable R2 S2: a tiny smoothing must not cut the spline's swing off.
        let keys = [(0, 0.0), (100, 0.0), (200, 10.0), (300, 10.0)];
        let plain = series(&keys, 301, Interp::CatmullRom, Scale::Linear, 0.0);
        let a_little = series(&keys, 301, Interp::CatmullRom, Scale::Linear, 0.005);
        let diff = plain.iter().zip(&a_little).map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
        assert!(diff < 0.05, "a smoothing step of 0.005 moved the curve by {diff}");
    }

    #[test]
    fn wide_smoothing_is_fast_and_close_to_the_exact_gaussian() {
        // Fable R2 S1: 2 keys over 5000 frames at smoothing 1 cost over 100 ms per evaluation.
        let keys = [(0usize, 0.0f32), (4999, 4.0)];
        let t = std::time::Instant::now();
        let s = series(&keys, 5000, Interp::Ease, Scale::Linear, 1.0);
        assert!(t.elapsed().as_millis() < 200, "{:?}", t.elapsed());
        assert!((s[0] - 0.0).abs() < 1e-4 && (s[4999] - 4.0).abs() < 1e-4);
        // The box approximation stays close to the exact kernel.
        let ramp: Vec<f64> = (0..400).map(|i| ((i as f64) / 40.0).sin()).collect();
        let kernel = Curve::kernel(12.0);
        let at = |j: usize| ramp[j];
        let exact: Vec<f64> = (0..400).map(|i| Curve::smooth_at(i, 400, &kernel, &at)).collect();
        let approx = gaussian_mirrored(&ramp, 12.0);
        let err = exact.iter().zip(&approx).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        assert!(err < 0.02, "{err}");
    }

}
