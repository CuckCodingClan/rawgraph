//! Camera path smoothing and the uniform crop.

use super::Sim;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmoothFilter {
    Gaussian,
    SavitzkyGolay,
}

/// Gaussian (sigma = width / 4 frames, ends mirrored) or Savitzky-Golay (quadratic over `width` frames,
/// the window slides inward at the ends) smoothing of a series.
pub fn smooth(v: &[f64], width: usize, filter: SmoothFilter) -> Vec<f64> {
    let n = v.len();
    if n < 3 || width < 3 {
        return v.to_vec();
    }
    match filter {
        SmoothFilter::Gaussian => {
            let sigma = width as f64 / 4.0;
            let half = (sigma * 3.0).ceil() as i64;
            let k: Vec<f64> = (-half..=half).map(|i| (-(i * i) as f64 / (2.0 * sigma * sigma)).exp()).collect();
            let at = |mut i: i64| {
                let n = n as i64;
                // Mirror at both ends, repeatedly for very short series.
                while i < 0 || i >= n {
                    i = if i < 0 { -i } else { 2 * (n - 1) - i };
                    if n == 1 {
                        return v[0];
                    }
                }
                v[i as usize]
            };
            (0..n as i64)
                .map(|i| {
                    let (mut s, mut w) = (0.0, 0.0);
                    for (j, kv) in k.iter().enumerate() {
                        s += kv * at(i + j as i64 - half);
                        w += kv;
                    }
                    s / w
                })
                .collect()
        }
        SmoothFilter::SavitzkyGolay => {
            let win = (width | 1).min(if n % 2 == 1 { n } else { n - 1 });
            let half = (win / 2) as i64;
            (0..n as i64)
                .map(|i| {
                    let lo = (i - half).clamp(0, n as i64 - win as i64);
                    // Fit a quadratic over lo..lo+win in local coordinate t = j - i and read it at 0.
                    let (mut s0, mut s1, mut s2, mut s3, mut s4) = (0.0, 0.0, 0.0, 0.0, 0.0);
                    let (mut b0, mut b1, mut b2) = (0.0, 0.0, 0.0);
                    for j in lo..lo + win as i64 {
                        let t = (j - i) as f64;
                        let y = v[j as usize];
                        s0 += 1.0;
                        s1 += t;
                        s2 += t * t;
                        s3 += t * t * t;
                        s4 += t * t * t * t;
                        b0 += y;
                        b1 += t * y;
                        b2 += t * t * y;
                    }
                    // Normal equations [[s0 s1 s2][s1 s2 s3][s2 s3 s4]] c = b; the value at t = 0 is c0.
                    let det = |m: [[f64; 3]; 3]| {
                        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
                            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
                    };
                    let d = det([[s0, s1, s2], [s1, s2, s3], [s2, s3, s4]]);
                    if d.abs() < 1e-12 {
                        return v[i as usize];
                    }
                    det([[b0, s1, s2], [b1, s2, s3], [b2, s3, s4]]) / d
                })
                .collect()
        }
    }
}

/// The smoothed camera path of absolute poses (translation, unwrapped rotation, log scale smoothed apart).
pub fn smooth_poses(poses: &[Sim], width: usize, filter: SmoothFilter) -> Vec<Sim> {
    let col = |f: &dyn Fn(&Sim) -> f64| poses.iter().map(f).collect::<Vec<_>>();
    let (tx, ty) = (smooth(&col(&|s| s.tx), width, filter), smooth(&col(&|s| s.ty), width, filter));
    let mut rot = col(&|s| s.rot);
    for i in 1..rot.len() {
        while rot[i] - rot[i - 1] > std::f64::consts::PI {
            rot[i] -= 2.0 * std::f64::consts::PI;
        }
        while rot[i] - rot[i - 1] < -std::f64::consts::PI {
            rot[i] += 2.0 * std::f64::consts::PI;
        }
    }
    let rot = smooth(&rot, width, filter);
    let ls = smooth(&col(&|s| s.scale.ln()), width, filter);
    (0..poses.len()).map(|i| Sim { tx: tx[i], ty: ty[i], rot: rot[i], scale: ls[i].exp() }).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathMode {
    /// Every frame is moved onto the reference.
    Fixed,
    /// Frames follow the smoothed path: only the shake is removed.
    Smoothed { width: usize, filter: SmoothFilter },
}

/// Per frame the similarity that maps frame coordinates to output coordinates, from the absolute poses
/// (`frame -> world`).
pub fn corrections(poses: &[Sim], mode: PathMode) -> Vec<Sim> {
    match mode {
        PathMode::Fixed => poses.to_vec(),
        PathMode::Smoothed { width, filter } => {
            let s = smooth_poses(poses, width, filter);
            poses.iter().zip(&s).map(|(p, s)| s.inverse().compose(p)).collect()
        }
    }
}

/// The crop rectangle of an aspect-locked uniform crop: centre and size as a factor `k` of the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crop {
    pub cx: f64,
    pub cy: f64,
    pub k: f64,
}

impl Crop {
    pub const FULL: Crop = Crop { cx: 0.0, cy: 0.0, k: 1.0 };
}

