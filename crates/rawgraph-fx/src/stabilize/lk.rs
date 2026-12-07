//! Gauss-Newton refinement of a similarity between two grey planes (brightness-normalised, robust).

use rayon::prelude::*;

use super::gray::{Gray, Roi};
use super::Sim;

#[derive(Clone, Copy, Debug)]
pub struct LkOptions {
    pub rot: bool,
    pub scale: bool,
    pub iters: usize,
}

#[inline]
fn centre(g: &Gray) -> (f64, f64, f64) {
    (g.w as f64 / 2.0, g.h as f64 / 2.0, g.w.max(g.h) as f64)
}

/// Position in `b` (pixel-centre index coordinates) that lands on pixel `(x, y)` of the reference plane;
/// `inv` is the inverse of the similarity that maps `b` to the reference.
#[inline]
pub fn source_of(inv: &Sim, ax: f64, ay: f64, a: &Gray, b: &Gray) -> (f64, f64) {
    let (acx, acy, al) = centre(a);
    let (bcx, bcy, bl) = centre(b);
    let (u, v) = ((ax + 0.5 - acx) / al, (ay + 0.5 - acy) / al);
    let q = inv.apply([u, v]);
    (q[0] * bl + bcx - 0.5, q[1] * bl + bcy - 0.5)
}

/// `b` resampled into the frame of a plane of size `w` x `h`: the picture under `sim` (b to reference).
pub fn warp_gray(b: &Gray, sim: &Sim, w: usize, h: usize) -> Gray {
    let like = Gray { w, h, d: Vec::new() };
    let inv = sim.inverse();
    let (acx, acy, al) = centre(&like);
    let (bcx, bcy, bl) = centre(b);
    let mut out = Gray::new(w, h);
    out.d.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let (u, v) = ((x as f64 + 0.5 - acx) / al, (y as f64 + 0.5 - acy) / al);
            let q = inv.apply([u, v]);
            let (sx, sy) = (q[0] * bl + bcx - 0.5, q[1] * bl + bcy - 0.5);
            *o = if sx < 0.0 || sy < 0.0 || sx > (b.w - 1) as f64 || sy > (b.h - 1) as f64 { 0.0 } else { b.sample(sx as f32, sy as f32) };
        }
    });
    out
}

#[derive(Default, Clone, Copy)]
struct Stats {
    n: f64,
    sa: f64,
    saa: f64,
    sb: f64,
    sbb: f64,
    sab: f64,
}

fn sample_rect(a: &Gray, roi: Roi) -> (usize, usize, usize, usize) {
    let (x0, y0, x1, y1) = roi.px(a.w, a.h);
    (x0.max(2), y0.max(2), x1.min(a.w.saturating_sub(2)), y1.min(a.h.saturating_sub(2)))
}

fn stride_of(a: &Gray) -> usize {
    (a.long() / 512).max(1)
}

fn stats(a: &Gray, b: &Gray, roi: Roi, sim: &Sim) -> Stats {
    let inv = sim.inverse();
    let (x0, y0, x1, y1) = sample_rect(a, roi);
    let st = stride_of(a);
    (y0..y1)
        .into_par_iter()
        .step_by(st)
        .map(|y| {
            let mut s = Stats::default();
            for x in (x0..x1).step_by(st) {
                let (sx, sy) = source_of(&inv, x as f64, y as f64, a, b);
                if sx < 1.0 || sy < 1.0 || sx > b.w as f64 - 2.0 || sy > b.h as f64 - 2.0 {
                    continue;
                }
                let (va, vb) = (a.d[y * a.w + x] as f64, b.sample(sx as f32, sy as f32) as f64);
                s.n += 1.0;
                s.sa += va;
                s.saa += va * va;
                s.sb += vb;
                s.sbb += vb * vb;
                s.sab += va * vb;
            }
            s
        })
        .reduce(Stats::default, |p, q| Stats { n: p.n + q.n, sa: p.sa + q.sa, saa: p.saa + q.saa, sb: p.sb + q.sb, sbb: p.sbb + q.sbb, sab: p.sab + q.sab })
}

