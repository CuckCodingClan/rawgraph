//! Point tracking (normalised cross-correlation search plus Lucas-Kanade refinement), corner detection,
//! robust similarity fitting and line tracking on 8-bit analysis planes.

use super::gray::{Gray, Roi, SmallGray};
use super::Sim;

pub const PATCH_HALF: i32 = 7;

impl SmallGray {
    #[inline]
    fn get(&self, x: i32, y: i32) -> f32 {
        let x = x.clamp(0, self.w as i32 - 1) as usize;
        let y = y.clamp(0, self.h as i32 - 1) as usize;
        self.d[y * self.w + x] as f32 * (1.0 / 255.0)
    }

    /// Bilinear sample at pixel-centre index coordinates.
    #[inline]
    pub fn sample(&self, x: f32, y: f32) -> f32 {
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i32, y0 as i32);
        let top = self.get(x0, y0) + (self.get(x0 + 1, y0) - self.get(x0, y0)) * fx;
        let bot = self.get(x0, y0 + 1) + (self.get(x0 + 1, y0 + 1) - self.get(x0, y0 + 1)) * fx;
        top + (bot - top) * fy
    }
}

/// A zero-mean, unit-variance patch (`None` when it is flat).
fn patch(img: &SmallGray, cx: f32, cy: f32) -> Option<Vec<f32>> {
    let n = (2 * PATCH_HALF + 1) as usize;
    let mut v = Vec::with_capacity(n * n);
    for j in -PATCH_HALF..=PATCH_HALF {
        for i in -PATCH_HALF..=PATCH_HALF {
            v.push(img.sample(cx + i as f32, cy + j as f32));
        }
    }
    normalise(&mut v).then_some(v)
}

fn normalise(v: &mut [f32]) -> bool {
    let n = v.len() as f32;
    let mean = v.iter().sum::<f32>() / n;
    let var = v.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / n;
    if var < 1e-5 {
        return false;
    }
    let inv = 1.0 / var.sqrt();
    v.iter_mut().for_each(|x| *x = (*x - mean) * inv);
    true
}

fn ncc_at(tpl: &[f32], img: &SmallGray, cx: f32, cy: f32) -> f32 {
    match patch(img, cx, cy) {
        Some(p) => tpl.iter().zip(&p).map(|(a, b)| a * b).sum::<f32>() / tpl.len() as f32,
        None => 0.0,
    }
}

/// Finds the template (taken around `(tx, ty)` of `from`) in `to` near `(px, py)`: integer NCC search
/// over `+-search` pixels, then Lucas-Kanade refinement. Returns the position and its correlation.
pub fn match_patch(from: &SmallGray, tx: f32, ty: f32, to: &SmallGray, px: f32, py: f32, search: i32) -> Option<([f32; 2], f32)> {
    let tpl = patch(from, tx, ty)?;
    let n = (2 * PATCH_HALF + 1) as usize;
    let (bx, by) = (px.round() as i32, py.round() as i32);
    let mut best = (-2.0f32, bx, by);
    let mut cur = vec![0.0f32; n * n];
    for dy in -search..=search {
        for dx in -search..=search {
            let (cx, cy) = (bx + dx, by + dy);
            let mut k = 0;
            for j in -PATCH_HALF..=PATCH_HALF {
                for i in -PATCH_HALF..=PATCH_HALF {
                    cur[k] = to.get(cx + i, cy + j);
                    k += 1;
                }
            }
            if normalise(&mut cur) {
                let s = tpl.iter().zip(&cur).map(|(a, b)| a * b).sum::<f32>() / cur.len() as f32;
                if s > best.0 {
                    best = (s, cx, cy);
                }
            }
        }
    }
    if best.0 < 0.2 {
        return None;
    }
    // Lucas-Kanade on the translation.
    let (mut x, mut y) = (best.1 as f32, best.2 as f32);
    for _ in 0..8 {
        let mut vals = Vec::with_capacity(n * n);
        let (mut gxs, mut gys) = (Vec::with_capacity(n * n), Vec::with_capacity(n * n));
        for j in -PATCH_HALF..=PATCH_HALF {
            for i in -PATCH_HALF..=PATCH_HALF {
                let (sx, sy) = (x + i as f32, y + j as f32);
                vals.push(to.sample(sx, sy));
                gxs.push(0.5 * (to.sample(sx + 1.0, sy) - to.sample(sx - 1.0, sy)));
                gys.push(0.5 * (to.sample(sx, sy + 1.0) - to.sample(sx, sy - 1.0)));
            }
        }
        let m = vals.iter().sum::<f32>() / vals.len() as f32;
        let var = vals.iter().map(|v| (v - m) * (v - m)).sum::<f32>() / vals.len() as f32;
        if var < 1e-5 {
            break;
        }
        let sd = var.sqrt();
        let (mut hxx, mut hxy, mut hyy, mut bx2, mut by2) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for k in 0..vals.len() {
            let r = ((vals[k] - m) / sd - tpl[k]) as f64;
            let (gx, gy) = (gxs[k] as f64 / sd as f64, gys[k] as f64 / sd as f64);
            hxx += gx * gx;
            hxy += gx * gy;
            hyy += gy * gy;
            bx2 -= gx * r;
            by2 -= gy * r;
        }
        let det = hxx * hyy - hxy * hxy;
        if det.abs() < 1e-9 {
            break;
        }
        let (dx, dy) = ((bx2 * hyy - by2 * hxy) / det, (by2 * hxx - bx2 * hxy) / det);
        let (dx, dy) = (dx.clamp(-1.5, 1.5) as f32, dy.clamp(-1.5, 1.5) as f32);
        x += dx;
        y += dy;
        if dx.abs().max(dy.abs()) < 0.01 || (x - best.1 as f32).abs() > 2.5 || (y - best.2 as f32).abs() > 2.5 {
            break;
        }
    }
    if (x - best.1 as f32).abs() > 2.5 || (y - best.2 as f32).abs() > 2.5 {
        x = best.1 as f32;
        y = best.2 as f32;
    }
    Some(([x, y], ncc_at(&tpl, to, x, y)))
}

