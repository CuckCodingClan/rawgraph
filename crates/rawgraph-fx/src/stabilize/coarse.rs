//! Coarse registration by phase correlation (translation) and log-polar phase correlation (rotation, scale).

use super::fft::{fft2, next_pow2, C};
use super::gray::{Gray, Roi};
use super::lk::warp_gray;
use super::Sim;

const LP_ANGLES: usize = 512; // over 180 degrees
const LP_RADII: usize = 256;
const R_MIN: f32 = 0.05;
const R_MAX: f32 = 0.45;

#[allow(dead_code)]
pub struct Peak {
    pub dx: f32,
    pub dy: f32,
    pub value: f32,
    /// Peak over the strongest value outside its neighbourhood.
    pub ratio: f32,
}

/// Windowed, mean-free copy of the region of interest, padded to `n` x `n` (spectrum input).
fn prep(g: &Gray, roi: Roi, n: usize) -> Vec<C> {
    let (x0, y0, x1, y1) = roi.px(g.w, g.h);
    let (rw, rh) = ((x1 - x0) as f32, (y1 - y0) as f32);
    let mut mean = 0.0f64;
    for y in y0..y1 {
        for x in x0..x1 {
            mean += g.d[y * g.w + x] as f64;
        }
    }
    mean /= ((x1 - x0) * (y1 - y0)) as f64;
    let mut out = vec![C::default(); n * n];
    for y in y0..y1 {
        let wy = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * ((y - y0) as f32 + 0.5) / rh).cos());
        for x in x0..x1 {
            let wx = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * ((x - x0) as f32 + 0.5) / rw).cos());
            out[y * n + x] = C::new((g.d[y * g.w + x] - mean as f32) * wx * wy, 0.0);
        }
    }
    fft2(&mut out, n, n, false);
    out
}

/// Peak of the normalised cross-power spectrum `fb * conj(fa)`: `b(x) = a(x - d)`. The search may be
/// limited to `|dx| <= lim_x`, `|dy| <= lim_y`.
pub fn correlate(fa: &[C], fb: &[C], w: usize, h: usize, lim_x: Option<usize>, lim_y: Option<usize>) -> Peak {
    let mut cps: Vec<C> = fa
        .iter()
        .zip(fb)
        .map(|(a, b)| {
            let p = b.mul(a.conj());
            let m = p.abs();
            if m > 1e-12 { C::new(p.re / m, p.im / m) } else { C::default() }
        })
        .collect();
    fft2(&mut cps, w, h, true);
    let wrap = |i: usize, n: usize| if i > n / 2 { i as i64 - n as i64 } else { i as i64 };
    let mut best = (f32::MIN, 0usize, 0usize);
    for y in 0..h {
        if lim_y.is_some_and(|l| wrap(y, h).unsigned_abs() as usize > l) {
            continue;
        }
        for x in 0..w {
            if lim_x.is_some_and(|l| wrap(x, w).unsigned_abs() as usize > l) {
                continue;
            }
            let v = cps[y * w + x].re;
            if v > best.0 {
                best = (v, x, y);
            }
        }
    }
    let (value, bx, by) = best;
    let at = |x: i64, y: i64| cps[(y.rem_euclid(h as i64) as usize) * w + x.rem_euclid(w as i64) as usize].re;
    let sub = |m: f32, c: f32, p: f32| {
        let den = m - 2.0 * c + p;
        if den.abs() < 1e-12 { 0.0 } else { (0.5 * (m - p) / den).clamp(-0.75, 0.75) }
    };
    let (ix, iy) = (bx as i64, by as i64);
    let fx = sub(at(ix - 1, iy), value, at(ix + 1, iy));
    let fy = sub(at(ix, iy - 1), value, at(ix, iy + 1));
    let mut second = 1e-9f32;
    for y in 0..h {
        for x in 0..w {
            let (ddx, ddy) = ((x as i64 - ix).rem_euclid(w as i64), (y as i64 - iy).rem_euclid(h as i64));
            let near = (ddx <= 2 || ddx >= w as i64 - 2) && (ddy <= 2 || ddy >= h as i64 - 2);
            if !near {
                second = second.max(cps[y * w + x].re);
            }
        }
    }
    Peak { dx: wrap(bx, w) as f32 + fx, dy: wrap(by, h) as f32 + fy, value, ratio: value / second }
}