/// Normalised cross-correlation of the overlap of `a` and `b` under `sim` (0 when the overlap is small).
pub fn ncc(a: &Gray, b: &Gray, roi: Roi, sim: &Sim) -> f32 {
    let s = stats(a, b, roi, sim);
    let (x0, y0, x1, y1) = sample_rect(a, roi);
    let st = stride_of(a);
    let total = (((x1.saturating_sub(x0)) / st) * ((y1.saturating_sub(y0)) / st)) as f64;
    if s.n < 64.0 || s.n < 0.25 * total {
        return 0.0;
    }
    let (ma, mb) = (s.sa / s.n, s.sb / s.n);
    let (va, vb) = (s.saa / s.n - ma * ma, s.sbb / s.n - mb * mb);
    if va < 1e-9 || vb < 1e-9 {
        return 0.0;
    }
    ((s.sab / s.n - ma * mb) / (va * vb).sqrt()) as f32
}

fn solve(h: &mut [[f64; 4]; 4], g: &mut [f64; 4], active: &[usize]) -> Option<[f64; 4]> {
    let m = active.len();
    let mut a = vec![vec![0.0f64; m + 1]; m];
    for (i, &ii) in active.iter().enumerate() {
        for (j, &jj) in active.iter().enumerate() {
            a[i][j] = h[ii][jj];
        }
        a[i][i] += 1e-9 * (1.0 + h[ii][ii]);
        a[i][m] = -g[ii];
    }
    for c in 0..m {
        let p = (c..m).max_by(|&x, &y| a[x][c].abs().total_cmp(&a[y][c].abs()))?;
        if a[p][c].abs() < 1e-18 {
            return None;
        }
        a.swap(c, p);
        for r in 0..m {
            if r != c {
                let f = a[r][c] / a[c][c];
                for k in c..=m {
                    a[r][k] -= f * a[c][k];
                }
            }
        }
    }
    let mut out = [0.0; 4];
    for (i, &ii) in active.iter().enumerate() {
        out[ii] = a[i][m] / a[i][i];
    }
    Some(out)
}

