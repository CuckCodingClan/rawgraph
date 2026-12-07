//! Dehaze: dark channel prior (He, Sun, Tang) adapted to scene-linear working data.
//!
//! The estimation (dark channel, atmospheric light, transmission, guided filter) runs on a
//! fixed grid of 960 px on the long edge (area-reduced, small images sampled up), so its cost does
//! not depend on the image size and the preview (any scale) and the export see the same maps. The refined transmission is
//! stored as per-cell guided-filter coefficients `t = a * G + b` and applied at full resolution
//! with the full-resolution guide `G = Y / (Y + 0.2 A_Y)`, so edges stay sharp.

use rawgraph_core::ImageBuf;
use rayon::prelude::*;

use crate::util::{bilinear, finite_or, luma};

/// Long edge (pixels) of the estimation grid.
const GRID_LONG: f32 = 960.0;
/// Dark-channel patch radius as a fraction of the grid's long edge (about 13 x 13 on 960 px).
const PATCH_FRAC: f32 = 0.0065;
/// Guided-filter window radius as a fraction of the grid's long edge.
const GUIDE_FRAC: f32 = 0.03;
/// Guided-filter regularisation (variance of the guide, which lies in 0..1).
const GUIDE_EPS: f32 = 1e-3;
/// Fraction of the brightest dark-channel cells that define the atmospheric light.
const AIR_FRAC: f32 = 0.001;
/// Strength of the haze removal at amount 100 (He's `omega`, keeps a trace of haze for depth).
const OMEGA: f32 = 0.95;
/// Lower bound of the transmission (limits noise amplification).
const T_MIN: f32 = 0.1;
/// Haze added at amount -100 (blend toward the atmospheric light).
const ADD_MAX: f32 = 0.6;
/// Smallest atmospheric-light channel (scene-linear), avoids division by ~0 in night scenes.
const A_MIN: f32 = 0.05;
/// Guide knee as a fraction of the atmospheric light's luminance: `G = Y / (Y + GUIDE_KNEE * A_Y)`.
/// Relative to A, so the whole estimation is scale invariant (exposure does not change the result).
const GUIDE_KNEE: f32 = 0.2;

/// Sliding-window minimum (window `2r + 1`, shrinking at the borders) of `line` into `out`.
fn min_line(line: &[f32], r: usize, out: &mut [f32]) {
    let n = line.len();
    let mut dq: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    let mut next = 0usize;
    for (i, o) in out.iter_mut().enumerate().take(n) {
        let hi = (i + r).min(n - 1);
        while next <= hi {
            while dq.back().is_some_and(|&b| line[b] >= line[next]) {
                dq.pop_back();
            }
            dq.push_back(next);
            next += 1;
        }
        let lo = i.saturating_sub(r);
        while dq.front().is_some_and(|&f| f < lo) {
            dq.pop_front();
        }
        *o = dq.front().map_or(line[i], |&f| line[f]);
    }
}

/// Separable minimum filter over a `(2r + 1)` square patch.
fn min_filter(data: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut tmp = vec![0.0f32; w * h];
    tmp.par_chunks_exact_mut(w).zip(data.par_chunks_exact(w)).for_each(|(o, row)| min_line(row, r, o));
    let mut out = vec![0.0f32; w * h];
    let cols: Vec<Vec<f32>> = (0..w)
        .into_par_iter()
        .map(|x| {
            let col: Vec<f32> = (0..h).map(|y| tmp[y * w + x]).collect();
            let mut o = vec![0.0f32; h];
            min_line(&col, r, &mut o);
            o
        })
        .collect();
    for (x, col) in cols.iter().enumerate() {
        for (y, &v) in col.iter().enumerate() {
            out[y * w + x] = v;
        }
    }
    out
}

