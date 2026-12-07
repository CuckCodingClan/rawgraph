//! Camera path smoothing and the uniform crop.

use super::Sim;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmoothFilter {
    Gaussian,
    SavitzkyGolay,
}

/// Gaussian (sigma = width / 4 frames, the series continued beyond its ends by point mirroring, so a trend
/// does not bend at the ends) or Savitzky-Golay (quadratic over `width` frames,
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
            // Point mirroring: beyond an end the series continues as `2 * v[end] - v[mirrored]`.
            fn ext(v: &[f64], i: i64) -> f64 {
                let last = v.len() as i64 - 1;
                if i < 0 {
                    2.0 * v[0] - ext(v, -i)
                } else if i > last {
                    2.0 * v[last as usize] - ext(v, 2 * last - i)
                } else {
                    v[i as usize]
                }
            }
            let at = |i: i64| ext(v, i);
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

/// The crop never goes below this factor of the picture (a smaller crop would throw most of it away); where the
/// frames would need more, the crop is limited and empty edges show instead.
pub const MIN_CROP: f64 = 0.5;

/// Largest centred-or-shifted crop of the picture's aspect ratio (`w / h`) that lies inside every corrected
/// frame, or `None` when not even a point is common to all of them.
fn solve_crop(corr: &[&Sim], aspect: f64) -> Option<Crop> {
    let (hw, hh) = if aspect >= 1.0 { (0.5, 0.5 / aspect) } else { (0.5 * aspect, 0.5) };
    let invs: Vec<Sim> = corr.iter().map(|c| c.inverse()).collect();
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
        return Some(Crop::FULL);
    }
    let first = feasible(0.0)?;
    let (mut lo, mut hi) = (0.0, 1.5);
    let mut best = Crop { cx: first[0], cy: first[1], k: 0.0 };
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
    Some(best)
}

fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    let m = v.len() / 2;
    if v.len() % 2 == 1 { v[m] } else { 0.5 * (v[m - 1] + v[m]) }
}

/// Indices of the corrections that lie far from all the others (a frame whose registration went wrong): their
/// distance from the median correction exceeds a robust threshold (median + 6 MAD, and at least 0.02 of the long
/// side). At most a tenth of the frames are ever named, the worst first.
fn outliers(corr: &[Sim]) -> Vec<usize> {
    if corr.len() < 5 {
        return Vec::new();
    }
    let col = |f: &dyn Fn(&Sim) -> f64| median(&mut corr.iter().map(f).collect::<Vec<_>>());
    let (mx, my, mr, ms) = (col(&|c| c.tx), col(&|c| c.ty), col(&|c| c.rot), col(&|c| c.scale.ln()));
    let dist: Vec<f64> = corr.iter().map(|c| (c.tx - mx).hypot(c.ty - my) + 0.5 * (c.rot - mr).abs() + 0.5 * (c.scale.ln() - ms).abs()).collect();
    let med = median(&mut dist.clone());
    let mad = median(&mut dist.iter().map(|d| (d - med).abs()).collect::<Vec<_>>());
    let limit = med + 6.0 * 1.4826 * mad + 0.02;
    let mut bad: Vec<usize> = (0..corr.len()).filter(|&i| dist[i] > limit).collect();
    bad.sort_by(|&a, &b| dist[b].total_cmp(&dist[a]));
    bad.truncate((corr.len() / 10).max(1));
    bad.sort_unstable();
    bad
}

/// The uniform crop of a sequence and what it cost.
#[derive(Clone, Debug, PartialEq)]
pub struct CropPlan {
    pub crop: Crop,
    /// Frames left out of the calculation because their correction is far from all the others.
    pub outliers: Vec<usize>,
    /// The frames would need a crop below [`MIN_CROP`]; the crop was limited to it and empty edges show.
    pub limited: bool,
    /// The factor the frames allow (0 when they have no common area at all).
    pub possible: f64,
}