/// Up to `n` well spread corner points (Harris) inside `roi`, as pixel coordinates of `g`.
pub fn detect_corners(g: &Gray, roi: Roi, n: usize) -> Vec<[f32; 2]> {
    if n == 0 {
        return Vec::new();
    }
    let (x0, y0, x1, y1) = roi.px(g.w, g.h);
    let margin = (PATCH_HALF + 6) as usize;
    let (x0, y0, x1, y1) = (x0.max(margin), y0.max(margin), x1.min(g.w.saturating_sub(margin)), y1.min(g.h.saturating_sub(margin)));
    if x1 <= x0 + 4 || y1 <= y0 + 4 {
        return Vec::new();
    }
    let (w, h) = (g.w, g.h);
    let mut ixx = vec![0.0f32; w * h];
    let mut iyy = vec![0.0f32; w * h];
    let mut ixy = vec![0.0f32; w * h];
    for y in 1..h as i32 - 1 {
        for x in 1..w as i32 - 1 {
            let gx = 0.5 * (g.at(x + 1, y) - g.at(x - 1, y));
            let gy = 0.5 * (g.at(x, y + 1) - g.at(x, y - 1));
            let i = y as usize * w + x as usize;
            ixx[i] = gx * gx;
            iyy[i] = gy * gy;
            ixy[i] = gx * gy;
        }
    }
    let mut resp = vec![0.0f32; w * h];
    let mut max = 0.0f32;
    for y in y0..y1 {
        for x in x0..x1 {
            let (mut a, mut b, mut c) = (0.0, 0.0, 0.0);
            for j in y - 2..=y + 2 {
                for i in x - 2..=x + 2 {
                    a += ixx[j * w + i];
                    b += iyy[j * w + i];
                    c += ixy[j * w + i];
                }
            }
            let r = a * b - c * c - 0.04 * (a + b) * (a + b);
            resp[y * w + x] = r;
            max = max.max(r);
        }
    }
    if max <= 0.0 {
        return Vec::new();
    }
    let cells = ((n as f32 * 1.5).sqrt().ceil() as usize).max(1);
    let (cw, ch) = (((x1 - x0) as f32 / cells as f32).max(1.0), ((y1 - y0) as f32 / cells as f32).max(1.0));
    let mut best: Vec<Option<(f32, usize, usize)>> = vec![None; cells * cells];
    for y in y0..y1 {
        for x in x0..x1 {
            let r = resp[y * w + x];
            if r < 0.002 * max {
                continue;
            }
            let (cx, cy) = ((((x - x0) as f32 / cw) as usize).min(cells - 1), (((y - y0) as f32 / ch) as usize).min(cells - 1));
            let slot = &mut best[cy * cells + cx];
            if slot.is_none_or(|s| r > s.0) {
                *slot = Some((r, x, y));
            }
        }
    }
    let mut found: Vec<(f32, usize, usize)> = best.into_iter().flatten().collect();
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found.truncate(n);
    found.into_iter().map(|(_, x, y)| [x as f32, y as f32]).collect()
}