fn clip(poly: &[[f64; 2]], a: [f64; 2], r: f64) -> Vec<[f64; 2]> {
    // Keep a . x <= r.
    let inside = |p: [f64; 2]| a[0] * p[0] + a[1] * p[1] <= r + 1e-12;
    let mut out = Vec::new();
    for i in 0..poly.len() {
        let (p, q) = (poly[i], poly[(i + 1) % poly.len()]);
        let (pi, qi) = (inside(p), inside(q));
        if pi {
            out.push(p);
        }
        if pi != qi {
            let (dp, dq) = (a[0] * p[0] + a[1] * p[1] - r, a[0] * q[0] + a[1] * q[1] - r);
            let t = dp / (dp - dq);
            out.push([p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t]);
        }
    }
    out
}

/// Largest crop with the picture's aspect ratio (`w / h`) that lies inside every corrected frame.
pub fn unified_crop(corr: &[Sim], aspect: f64) -> Crop {
    let (hw, hh) = if aspect >= 1.0 { (0.5, 0.5 / aspect) } else { (0.5 * aspect, 0.5) };
    let invs: Vec<Sim> = corr.iter().map(Sim::inverse).collect();
    let feasible = |k: f64| -> Option<[f64; 2]> {
        let mut poly = vec![[-2.0, -2.0], [2.0, -2.0], [2.0, 2.0], [-2.0, 2.0]];
        for inv in &invs {
            let (c, s) = (inv.rot.cos() * inv.scale, inv.rot.sin() * inv.scale);
            // A = [[c, -s], [s, c]], b = inv(0).
            let b = [inv.tx, inv.ty];
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let d = [sx * hw * k, sy * hh * k];
                let ad = [c * d[0] - s * d[1], s * d[0] + c * d[1]];
                // -hw <= (A c0)_x + b_x + ad_x <= hw ; same for y.
                for (row, half) in [(0usize, hw), (1usize, hh)] {
                    let a = if row == 0 { [c, -s] } else { [s, c] };
                    poly = clip(&poly, a, half - b[row] - ad[row]);
                    poly = clip(&poly, [-a[0], -a[1]], half + b[row] + ad[row]);
                    if poly.is_empty() {
                        return None;
                    }
                }
            }
        }
        let n = poly.len() as f64;
        Some([poly.iter().map(|p| p[0]).sum::<f64>() / n, poly.iter().map(|p| p[1]).sum::<f64>() / n])
    };
    if corr.is_empty() {
        return Crop::FULL;
    }
    let (mut lo, mut hi) = (0.0, 1.5);
    let mut best = feasible(0.0).map(|c| Crop { cx: c[0], cy: c[1], k: 0.0 }).unwrap_or(Crop::FULL);
    for _ in 0..30 {
        let mid = 0.5 * (lo + hi);
        match feasible(mid) {
            Some(c) => {
                best = Crop { cx: c[0], cy: c[1], k: mid };
                lo = mid;
            }
            None => hi = mid,
        }
    }
    Crop { k: best.k.min(1.0), ..best }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoothing_keeps_lines_and_reduces_noise() {
        let line: Vec<f64> = (0..50).map(|i| 0.3 * i as f64).collect();
        for f in [SmoothFilter::Gaussian, SmoothFilter::SavitzkyGolay] {
            let s = smooth(&line, 9, f);
            // Savitzky-Golay reproduces a line exactly everywhere; the mirrored Gaussian bends only at the ends.
            let from = if f == SmoothFilter::SavitzkyGolay { 0 } else { 10 };
            for i in from..50 - from {
                assert!((s[i] - line[i]).abs() < 1e-6, "{f:?} {i}");
            }
        }
        let noisy: Vec<f64> = (0..200).map(|i| ((i * 7919 % 13) as f64 - 6.0) * 0.1).collect();
        for f in [SmoothFilter::Gaussian, SmoothFilter::SavitzkyGolay] {
            let var = |v: &[f64]| v.iter().map(|x| x * x).sum::<f64>() / v.len() as f64;
            assert!(var(&smooth(&noisy, 25, f)) < 0.2 * var(&noisy), "{f:?}");
        }
    }

    #[test]
    fn crop_of_shifted_frames() {
        // Frames shifted by up to 0.05 to either side leave a centred crop of about 0.9.
        let corr: Vec<Sim> = [-0.05, 0.0, 0.05].iter().map(|&t| Sim { tx: t, ..Sim::IDENTITY }).collect();
        let c = unified_crop(&corr, 1.5);
        assert!((c.k - 0.9).abs() < 0.01, "{c:?}");
        assert!(c.cx.abs() < 0.01 && c.cy.abs() < 0.01);
        // One-sided shifts move the crop to the side that is valid everywhere.
        let one: Vec<Sim> = [0.0, 0.1].iter().map(|&t| Sim { tx: t, ..Sim::IDENTITY }).collect();
        let c = unified_crop(&one, 1.5);
        assert!((c.k - 0.9).abs() < 0.01 && (c.cx - 0.05).abs() < 0.01, "{c:?}");
        // A rotation costs more than a pure shift of the same size.
        let rot = [Sim { rot: 0.1, ..Sim::IDENTITY }];
        assert!(unified_crop(&rot, 1.5).k < 0.95);
    }
}