/// Mean over a `(2r + 1)` square window (window shrinks at the borders), via prefix sums.
fn box_mean(data: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    // Horizontal pass.
    let mut tmp = vec![0.0f32; w * h];
    tmp.par_chunks_exact_mut(w).zip(data.par_chunks_exact(w)).for_each(|(o, row)| {
        let mut pre = vec![0.0f64; w + 1];
        for (i, &v) in row.iter().enumerate() {
            pre[i + 1] = pre[i] + v as f64;
        }
        for (x, ov) in o.iter_mut().enumerate() {
            let (lo, hi) = (x.saturating_sub(r), (x + r + 1).min(w));
            *ov = ((pre[hi] - pre[lo]) / (hi - lo) as f64) as f32;
        }
    });
    // Vertical pass with running sums across rows.
    let mut pre = vec![0.0f64; (h + 1) * w];
    for y in 0..h {
        for x in 0..w {
            pre[(y + 1) * w + x] = pre[y * w + x] + tmp[y * w + x] as f64;
        }
    }
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_exact_mut(w).enumerate().for_each(|(y, o)| {
        let (lo, hi) = (y.saturating_sub(r), (y + r + 1).min(h));
        let inv = 1.0 / (hi - lo) as f64;
        for (x, ov) in o.iter_mut().enumerate() {
            *ov = ((pre[hi * w + x] - pre[lo * w + x]) * inv) as f32;
        }
    });
    out
}

/// Guide value of a luminance relative to the atmospheric light's luminance.
#[inline]
fn cell_guide(y: f32, air_y: f32) -> f32 {
    let y = y.max(0.0);
    y / (y + GUIDE_KNEE * air_y)
}

/// Clean scene-linear channel value: finite and not negative.
#[inline]
fn clean(v: f32) -> f32 {
    finite_or(v, 0.0).max(0.0)
}

/// Estimation maps on the reduced grid.
struct Maps {
    gw: usize,
    gh: usize,
    /// Atmospheric light (scene-linear RGB).
    air: [f32; 3],
    /// Guided-filter coefficients per grid cell (`a`, `b`, 0, 0).
    ab: Vec<f32>,
}