/// Least-squares similarity `frame -> world` from pairs `(frame, world)`; rotation and scale may be fixed.
pub fn fit_similarity(pairs: &[([f64; 2], [f64; 2])], rot: bool, scale: bool) -> Option<Sim> {
    if pairs.is_empty() {
        return None;
    }
    let n = pairs.len() as f64;
    let (mut fx, mut fy, mut wx, mut wy) = (0.0, 0.0, 0.0, 0.0);
    for (f, w) in pairs {
        fx += f[0];
        fy += f[1];
        wx += w[0];
        wy += w[1];
    }
    let (fx, fy, wx, wy) = (fx / n, fy / n, wx / n, wy / n);
    // z = sum conj(f) * w / sum |f|^2 as a complex number s * e^(i theta).
    let (mut zr, mut zi, mut den) = (0.0, 0.0, 0.0);
    for (f, w) in pairs {
        let (a, b, c, d) = (f[0] - fx, f[1] - fy, w[0] - wx, w[1] - wy);
        zr += a * c + b * d;
        zi += a * d - b * c;
        den += a * a + b * b;
    }
    let (mut s, mut th) = (1.0, 0.0);
    if den > 1e-12 {
        let (zr, zi) = (zr / den, zi / den);
        th = if rot { zi.atan2(zr) } else { 0.0 };
        s = if scale { if rot { zr.hypot(zi) } else { zr.max(0.2) } } else { 1.0 };
    } else if rot || scale {
        return None;
    }
    let sim = Sim { tx: 0.0, ty: 0.0, rot: th, scale: s };
    let c = sim.apply([fx, fy]);
    Some(Sim { tx: wx - c[0], ty: wy - c[1], ..sim })
}

/// RANSAC similarity: the model and which pairs are inliers (within `thr`, normalised units).
pub fn ransac_similarity(pairs: &[([f64; 2], [f64; 2])], rot: bool, scale: bool, thr: f64) -> Option<(Sim, Vec<bool>)> {
    let need = if rot || scale { 2 } else { 1 };
    if pairs.len() < need {
        return None;
    }
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = |m: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % m as u64) as usize
    };
    let score = |s: &Sim| -> Vec<bool> { pairs.iter().map(|(f, w)| { let p = s.apply(*f); (p[0] - w[0]).hypot(p[1] - w[1]) <= thr }).collect() };
    let mut best: Option<(Sim, Vec<bool>, usize)> = None;
    let tries = if pairs.len() <= need { 1 } else { 200 };
    for _ in 0..tries {
        let sample: Vec<_> = if need == 1 {
            vec![pairs[next(pairs.len())]]
        } else {
            let (i, j) = (next(pairs.len()), next(pairs.len()));
            if i == j || (pairs[i].0[0] - pairs[j].0[0]).hypot(pairs[i].0[1] - pairs[j].0[1]) < 0.05 {
                continue;
            }
            vec![pairs[i], pairs[j]]
        };
        let Some(s) = fit_similarity(&sample, rot, scale) else { continue };
        if !s.is_finite() || s.scale < 0.5 || s.scale > 2.0 {
            continue;
        }
        let mask = score(&s);
        let c = mask.iter().filter(|m| **m).count();
        if best.as_ref().is_none_or(|b| c > b.2) {
            best = Some((s, mask, c));
        }
    }
    let (mut sim, mut mask, _) = best?;
    for _ in 0..2 {
        let inl: Vec<_> = pairs.iter().zip(&mask).filter(|(_, m)| **m).map(|(p, _)| *p).collect();
        if inl.len() < need {
            break;
        }
        if let Some(s) = fit_similarity(&inl, rot, scale) {
            sim = s;
            mask = score(&sim);
        }
    }
    Some((sim, mask))
}

/// A tracked guide line in the pixels of a plane.
#[derive(Clone, Copy, Debug)]
pub struct LineFit {
    pub a: [f64; 2],
    pub b: [f64; 2],
    pub conf: f32,
}

const STATIONS: usize = 24;
const PROFILE_HALF: i32 = 6;