/// Log-polar resampling of the log magnitude of a spectrum (half plane, angles 0..pi).
fn log_polar(f: &[C], n: usize) -> Vec<C> {
    let mag: Vec<f32> = f.iter().map(|v| (1.0 + v.abs()).ln()).collect();
    let nf = n as f32;
    let (r0, r1) = (R_MIN * nf, R_MAX * nf);
    let dlog = (r1 / r0).ln() / LP_RADII as f32;
    let at = |ix: i64, iy: i64| mag[(iy.rem_euclid(n as i64) as usize) * n + ix.rem_euclid(n as i64) as usize];
    let mut out = vec![C::default(); LP_ANGLES * LP_RADII];
    let mut mean = 0.0f64;
    for j in 0..LP_RADII {
        let r = r0 * (dlog * j as f32).exp();
        let win = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * (j as f32 + 0.5) / LP_RADII as f32).cos());
        for i in 0..LP_ANGLES {
            let th = std::f32::consts::PI * i as f32 / LP_ANGLES as f32;
            let (fx, fy) = (r * th.cos(), r * th.sin());
            let (x0, y0) = (fx.floor(), fy.floor());
            let (tx, ty) = (fx - x0, fy - y0);
            let (x0, y0) = (x0 as i64, y0 as i64);
            let v = at(x0, y0) * (1.0 - tx) * (1.0 - ty) + at(x0 + 1, y0) * tx * (1.0 - ty) + at(x0, y0 + 1) * (1.0 - tx) * ty + at(x0 + 1, y0 + 1) * tx * ty;
            out[j * LP_ANGLES + i] = C::new(v * win, 0.0);
            mean += (v * win) as f64;
        }
    }
    let _ = mean;
    out
}

/// Rotation (radians, `|rot| < 90 deg`) and scale of `b` relative to `a` (`b = a` rotated by `rot` and scaled
/// by `scale`, about the centre), from the two spectra.
fn rot_scale(fa: &[C], fb: &[C], n: usize, scale: bool) -> (f64, f64, f32) {
    let mut la = log_polar(fa, n);
    let mut lb = log_polar(fb, n);
    fft2(&mut la, LP_ANGLES, LP_RADII, false);
    fft2(&mut lb, LP_ANGLES, LP_RADII, false);
    let p = correlate(&la, &lb, LP_ANGLES, LP_RADII, None, if scale { None } else { Some(1) });
    let dlog = ((R_MAX / R_MIN).ln() / LP_RADII as f32) as f64;
    let rot = -(p.dx as f64) * std::f64::consts::PI / LP_ANGLES as f64;
    let s = if scale { (p.dy as f64 * dlog).exp() } else { 1.0 };
    (rot, s, p.ratio)
}

#[allow(dead_code)]
pub struct Coarse {
    pub sim: Sim,
    pub ratio: f32,
}

/// Similarity that maps `b` onto `a` (both the same size). `fixed_rot` skips the log-polar step and uses that
/// rotation (radians) with unit scale instead.
pub fn register(a: &Gray, b: &Gray, roi: Roi, rotation: bool, scale: bool, fixed_rot: Option<f64>) -> Coarse {
    let n = next_pow2(a.w.max(a.h));
    let l = a.w.max(a.h) as f64;
    let fa = prep(a, roi, n);
    let (rot, s, mut ratio) = match fixed_rot {
        Some(r) => (r, 1.0, 0.0),
        None if rotation || scale => {
            let fb = prep(b, roi, n);
            let (r, s, q) = rot_scale(&fa, &fb, n, scale);
            (if rotation { r } else { 0.0 }, s, q)
        }
        None => (0.0, 1.0, 0.0),
    };
    let rs = Sim { tx: 0.0, ty: 0.0, rot, scale: s };
    let bw = if rs.rot == 0.0 && rs.scale == 1.0 { b.clone() } else { warp_gray(b, &rs, b.w, b.h) };
    let fbw = prep(&bw, roi, n);
    let t = correlate(&fa, &fbw, n, n, None, None);
    if ratio == 0.0 {
        ratio = t.ratio;
    }
    // b_w(u) = a(u + t): the peak is -t.
    Coarse { sim: Sim { tx: -(t.dx as f64) / l, ty: -(t.dy as f64) / l, rot, scale: s }, ratio: ratio.min(t.ratio) }
}