/// Estimates the atmospheric light and, when `with_t`, the refined transmission.
fn estimate(img: &ImageBuf, omega: f32, with_t: bool) -> Option<Maps> {
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w == 0 || h == 0 {
        return None;
    }
    // Fixed work grid (long edge GRID_LONG for every input size, small images are sampled up),
    // so the maps and every radius in grid cells are identical for preview and export.
    let scale = GRID_LONG / w.max(h) as f32;
    let gw = ((w as f32 * scale).round() as usize).max(1);
    let gh = ((h as f32 * scale).round() as usize).max(1);
    let gl = gw.max(gh) as f32;
    // Per cell: block mean colour. The dark channel is built from the cell
    // MEANS (not the minimum of the raw pixels), so the number of noisy pixels behind a cell does
    // not change the result: a 6000 px export and a 1600 px preview give the same dark channel.
    let mut means = vec![0.0f32; gw * gh * 3];
    let data = img.data();
    means
        .par_chunks_exact_mut(gw * 3)
        .enumerate()
        .for_each(|(gy, arow)| {
            let y0 = gy * h / gh;
            let y1 = ((gy + 1) * h / gh).max(y0 + 1).min(h);
            for gx in 0..gw {
                let x0 = gx * w / gw;
                let x1 = ((gx + 1) * w / gw).max(x0 + 1).min(w);
                let mut sum = [0.0f64; 3];
                for y in y0..y1 {
                    for px in data[(y * w + x0) * 4..(y * w + x1) * 4].chunks_exact(4) {
                        let c = [clean(px[0]), clean(px[1]), clean(px[2])];
                        for k in 0..3 {
                            sum[k] += c[k] as f64;
                        }
                    }
                }
                let inv = 1.0 / ((x1 - x0) * (y1 - y0)) as f64;
                for k in 0..3 {
                    arow[gx * 3 + k] = (sum[k] * inv) as f32;
                }
            }
        });

    // Denoise the cell means a little (5 x 5 cells, about 0.5 % of the long edge): sensor noise otherwise
    // biases the brightest dark-channel cells differently for different source sizes.
    let n = gw * gh;
    let mut sm = vec![0.0f32; n * 3];
    for k in 0..3 {
        let plane: Vec<f32> = means.chunks_exact(3).map(|m| m[k]).collect();
        for (o, v) in sm.chunks_exact_mut(3).zip(box_mean(&plane, gw, gh, 2)) {
            o[k] = v;
        }
    }
    let means = sm;
    let r_patch = ((PATCH_FRAC * gl).round() as usize).max(1);
    // Atmospheric light from the brightest cells of the patch dark channel. Cells brighter than the
    // 99th percentile of the cell luminances (sun, lamps, values far above 1: light sources, not air)
    // are not candidates, so a light source smaller than 1 % of the picture cannot raise A (t -> 1,
    // slider dead) or drag glare into added haze. The percentile is relative, so there is no absolute
    // limit and the result does not depend on exposure.
    let lums: Vec<f32> = means.chunks_exact(3).map(|m| luma(m[0], m[1], m[2])).collect();
    let mut sorted = lums.clone();
    let k99 = ((sorted.len() as f32 * 0.99) as usize).min(sorted.len() - 1);
    let cap = *sorted.select_nth_unstable_by(k99, |a, b| a.total_cmp(b)).1;
    let dark0: Vec<f32> = means.chunks_exact(3).map(|m| m[0].min(m[1]).min(m[2])).collect();
    let mut dark = min_filter(&dark0, gw, gh, r_patch);
    for (d, &l) in dark.iter_mut().zip(&lums) {
        if l > cap {
            *d = -1.0;
        }
    }
    let mut order: Vec<usize> = (0..gw * gh).collect();
    let top = ((gw * gh) as f32 * AIR_FRAC).ceil().max(1.0) as usize;
    let top = top.min(order.len());
    order.select_nth_unstable_by(top - 1, |&a, &b| dark[b].total_cmp(&dark[a]));
    let mut air = [0.0f64; 3];
    for &i in &order[..top] {
        for (k, a) in air.iter_mut().enumerate() {
            *a += means[i * 3 + k] as f64;
        }
    }
    let air: [f32; 3] = [0, 1, 2].map(|k| ((air[k] / top as f64) as f32).max(A_MIN));
    if !with_t {
        return Some(Maps { gw, gh, air, ab: Vec::new() });
    }

    // Transmission estimate t0 = 1 - omega * patch-min(min_c(I_c / A_c)).
    let dn0: Vec<f32> = means.chunks_exact(3).map(|m| (m[0] / air[0]).min(m[1] / air[1]).min(m[2] / air[2])).collect();
    let dn = min_filter(&dn0, gw, gh, r_patch);
    let t0: Vec<f32> = dn.iter().map(|&d| (1.0 - omega * d).clamp(0.0, 1.0)).collect();

    // Guided filter of t0 with the guide image (fast variant: coefficients on the grid).
    let r_g = ((GUIDE_FRAC * gl).round() as usize).max(1);
    let air_y = luma(air[0], air[1], air[2]);
    let guide: Vec<f32> = means.chunks_exact(3).map(|m| cell_guide(luma(m[0], m[1], m[2]), air_y)).collect();
    let gg: Vec<f32> = guide.iter().map(|g| g * g).collect();
    let gt: Vec<f32> = guide.iter().zip(&t0).map(|(g, t)| g * t).collect();
    let (m_g, m_t) = (box_mean(&guide, gw, gh, r_g), box_mean(&t0, gw, gh, r_g));
    let (m_gg, m_gt) = (box_mean(&gg, gw, gh, r_g), box_mean(&gt, gw, gh, r_g));
    let mut a = vec![0.0f32; n];
    let mut b = vec![0.0f32; n];
    for i in 0..n {
        let var = (m_gg[i] - m_g[i] * m_g[i]).max(0.0);
        let cov = m_gt[i] - m_g[i] * m_t[i];
        a[i] = cov / (var + GUIDE_EPS);
        b[i] = m_t[i] - a[i] * m_g[i];
    }
    let (ma, mb) = (box_mean(&a, gw, gh, r_g), box_mean(&b, gw, gh, r_g));
    let mut ab = vec![0.0f32; n * 4];
    for i in 0..n {
        ab[i * 4] = ma[i];
        ab[i * 4 + 1] = mb[i];
    }
    Some(Maps { gw, gh, air, ab })
}