/// Finds the line `ref_a - ref_b` of `reference` again in `cur`, starting from the predicted ends
/// `pred_a - pred_b` (pixels of `cur`). The edge profile across the line is matched at several stations
/// and a line is fitted robustly through the matches.
pub fn track_line(reference: &SmallGray, ref_a: [f64; 2], ref_b: [f64; 2], cur: &SmallGray, pred_a: [f64; 2], pred_b: [f64; 2], search: i32) -> Option<LineFit> {
    let unit = |a: [f64; 2], b: [f64; 2]| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l = dx.hypot(dy);
        if l < 8.0 { None } else { Some(([dx / l, dy / l], l)) }
    };
    let (dr, _) = unit(ref_a, ref_b)?;
    let (dp, lp) = unit(pred_a, pred_b)?;
    let (nr, np) = ([-dr[1], dr[0]], [-dp[1], dp[0]]);
    let mut pts: Vec<([f64; 2], f64)> = Vec::new();
    for k in 0..STATIONS {
        let t = 0.04 + 0.92 * k as f64 / (STATIONS - 1) as f64;
        let rc = [ref_a[0] + (ref_b[0] - ref_a[0]) * t, ref_a[1] + (ref_b[1] - ref_a[1]) * t];
        let pc = [pred_a[0] + (pred_b[0] - pred_a[0]) * t, pred_a[1] + (pred_b[1] - pred_a[1]) * t];
        let mut tpl: Vec<f32> = (-PROFILE_HALF..=PROFILE_HALF).map(|d| reference.sample((rc[0] + nr[0] * d as f64) as f32, (rc[1] + nr[1] * d as f64) as f32)).collect();
        if !normalise(&mut tpl) {
            continue;
        }
        let span = search + PROFILE_HALF;
        let prof: Vec<f32> = (-span..=span).map(|d| cur.sample((pc[0] + np[0] * d as f64) as f32, (pc[1] + np[1] * d as f64) as f32)).collect();
        let mut scores = Vec::new();
        for s in -search..=search {
            let off = (s + span - PROFILE_HALF) as usize;
            let mut win = prof[off..off + tpl.len()].to_vec();
            scores.push(if normalise(&mut win) { tpl.iter().zip(&win).map(|(a, b)| a * b).sum::<f32>() / tpl.len() as f32 } else { -1.0 });
        }
        let (bi, bv) = scores.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(i, v)| (i, *v))?;
        if bv < 0.6 {
            continue;
        }
        let sub = if bi > 0 && bi + 1 < scores.len() {
            let (m, p) = (scores[bi - 1], scores[bi + 1]);
            let den = m - 2.0 * bv + p;
            if den.abs() > 1e-9 { (0.5 * (m - p) / den).clamp(-0.5, 0.5) as f64 } else { 0.0 }
        } else {
            0.0
        };
        let d = (bi as i32 - search) as f64 + sub;
        pts.push(([pc[0] + np[0] * d, pc[1] + np[1] * d], bv as f64));
    }
    if pts.len() < 8 {
        return None;
    }
    // Robust total-least-squares line.
    let mut keep: Vec<bool> = vec![true; pts.len()];
    let mut line = ([0.0; 2], [1.0, 0.0]);
    for _ in 0..4 {
        let sel: Vec<_> = pts.iter().zip(&keep).filter(|(_, k)| **k).map(|(p, _)| p).collect();
        if sel.len() < 6 {
            return None;
        }
        let w: f64 = sel.iter().map(|p| p.1).sum();
        let (mx, my) = (sel.iter().map(|p| p.0[0] * p.1).sum::<f64>() / w, sel.iter().map(|p| p.0[1] * p.1).sum::<f64>() / w);
        let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
        for p in &sel {
            let (a, b) = (p.0[0] - mx, p.0[1] - my);
            sxx += p.1 * a * a;
            syy += p.1 * b * b;
            sxy += p.1 * a * b;
        }
        let th = 0.5 * (2.0 * sxy).atan2(sxx - syy);
        let mut d = [th.cos(), th.sin()];
        if d[0] * dp[0] + d[1] * dp[1] < 0.0 {
            d = [-d[0], -d[1]];
        }
        line = ([mx, my], d);
        let res: Vec<f64> = pts.iter().map(|p| ((p.0[0] - mx) * -d[1] + (p.0[1] - my) * d[0]).abs()).collect();
        let mut sorted: Vec<f64> = res.iter().zip(&keep).filter(|(_, k)| **k).map(|(r, _)| *r).collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let mad = sorted[sorted.len() / 2];
        let lim = (3.0 * mad).max(1.0);
        keep = res.iter().map(|r| *r <= lim).collect();
    }
    let inl: Vec<_> = pts.iter().zip(&keep).filter(|(_, k)| **k).map(|(p, _)| p).collect();
    if inl.len() < 8 {
        return None;
    }
    let conf = (inl.len() as f64 / STATIONS as f64 * inl.iter().map(|p| p.1).sum::<f64>() / inl.len() as f64) as f32;
    let (c, d) = line;
    let project = |p: [f64; 2]| {
        let s = (p[0] - c[0]) * d[0] + (p[1] - c[1]) * d[1];
        [c[0] + d[0] * s, c[1] + d[1] * s]
    };
    let _ = lp;
    Some(LineFit { a: project(pred_a), b: project(pred_b), conf })
}