/// Refines `init` (maps `b` to the frame of `a`). Returns the new similarity and its correlation, or the
/// unchanged start when the iteration does not converge to something sane.
pub fn refine(a: &Gray, b: &Gray, roi: Roi, init: Sim, opt: LkOptions) -> (Sim, f32) {
    let (x0, y0, x1, y1) = sample_rect(a, roi);
    let st = stride_of(a);
    let (acx, _, al) = centre(a);
    let (_, _, bl) = centre(b);
    let _ = acx;
    // Gradients of b (per pixel).
    let mut gx = Gray::new(b.w, b.h);
    let mut gy = Gray::new(b.w, b.h);
    for y in 0..b.h {
        for x in 0..b.w {
            gx.d[y * b.w + x] = 0.5 * (b.at(x as i32 + 1, y as i32) - b.at(x as i32 - 1, y as i32));
            gy.d[y * b.w + x] = 0.5 * (b.at(x as i32, y as i32 + 1) - b.at(x as i32, y as i32 - 1));
        }
    }
    let mut active = vec![0usize, 1];
    if opt.rot {
        active.push(2);
    }
    if opt.scale {
        active.push(3);
    }
    // Parameters in the pixel units of `a`'s level: translation in pixels of `a`, rotation, ln scale.
    let mut sim = init;
    let start_ncc = ncc(a, b, roi, &sim);
    let mut best = (sim, start_ncc);
    for _ in 0..opt.iters {
        let s = stats(a, b, roi, &sim);
        if s.n < 64.0 {
            break;
        }
        let (ma, mb) = (s.sa / s.n, s.sb / s.n);
        let (sa, sb) = (((s.saa / s.n - ma * ma).max(1e-12)).sqrt(), ((s.sbb / s.n - mb * mb).max(1e-12)).sqrt());
        let inv = sim.inverse();
        let (cs, sn, sc) = (sim.rot.cos(), sim.rot.sin(), sim.scale);
        let (stx, sty) = (sim.tx * al, sim.ty * al);
        type Acc = ([[f64; 4]; 4], [f64; 4]);
        let (h, g): Acc = (y0..y1)
            .into_par_iter()
            .step_by(st)
            .map(|y| {
                let mut h = [[0.0f64; 4]; 4];
                let mut g = [0.0f64; 4];
                for x in (x0..x1).step_by(st) {
                    let (sx, sy) = source_of(&inv, x as f64, y as f64, a, b);
                    if sx < 1.0 || sy < 1.0 || sx > b.w as f64 - 2.0 || sy > b.h as f64 - 2.0 {
                        continue;
                    }
                    let (sxf, syf) = (sx as f32, sy as f32);
                    let vb = b.sample(sxf, syf) as f64;
                    let va = a.d[y * a.w + x] as f64;
                    let r = (vb - mb) / sb - (va - ma) / sa;
                    let w = 1.0 / (1.0 + (r / 0.7) * (r / 0.7));
                    let (dgx, dgy) = (gx.sample(sxf, syf) as f64 / sb, gy.sample(sxf, syf) as f64 / sb);
                    // p_c in pixels of a, q_c in pixels of b.
                    let pcx = x as f64 + 0.5 - a.w as f64 / 2.0;
                    let pcy = y as f64 + 0.5 - a.h as f64 / 2.0;
                    let (ux, uy) = (pcx - stx, pcy - sty);
                    let k = bl / al; // pixels of b per pixel of a
                    let qx = k * (cs * ux + sn * uy) / sc;
                    let qy = k * (-sn * ux + cs * uy) / sc;
                    let dq_tx = [-k * cs / sc, k * sn / sc];
                    let dq_ty = [-k * sn / sc, -k * cs / sc];
                    let dq_th = [k * (-sn * ux + cs * uy) / sc, k * (-cs * ux - sn * uy) / sc];
                    let dq_ls = [-qx, -qy];
                    let j = [
                        dgx * dq_tx[0] + dgy * dq_tx[1],
                        dgx * dq_ty[0] + dgy * dq_ty[1],
                        dgx * dq_th[0] + dgy * dq_th[1],
                        dgx * dq_ls[0] + dgy * dq_ls[1],
                    ];
                    for p in 0..4 {
                        g[p] += w * j[p] * r;
                        for q in 0..4 {
                            h[p][q] += w * j[p] * j[q];
                        }
                    }
                }
                (h, g)
            })
            .reduce(
                || ([[0.0; 4]; 4], [0.0; 4]),
                |(mut h1, mut g1), (h2, g2)| {
                    for p in 0..4 {
                        g1[p] += g2[p];
                        for q in 0..4 {
                            h1[p][q] += h2[p][q];
                        }
                    }
                    (h1, g1)
                },
            );
        let (mut h, mut g) = (h, g);
        let Some(d) = solve(&mut h, &mut g, &active) else { break };
        sim.tx += d[0] / al;
        sim.ty += d[1] / al;
        if opt.rot {
            sim.rot += d[2];
        }
        if opt.scale {
            sim.scale *= d[3].exp();
        }
        if sim.rot.abs() > 0.9 || !(0.5..=2.0).contains(&sim.scale) || !sim.tx.is_finite() || !sim.ty.is_finite() {
            break;
        }
        let n = ncc(a, b, roi, &sim);
        if n > best.1 {
            best = (sim, n);
        }
        if d[0].abs().max(d[1].abs()) < 0.004 && d[2].abs() * al * 0.5 < 0.004 && d[3].abs() * al * 0.5 < 0.004 {
            break;
        }
    }
    best
}