/// Removes (`amount > 0`) or adds (`amount < 0`) atmospheric haze; `amount` is -100..100 (clamped),
/// 0 returns a clone (bit-exact).
///
/// * Removal (`J = (I - A) / t + A`): the atmospheric light `A` is the mean colour of the brightest
///   0.1 % of the patch dark channel, `t = 1 - w * dark(I / A)` with `w = 0.95 * amount / 100`,
///   refined with a guided filter (guide `Y / (Y + 0.2 A_Y)`, relative to the light, so the result does
///   not depend on exposure) and clamped to 0.1..1.
/// * The estimation works on the 960 px cell means smoothed over 5 x 5 cells (noise would otherwise
///   bias the brightest dark-channel cells differently per source size). Cells above the 99th
///   percentile of the cell luminances (relative, so no absolute limit and exposure does not matter) are
///   light sources and never candidates for `A`.
/// * Adding: a uniform blend toward `A` by `0.6 * |amount| / 100` (flat haze, contrast drops).
///
/// All radii are fractions of the image's long edge (estimation runs on a ~960 px grid), so the
/// preview and the export agree. Values above 1 are handled (nothing is clamped to 1); results are
/// finite and not negative; alpha is untouched.
pub fn dehaze(img: &ImageBuf, amount: f32) -> ImageBuf {
    let amount = finite_or(amount, 0.0).clamp(-100.0, 100.0);
    if amount == 0.0 || img.width() == 0 || img.height() == 0 {
        return img.clone();
    }
    let removing = amount > 0.0;
    let strength = amount.abs() / 100.0;
    let Some(maps) = estimate(img, OMEGA * strength, removing) else {
        return img.clone();
    };
    let w = img.width() as usize;
    let air = maps.air;
    let air_y = luma(air[0], air[1], air[2]);
    let mut out = img.clone();
    if removing {
        let (gw, gh) = (maps.gw, maps.gh);
        let (sx, sy) = (gw as f32 / w as f32, gh as f32 / img.height() as f32);
        out.data_mut().par_chunks_exact_mut(w * 4).enumerate().for_each(|(y, row)| {
            let fy = (y as f32 + 0.5) * sy - 0.5;
            for (x, px) in row.chunks_exact_mut(4).enumerate() {
                let c = [clean(px[0]), clean(px[1]), clean(px[2])];
                let g = cell_guide(luma(c[0], c[1], c[2]), air_y);
                let m = bilinear(&maps.ab, gw, gh, (x as f32 + 0.5) * sx - 0.5, fy);
                let t = finite_or(m[0] * g + m[1], 1.0).clamp(T_MIN, 1.0);
                for k in 0..3 {
                    let j = (c[k] - air[k]) / t + air[k];
                    px[k] = if j.is_finite() { j.max(0.0) } else { c[k] };
                }
            }
        });
    } else {
        let k = ADD_MAX * strength;
        out.data_mut().par_chunks_exact_mut(4).for_each(|px| {
            for c in 0..3 {
                px[c] = (clean(px[c]) * (1.0 - k) + air[c] * k).max(0.0);
            }
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scene with texture (known clean J), uniform haze t and light A: I = J t + A (1 - t).
    fn scene(w: u32, h: u32, t: f32, a: [f32; 3]) -> (ImageBuf, ImageBuf) {
        let mut j = ImageBuf::new(w, h);
        for (i, px) in j.data_mut().chunks_exact_mut(4).enumerate() {
            let (x, y) = ((i as u32 % w) as f32 / w as f32, (i as u32 / w) as f32 / h as f32);
            let v = 0.05 + 0.6 * ((x * 9.0).sin() * (y * 7.0).cos()).abs();
            px[0] = v * (0.6 + 0.4 * x);
            px[1] = v * 0.8;
            px[2] = v * (1.0 - 0.5 * y) * 0.5;
            // A fully dark-ish object per patch keeps the dark channel prior valid.
            if ((i % w as usize) / 6 + (i / w as usize) / 6).is_multiple_of(5) {
                px[0] *= 0.05;
                px[1] *= 0.05;
            }
        }
        let mut hazy = j.clone();
        for px in hazy.data_mut().chunks_exact_mut(4) {
            for k in 0..3 {
                px[k] = px[k] * t + a[k] * (1.0 - t);
            }
        }
        (j, hazy)
    }

    fn mean_abs_err(a: &ImageBuf, b: &ImageBuf) -> f32 {
        let n = a.data().len() as f32 * 0.75;
        a.data().chunks_exact(4).zip(b.data().chunks_exact(4)).map(|(p, q)| (0..3).map(|k| (p[k] - q[k]).abs()).sum::<f32>()).sum::<f32>() / n
    }

    fn contrast(img: &ImageBuf) -> f32 {
        let ys: Vec<f32> = img.data().chunks_exact(4).map(|p| luma(p[0], p[1], p[2])).collect();
        let m = ys.iter().sum::<f32>() / ys.len() as f32;
        (ys.iter().map(|y| (y - m) * (y - m)).sum::<f32>() / ys.len() as f32).sqrt()
    }

    #[test]
    fn amount_zero_is_bit_exact() {
        let (_, hazy) = scene(64, 48, 0.6, [0.8, 0.85, 0.9]);
        assert_eq!(dehaze(&hazy, 0.0).data(), hazy.data());
        assert_eq!(dehaze(&hazy, f32::NAN).data(), hazy.data());
    }

    #[test]
    fn restores_a_synthetic_hazy_image() {
        let (clean_img, hazy) = scene(160, 120, 0.55, [0.8, 0.85, 0.9]);
        let out = dehaze(&hazy, 100.0);
        let (before, after) = (mean_abs_err(&hazy, &clean_img), mean_abs_err(&out, &clean_img));
        assert!(after < before * 0.6, "error {before} -> {after}");
        assert!(contrast(&out) > contrast(&hazy) * 1.3);
    }

    #[test]
    fn negative_amount_adds_haze() {
        let (clean_img, _) = scene(96, 72, 1.0, [0.8, 0.85, 0.9]);
        let out = dehaze(&clean_img, -100.0);
        assert!(contrast(&out) < contrast(&clean_img) * 0.6);
        assert!(out.data().iter().all(|v| v.is_finite() && *v >= 0.0));
    }

    #[test]
    fn extremes_stay_finite_and_not_negative() {
        let mut img = ImageBuf::new(40, 30);
        for (i, px) in img.data_mut().chunks_exact_mut(4).enumerate() {
            let v = match i % 5 {
                0 => 0.0,
                1 => 1000.0,
                2 => -0.5,
                3 => f32::NAN,
                _ => f32::INFINITY,
            };
            px[0] = v;
            px[1] = 0.3;
            px[2] = if i % 3 == 0 { 50.0 } else { 0.0 };
        }
        for amount in [100.0, -100.0, 37.0, 1e30, -1e30] {
            let out = dehaze(&img, amount);
            assert!(out.data().iter().all(|v| v.is_finite() && *v >= 0.0), "amount {amount}");
        }
        // A non-finite amount is ignored (clone).
        assert_eq!(dehaze(&img, f32::INFINITY).data().len(), img.data().len());
        let black = ImageBuf::new(8, 8);
        assert!(dehaze(&black, 100.0).data().iter().all(|v| v.is_finite() && *v >= 0.0));
        let one = ImageBuf::new(1, 1);
        assert_eq!(dehaze(&one, 100.0).data().len(), 4);
        assert_eq!(dehaze(&ImageBuf::new(0, 0), 50.0).data().len(), 0);
    }

    #[test]
    fn alpha_is_untouched() {
        let (_, mut hazy) = scene(32, 32, 0.6, [0.8, 0.8, 0.8]);
        for (i, px) in hazy.data_mut().chunks_exact_mut(4).enumerate() {
            px[3] = i as f32 / 2000.0;
        }
        let out = dehaze(&hazy, 80.0);
        assert!(out.data().chunks_exact(4).zip(hazy.data().chunks_exact(4)).all(|(o, i)| o[3] == i[3]));
    }

    /// Box-reduces `img` by the integer factor `f`.
    fn reduce(img: &ImageBuf, f: usize) -> ImageBuf {
        let (w, h) = (img.width() as usize / f, img.height() as usize / f);
        let mut o = ImageBuf::new(w as u32, h as u32);
        for y in 0..h {
            for x in 0..w {
                for k in 0..4 {
                    let mut s = 0.0;
                    for dy in 0..f {
                        for dx in 0..f {
                            s += img.data()[((f * y + dy) * w * f + f * x + dx) * 4 + k];
                        }
                    }
                    o.data_mut()[(y * w + x) * 4 + k] = s / (f * f) as f32;
                }
            }
        }
        o
    }

    /// Mean absolute difference between the result at full size (reduced to `small`'s size) and at the small size.
    fn preview_gap(full_w: u32, full_h: u32, f: usize, amount: f32) -> f32 {
        let (_, full) = scene(full_w, full_h, 0.6, [0.8, 0.85, 0.9]);
        let small = reduce(&full, f);
        let a = reduce(&dehaze(&full, amount), f);
        let b = dehaze(&small, amount);
        let mean = a.data().chunks_exact(4).map(|p| p[0] + p[1] + p[2]).sum::<f32>() / (3.0 * (a.data().len() / 4) as f32);
        mean_abs_err(&a, &b) / mean.max(0.05)
    }

    /// Deterministic gaussian noise (LCG + Box-Muller) of standard deviation `sigma` on all colour channels.
    fn add_noise(img: &mut ImageBuf, sigma: f32) {
        let mut s: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((s >> 40) as f32 + 0.5) / 16_777_216.0
        };
        for px in img.data_mut().chunks_exact_mut(4) {
            for v in px.iter_mut().take(3) {
                let (u1, u2) = (next(), next());
                *v = (*v + sigma * (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()).max(0.0);
            }
        }
    }

    #[test]
    fn noisy_preview_and_export_agree() {
        let (_, mut full) = scene(3000, 2250, 0.6, [0.8, 0.85, 0.9]);
        add_noise(&mut full, 0.05);
        let small = reduce(&full, 4);
        for amount in [70.0, -50.0] {
            let a = reduce(&dehaze(&full, amount), 4);
            let b = dehaze(&small, amount);
            let mean = a.data().chunks_exact(4).map(|p| p[0] + p[1] + p[2]).sum::<f32>() / (3.0 * (a.data().len() / 4) as f32);
            let gap = mean_abs_err(&a, &b) / mean;
            assert!(gap < 0.015, "amount {amount}: {gap}");
        }
    }

    #[test]
    fn a_hot_area_below_one_percent_does_not_change_the_strength() {
        let (_, plain) = scene(960, 720, 0.55, [0.8, 0.85, 0.9]);
        let mut hot = plain.clone();
        let mut is_hot = vec![false; 960 * 720];
        // 40 x 40 cells (a 960 px image has one cell per pixel): wider than the 13 x 13 patch, 0.23 % of the picture.
        for (bx, by) in [(300usize, 200usize)] {
            for y in by..by + 40 {
                for x in bx..bx + 40 {
                    is_hot[y * 960 + x] = true;
                    hot.data_mut()[(y * 960 + x) * 4..(y * 960 + x) * 4 + 3].fill(50.0);
                }
            }
        }
        let a_of = |img: &ImageBuf| estimate(img, 0.5, false).unwrap().air;
        let (ap, ah) = (a_of(&plain), a_of(&hot));
        for k in 0..3 {
            assert!(((ap[k] - ah[k]) / ap[k]).abs() < 0.10, "A[{k}] {} vs {}", ap[k], ah[k]);
        }
        let change = |src: &ImageBuf, amount: f32| {
            let out = dehaze(src, amount);
            let (mut sum, mut n) = (0.0f64, 0usize);
            for (i, (o, s)) in out.data().chunks_exact(4).zip(src.data().chunks_exact(4)).enumerate() {
                if !is_hot[i] {
                    sum += (0..3).map(|k| (o[k] - s[k]).abs() as f64).sum::<f64>();
                    n += 3;
                }
            }
            sum / n as f64
        };
        for amount in [80.0, -80.0] {
            let (a, b) = (change(&plain, amount), change(&hot, amount));
            assert!(((a - b) / a).abs() < 0.10, "amount {amount}: {a} vs {b}");
        }
    }

    #[test]
    fn result_scales_with_exposure() {
        let (_, hazy) = scene(320, 240, 0.55, [0.8, 0.85, 0.9]);
        let mut bright = hazy.clone();
        for px in bright.data_mut().chunks_exact_mut(4) {
            for v in px.iter_mut().take(3) {
                *v *= 4.0;
            }
        }
        for amount in [80.0, -60.0] {
            let (a, b) = (dehaze(&hazy, amount), dehaze(&bright, amount));
            for (p, q) in a.data().chunks_exact(4).zip(b.data().chunks_exact(4)) {
                for k in 0..3 {
                    assert!((p[k] * 4.0 - q[k]).abs() <= 1e-3 * q[k].abs().max(0.05), "amount {amount}: {} vs {}", p[k] * 4.0, q[k]);
                }
            }
        }
    }

    #[test]
    fn preview_and_full_resolution_agree() {
        for (w, h, f) in [(512, 384, 2), (3000, 2250, 4)] {
            for amount in [70.0, -50.0] {
                let gap = preview_gap(w, h, f, amount);
                assert!(gap < 0.015, "{w}x{h} /{f} amount {amount}: {gap}");
            }
        }
    }

    #[test]
    #[ignore = "timing; run with --release -- --ignored --nocapture"]
    fn timing_6000x4000() {
        let img = ImageBuf::new(6000, 4000);
        let t0 = std::time::Instant::now();
        let _ = dehaze(&img, 60.0);
        println!("dehaze 6000x4000: {:?}", t0.elapsed());
    }
}