/// The largest crop with the picture's aspect ratio (`w / h`) that lies inside every corrected frame (outliers
/// left out), never below [`MIN_CROP`]. A factor above 0.99999 (well under a pixel at any size) means no crop.
pub fn plan_crop(corr: &[Sim], aspect: f64) -> CropPlan {
    let bad = outliers(corr);
    let kept: Vec<&Sim> = corr.iter().enumerate().filter(|(i, _)| bad.binary_search(i).is_err()).map(|(_, c)| c).collect();
    let solved = solve_crop(&kept, aspect);
    let possible = solved.map_or(0.0, |c| c.k.min(1.0));
    let crop = match solved {
        Some(c) if c.k >= MIN_CROP => {
            if c.k > 0.99999 { Crop::FULL } else { c }
        }
        _ => {
            // Centre on where the frames' centres lie.
            let col = |f: &dyn Fn(&Sim) -> f64| median(&mut kept.iter().map(|c| f(c)).collect::<Vec<_>>());
            Crop { cx: col(&|c| c.tx), cy: col(&|c| c.ty), k: MIN_CROP }
        }
    };
    CropPlan { crop, outliers: bad, limited: possible < MIN_CROP, possible }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoothing_keeps_lines_and_reduces_noise() {
        let line: Vec<f64> = (0..50).map(|i| 0.3 * i as f64).collect();
        for f in [SmoothFilter::Gaussian, SmoothFilter::SavitzkyGolay] {
            let s = smooth(&line, 9, f);
            // Both reproduce a line exactly everywhere, the ends included (the Gaussian continues it by point mirroring).
            for i in 0..50 {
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
        let c = plan_crop(&corr, 1.5).crop;
        assert!((c.k - 0.9).abs() < 0.01, "{c:?}");
        assert!(c.cx.abs() < 0.01 && c.cy.abs() < 0.01);
        // One-sided shifts move the crop to the side that is valid everywhere.
        let one: Vec<Sim> = [0.0, 0.1].iter().map(|&t| Sim { tx: t, ..Sim::IDENTITY }).collect();
        let c = plan_crop(&one, 1.5).crop;
        assert!((c.k - 0.9).abs() < 0.01 && (c.cx - 0.05).abs() < 0.01, "{c:?}");
        // A rotation costs more than a pure shift of the same size.
        let rot = [Sim { rot: 0.1, ..Sim::IDENTITY }];
        assert!(plan_crop(&rot, 1.5).crop.k < 0.95);
    }

    #[test]
    fn outliers_leave_the_crop_and_a_hopeless_crop_is_limited() {
        let mut corr: Vec<Sim> = (0..40).map(|i| Sim { tx: 0.002 * ((i * 7) % 5) as f64 - 0.004, ..Sim::IDENTITY }).collect();
        let plain = plan_crop(&corr, 1.5);
        assert!(plain.outliers.is_empty() && !plain.limited && plain.crop.k > 0.95, "{plain:?}");
        // One frame whose registration failed badly.
        corr[17] = Sim { tx: 0.9, ..Sim::IDENTITY };
        let with = plan_crop(&corr, 1.5);
        assert_eq!(with.outliers, vec![17]);
        assert!(with.crop.k > 0.95 && !with.limited, "the outlier does not decide the crop: {with:?}");
        // Frames that really drift apart: limited to MIN_CROP, said so.
        let drift: Vec<Sim> = (0..40).map(|i| Sim { tx: 0.02 * i as f64, ..Sim::IDENTITY }).collect();
        let p = plan_crop(&drift, 1.5);
        assert!(p.limited && p.possible < MIN_CROP && (p.crop.k - MIN_CROP).abs() < 1e-9, "{p:?}");
        // No common area at all is reported the same way, not as a silent full picture.
        let apart = [Sim { tx: -2.0, ..Sim::IDENTITY }, Sim { tx: 2.0, ..Sim::IDENTITY }];
        let q = plan_crop(&apart, 1.5);
        assert!(q.limited && q.possible == 0.0 && q.crop.k == MIN_CROP, "{q:?}");
    }
}
