//! Film grain: deterministic, resolution-independent noise applied like film does.
//!
//! The noise is a pure function of the **full-resolution image-space position** and the seed
//! (no random state), so a preview rendered at a reduced size shows the same grain structure as
//! the full-size export:
//!
//! ```text
//! p      = position in full-resolution pixels  (image x * scale, y * scale)
//! n1     = value noise, lattice spacing `size` px, hashed lattice values, rotated lattice
//! n2     = same with spacing `size / 2` and another hash salt (the "rough" octave)
//! n      = (n1 + roughness * n2) / sqrt(1 + roughness^2)          (unit standard deviation)
//! ```
//!
//! A preview pixel covers `scale x scale` full-resolution pixels; it averages the noise of
//! `ceil(scale)^2` sub-positions (at most 4 x 4), which is exactly what box-downscaling the
//! full-resolution grain would give, so a preview is neither aliased nor louder than the export.
//!
//! The grain is added in a logarithmic domain, per channel `c` (negative input is kept as it is):
//!
//! ```text
//! w   = 0.2 + 0.8 * 4 t (1 - t),   t = Y / (Y + 0.18)          Y = AP1 luminance of max(rgb, 0)
//! d   = K * amount/100 * w * n
//! out = (c + 0.02) * exp(d - d_var / 2) - 0.02                  (only for c > 0)
//! ```
//!
//! `d_var` is the variance of `d` (measured once per call on a fixed grid of positions with the
//! same sampling), so the grain does not change the mean brightness, in a reduced preview just
//! as little as in the export. So the modulation is strongest in the midtones (`t = 0.5`, `w = 1`), weaker in deep shadows
//! and highlights (`w -> 0.2`), is a relative change of the signal (never NaN, never negative
//! for non-negative input; zero and negative values stay as they are) and `amount` 0 is the
//! bit-exact identity. With colour off all three
//! channels use the same noise; with colour on each channel has its own.

use rawgraph_core::ImageBuf;
use rayon::prelude::*;

use crate::util::{finite_or, luma};

/// Log-domain modulation (ln units, standard deviation at the midtones) at `amount` 100.
const STRENGTH: f32 = 0.5;
/// Offset of the log axis; keeps black defined and the shadows' modulation small.
const EPS: f32 = 0.02;
/// Highest number of sub-positions per axis a preview pixel averages.
const MAX_SUB: u32 = 4;
/// Lattice values are uniform in +-sqrt(3), i.e. unit variance.
const SQRT3: f32 = 1.732_050_8;
/// Value noise with a smoothstep fade keeps 0.7429 of the lattice standard deviation per axis
/// on average over all phases (2-D: 0.5519 of the variance); 1 / 0.7429 restores unit variance.
const VALUE_NOISE_NORM: f32 = 1.345_9;
/// Salt of the second (rough) octave.
const SALT_ROUGH: u32 = 0x5BD1_E995;
/// Largest seed (the parameter is an integer 0..65535).
pub const SEED_MAX: u32 = 65535;

/// Parameters of [`grain`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GrainParams {
    /// 0..100; 0 leaves the image untouched.
    pub amount: f32,
    /// Grain size in full-resolution pixels, 0.5..4.
    pub size: f32,
    /// 0..100; how much of the fine second octave is mixed in.
    pub roughness: f32,
    /// Independent noise per channel instead of one monochrome grain.
    pub colour: bool,
    pub seed: u32,
    /// Full-resolution pixels per pixel of the image being processed (1 = full size, 2 = half
    /// size preview). Values below 1 are used as they are.
    pub scale: f32,
}

impl Default for GrainParams {
    fn default() -> Self {
        GrainParams { amount: 25.0, size: 1.0, roughness: 50.0, colour: false, seed: 0, scale: 1.0 }
    }
}

#[inline]
fn mix32(mut h: u32) -> u32 {
    // "lowbias32" integer hash.
    h ^= h >> 16;
    h = h.wrapping_mul(0x7FEB_352D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846C_A68B);
    h ^ (h >> 16)
}

/// Lattice values of integer cell (`ix`, `iy`) for `N` lanes (channels): one hash, 10 bits per
/// lane, each uniform in +-sqrt(3) (unit variance).
#[inline]
fn lattice<const N: usize>(ix: i32, iy: i32, key: u32) -> [f32; N] {
    let h = mix32(key ^ (ix as u32).wrapping_mul(0x85EB_CA6B).wrapping_add((iy as u32).wrapping_mul(0xC2B2_AE35)));
    let mut out = [0.0; N];
    for (lane, o) in out.iter_mut().enumerate() {
        let v = ((h >> (10 * lane)) & 1023) as f32;
        *o = ((v + 0.5) * (1.0 / 512.0) - 1.0) * SQRT3;
    }
    out
}

#[inline]
fn fade(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// Smooth value noise at lattice position (`qx`, `qy`), about unit variance, per lane.
#[inline]
fn value_noise<const N: usize>(qx: f32, qy: f32, key: u32) -> [f32; N] {
    let (fx, fy) = (qx.floor(), qy.floor());
    let (tx, ty) = (fade(qx - fx), fade(qy - fy));
    // `as i32` saturates, so absurd positions cannot panic.
    let (ix, iy) = (fx as i32, fy as i32);
    let a = lattice::<N>(ix, iy, key);
    let b = lattice::<N>(ix.wrapping_add(1), iy, key);
    let c = lattice::<N>(ix, iy.wrapping_add(1), key);
    let d = lattice::<N>(ix.wrapping_add(1), iy.wrapping_add(1), key);
    let mut out = [0.0; N];
    for l in 0..N {
        let top = a[l] + (b[l] - a[l]) * tx;
        let bottom = c[l] + (d[l] - c[l]) * tx;
        out[l] = (top + (bottom - top) * ty) * VALUE_NOISE_NORM;
    }
    out
}

/// Grain field at the full-resolution position (`x`, `y`), `N` independent lanes.
#[inline]
fn field<const N: usize>(x: f32, y: f32, size: f32, rough: f32, key: u32) -> [f32; N] {
    // Rotated lattices (3-4-5 triangle) spread the sampling phases, so the standard deviation
    // does not depend on whether `size` happens to divide the pixel grid.
    let inv = 1.0 / size;
    let n1 = value_noise::<N>((0.8 * x + 0.6 * y) * inv, (-0.6 * x + 0.8 * y) * inv, key);
    if rough <= 0.0 {
        return n1;
    }
    let inv2 = 2.0 * inv;
    let n2 = value_noise::<N>((0.28 * x + 0.96 * y) * inv2, (-0.96 * x + 0.28 * y) * inv2, key ^ SALT_ROUGH);
    let norm = 1.0 / (1.0 + rough * rough).sqrt();
    let mut out = [0.0; N];
    for l in 0..N {
        out[l] = (n1[l] + rough * n2[l]) * norm;
    }
    out
}

/// Normalised autocorrelation of smoothstep value noise at lag `t` (in lattice cells, 0..2):
/// the phase-averaged overlap of the interpolation kernel `fade(1 - |u|)` with itself.
fn value_noise_autocorrelation(t: f32) -> f32 {
    const STEPS: usize = 48;
    let kernel = |u: f32| if u.abs() < 1.0 { fade(1.0 - u.abs()) } else { 0.0 };
    let overlap = |t: f32| -> f32 {
        let du = 2.0 / STEPS as f32;
        (0..STEPS).map(|i| {
            let u = -1.0 + (i as f32 + 0.5) * du;
            kernel(u) * kernel(u + t)
        }).sum::<f32>() * du
    };
    overlap(t) / overlap(0.0)
}

/// Variance of the mean of the grain over a `scale x scale` box of full-resolution pixels (unit
/// variance grain). The export is the grain sampled at whole pixels, so per axis the box mean has
/// `(1 / L^2) * sum over pixel lags k of (L - |k|) rho(k)` with the autocorrelation `rho` of the
/// value noise (a grain narrower than a pixel is then just white noise); the box mean of the
/// (approximately separable) field has the product of the per-axis variances. The second octave
/// is half as wide.
fn box_variance(size: f32, rough: f32, scale: f32) -> f32 {
    let axis = |cell: f32| -> f32 {
        let reach = (2.0 * cell).min(scale);
        let mut sum = scale; // lag 0
        let mut k = 1.0f32;
        while k < reach {
            sum += 2.0 * (scale - k) * value_noise_autocorrelation(k / cell);
            k += 1.0;
        }
        sum / (scale * scale)
    };
    let (v1, v2) = (axis(size), axis(0.5 * size));
    (v1 * v1 + rough * rough * v2 * v2) / (1.0 + rough * rough)
}

/// Sum of the `sub x sub` noise samples of the pixel whose full-resolution corner is (`x0`, `y0`).
#[inline]
fn averaged<const N: usize>(x0: f32, y0: f32, step: f32, sub: u32, size: f32, rough: f32, key: u32) -> [f32; N] {
    let mut sum = [0.0; N];
    for sy in 0..sub {
        let fy = y0 + (sy as f32 + 0.5) * step;
        for sx in 0..sub {
            let f = field::<N>(x0 + (sx as f32 + 0.5) * step, fy, size, rough, key);
            for l in 0..N {
                sum[l] += f[l];
            }
        }
    }
    sum
}

/// Variance of the averaged noise (what `grain` multiplies by `k * w`), estimated on a fixed grid
/// of 32 x 32 positions: a pure function of the parameters, so the result stays deterministic.
fn averaged_variance(size: f32, rough: f32, scale: f32, sub: u32, key: u32, inv_n: f32) -> f32 {
    let step = scale / sub as f32;
    let (mut sum, mut sum2) = (0.0f64, 0.0f64);
    for iy in 0..32 {
        for ix in 0..32 {
            let n = averaged::<1>(ix as f32 * 7.31 * scale, iy as f32 * 7.31 * scale, step, sub, size, rough, key)[0] * inv_n;
            sum += n as f64;
            sum2 += (n * n) as f64;
        }
    }
    ((sum2 - sum * sum / 1024.0) / 1024.0).max(0.0) as f32
}

/// Applies film grain in place. See the module documentation for the exact definition.
/// Non-finite pixels are left alone; an `amount` of 0 (or a non-finite one) is the identity.
pub fn grain(img: &mut ImageBuf, p: &GrainParams) {
    let amount = finite_or(p.amount, 0.0).clamp(0.0, 100.0);
    if amount == 0.0 {
        return;
    }
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w == 0 || h == 0 {
        return;
    }
    let ctx = context(p, w, amount);
    if p.colour {
        apply::<3>(img, &ctx);
    } else {
        apply::<1>(img, &ctx);
    }
}

/// The sampling set-up shared by [`grain`] and [`grain_noise`] (`amount` only sets `k`).
fn context(p: &GrainParams, w: usize, amount: f32) -> Ctx {
    // 0.5..8 px (the old Grain node stopped at 4; the Generator's noise size goes to 8).
    let size = finite_or(p.size, 1.0).clamp(0.5, 8.0);
    let rough = finite_or(p.roughness, 0.0).clamp(0.0, 100.0) / 100.0;
    let scale = finite_or(p.scale, 1.0).clamp(0.05, 1.0e4);
    let k = STRENGTH * amount / 100.0;
    let sub = (scale - 1.0e-3).ceil().clamp(1.0, MAX_SUB as f32) as u32;
    let step = scale / sub as f32;
    let base_key = mix32(p.seed.wrapping_add(0x9E37_79B9));
    let mut inv_n = 1.0 / (sub * sub) as f32;
    let mut var = averaged_variance(size, rough, scale, sub, base_key, inv_n);
    if scale > sub as f32 && var > 0.0 {
        // More pixels covered than sampled: the samples are (nearly) independent, so their mean is
        // too loud; scale it to what averaging every covered pixel would leave.
        let comp = (box_variance(size, rough, scale) / var).sqrt().min(1.0);
        inv_n *= comp;
        var *= comp * comp;
    }
    Ctx { w, size, rough, scale, k, sub, step, inv_n, var, key: base_key }
}

/// The per-pixel noise of the grain: the exact field [`grain`] multiplies in (unit standard
/// deviation, before `amount` and the tone weight), as RGBA f32 (`w * h * 4` values, alpha 1).
/// With colour off the three channels hold the same noise, with colour on each has its own.
/// `p.amount` is not used; `p.scale` is the full-resolution pixels per pixel, like in [`grain`].
pub fn grain_noise(w: u32, h: u32, p: &GrainParams) -> Vec<f32> {
    let (wu, hu) = (w as usize, h as usize);
    if wu == 0 || hu == 0 {
        return Vec::new();
    }
    let Ctx { size, rough, scale, sub, step, inv_n, key, .. } = context(p, wu, 100.0);
    let mut out = vec![1.0f32; wu * hu * 4];
    out.par_chunks_exact_mut(wu * 4).enumerate().for_each(|(y, row)| {
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let (fx, fy) = (x as f32 * scale, y as f32 * scale);
            if p.colour {
                let n = averaged::<3>(fx, fy, step, sub, size, rough, key);
                for c in 0..3 {
                    px[c] = n[c] * inv_n;
                }
            } else {
                px[..3].fill(averaged::<1>(fx, fy, step, sub, size, rough, key)[0] * inv_n);
            }
        }
    });
    out
}

/// A noise field is stored in an image as `0.5 + n / NOISE_ENCODE` (`n` has unit deviation), so
/// that "no noise" is mid grey and the values stay in a displayable range.
pub const NOISE_ENCODE: f32 = 8.0;

/// [`grain_noise`] encoded for an image channel (see [`NOISE_ENCODE`]).
pub fn encode_noise(n: f32) -> f32 {
    0.5 + n / NOISE_ENCODE
}

/// Film grain from an encoded noise layer (the Layer blend mode "Grain"): `placed` holds
/// [`encode_noise`] values, `opacity` 0..1 is the grain amount (1 = amount 100). Same pixel rule as
/// [`grain`]; the only difference is the variance used for the mean-preserving term, which is
/// measured on the whole noise image here instead of on the fixed grid. Sizes must match.
pub fn grain_merge(canvas: &mut ImageBuf, placed: &ImageBuf, opacity: f32) {
    if canvas.width() != placed.width() || canvas.height() != placed.height() {
        return;
    }
    let amount = finite_or(opacity, 1.0).clamp(0.0, 1.0);
    if amount == 0.0 || canvas.width() == 0 || canvas.height() == 0 {
        return;
    }
    let k = STRENGTH * amount;
    let n_px = (canvas.width() as usize * canvas.height() as usize) as f64;
    let (sum, sum2) = placed
        .data()
        .par_chunks_exact(4)
        .map(|lp| {
            let n = ((lp[0] - 0.5) * NOISE_ENCODE) as f64;
            (n, n * n)
        })
        .reduce(|| (0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
    let var = ((sum2 - sum * sum / n_px) / n_px).max(0.0) as f32;
    let w = canvas.width() as usize;
    canvas.data_mut().par_chunks_exact_mut(w * 4).zip(placed.data().par_chunks_exact(w * 4)).for_each(|(row, lrow)| {
        for (px, lp) in row.chunks_exact_mut(4).zip(lrow.chunks_exact(4)) {
            let (r, g, b) = (px[0], px[1], px[2]);
            if !(r.is_finite() && g.is_finite() && b.is_finite()) || (r <= 0.0 && g <= 0.0 && b <= 0.0) {
                continue;
            }
            let t = {
                let yv = luma(r.max(0.0), g.max(0.0), b.max(0.0));
                yv / (yv + 0.18)
            };
            let kw = k * lp[3].clamp(0.0, 1.0) * (0.2 + 0.8 * 4.0 * t * (1.0 - t));
            let correction = 0.5 * kw * kw * var;
            for (c, v) in px[..3].iter_mut().enumerate() {
                if *v <= 0.0 {
                    continue;
                }
                let n = (lp[c] - 0.5) * NOISE_ENCODE;
                let out = ((*v + EPS) * (kw * n - correction).exp() - EPS).max(0.0);
                if out.is_finite() {
                    *v = out;
                }
            }
        }
    });
}

struct Ctx {
    w: usize,
    size: f32,
    rough: f32,
    scale: f32,
    k: f32,
    sub: u32,
    step: f32,
    inv_n: f32,
    var: f32,
    key: u32,
}

/// Applies the grain with `N` noise lanes (1: monochrome, 3: one per channel).
fn apply<const N: usize>(img: &mut ImageBuf, c: &Ctx) {
    let &Ctx { w, size, rough, scale, k, sub, step, inv_n, var, key } = c;
    img.data_mut().par_chunks_exact_mut(w * 4).enumerate().for_each(|(y, row)| {
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let (r, g, b) = (px[0], px[1], px[2]);
            if !(r.is_finite() && g.is_finite() && b.is_finite()) {
                continue;
            }
            if r <= 0.0 && g <= 0.0 && b <= 0.0 {
                continue;
            }
            let noise = averaged::<N>(x as f32 * scale, y as f32 * scale, step, sub, size, rough, key);
            let t = {
                let yv = luma(r.max(0.0), g.max(0.0), b.max(0.0));
                yv / (yv + 0.18)
            };
            let weight = 0.2 + 0.8 * 4.0 * t * (1.0 - t);
            let kw = k * weight;
            let correction = 0.5 * kw * kw * var;
            for (c, v) in px[..3].iter_mut().enumerate() {
                if *v <= 0.0 {
                    continue;
                }
                let n = noise[c % N] * inv_n;
                let out = ((*v + EPS) * (kw * n - correction).exp() - EPS).max(0.0);
                if out.is_finite() {
                    *v = out;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(w: u32, h: u32, rgb: [f32; 3]) -> ImageBuf {
        let mut img = ImageBuf::new(w, h);
        for px in img.data_mut().chunks_exact_mut(4) {
            px[..3].copy_from_slice(&rgb);
        }
        img
    }

    fn with(p: GrainParams, mut img: ImageBuf) -> ImageBuf {
        grain(&mut img, &p);
        img
    }

    /// Red-channel values of an image.
    fn plane(img: &ImageBuf) -> Vec<f32> {
        img.data().chunks_exact(4).map(|px| px[0]).collect()
    }

    fn mean_var(v: &[f32]) -> (f64, f64) {
        let n = v.len() as f64;
        let m = v.iter().map(|&x| x as f64).sum::<f64>() / n;
        (m, v.iter().map(|&x| (x as f64 - m).powi(2)).sum::<f64>() / n)
    }

    fn box_down2(src: &ImageBuf) -> ImageBuf {
        let (w, h) = (src.width() / 2, src.height() / 2);
        let mut out = ImageBuf::new(w, h);
        for y in 0..h {
            for x in 0..w {
                for c in 0..4 {
                    let at = |dx: u32, dy: u32| src.data()[(((2 * y + dy) * src.width() + 2 * x + dx) * 4) as usize + c];
                    out.data_mut()[((y * w + x) * 4) as usize + c] = (at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1)) / 4.0;
                }
            }
        }
        out
    }

    #[test]
    fn same_seed_same_output_other_seed_other_output() {
        let base = flat(48, 40, [0.18; 3]);
        let p = GrainParams { amount: 60.0, ..GrainParams::default() };
        let a = with(p, base.clone());
        let b = with(p, base.clone());
        assert_eq!(a.data(), b.data());
        let c = with(GrainParams { seed: 1, ..p }, base.clone());
        assert_ne!(a.data(), c.data());
        assert_ne!(a.data(), base.data());
    }

    #[test]
    fn amount_zero_and_bad_amount_are_the_identity() {
        let base = flat(16, 16, [0.3, 0.1, 0.05]);
        for amount in [0.0, f32::NAN, -5.0] {
            let out = with(GrainParams { amount, ..GrainParams::default() }, base.clone());
            assert_eq!(out.data(), base.data(), "amount {amount}");
        }
    }

    #[test]
    fn mono_grain_is_the_same_relative_change_in_every_channel() {
        let base = flat(32, 32, [0.4, 0.2, 0.05]);
        let out = with(GrainParams { amount: 80.0, ..GrainParams::default() }, base.clone());
        for (o, i) in out.data().chunks_exact(4).zip(base.data().chunks_exact(4)) {
            let r: Vec<f32> = (0..3).map(|c| (o[c] + EPS) / (i[c] + EPS)).collect();
            assert!((r[0] - r[1]).abs() < 1e-5 && (r[0] - r[2]).abs() < 1e-5, "{r:?}");
            assert_eq!(o[3], i[3]);
        }
        // Grey in, grey out.
        let grey = with(GrainParams { amount: 80.0, ..GrainParams::default() }, flat(16, 16, [0.2; 3]));
        assert!(grey.data().chunks_exact(4).all(|px| px[0] == px[1] && px[1] == px[2]));
    }

    #[test]
    fn colour_grain_differs_per_channel() {
        let out = with(GrainParams { amount: 80.0, colour: true, ..GrainParams::default() }, flat(32, 32, [0.2; 3]));
        let differing = out.data().chunks_exact(4).filter(|px| px[0] != px[1] && px[1] != px[2]).count();
        assert!(differing > 32 * 32 / 2, "{differing}");
    }

    #[test]
    fn extreme_values_never_give_nan_inf_or_negative() {
        let values = [0.0f32, 1e-30, 0.18, 1.0, 1e6, 1e30, f32::MAX, -0.5, -1e30];
        let mut img = ImageBuf::new(9, 3);
        for (i, px) in img.data_mut().chunks_exact_mut(4).enumerate() {
            px[..3].copy_from_slice(&[values[i % 9], values[(i / 3) % 9], values[(i * 7) % 9]]);
        }
        let input = img.clone();
        for colour in [false, true] {
            for amount in [1.0, 100.0] {
                let out = with(GrainParams { amount, colour, roughness: 100.0, size: 0.5, seed: 65535, scale: 3.0 }, input.clone());
                for (o, i) in out.data().chunks_exact(4).zip(input.data().chunks_exact(4)) {
                    for c in 0..3 {
                        assert!(o[c].is_finite(), "{o:?} from {i:?}");
                        if i[c] > 0.0 {
                            assert!(o[c] >= 0.0, "{o:?} from {i:?}");
                        } else {
                            assert_eq!(o[c], i[c], "zero and negative values stay");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn non_finite_pixels_and_parameters_do_not_panic() {
        let mut img = flat(8, 8, [0.2; 3]);
        img.data_mut()[0] = f32::NAN;
        img.data_mut()[4] = f32::INFINITY;
        let p = GrainParams { amount: 50.0, size: f32::NAN, roughness: f32::INFINITY, colour: true, seed: u32::MAX, scale: f32::NAN };
        let out = with(p, img);
        assert!(out.data()[0].is_nan());
        assert_eq!(out.data()[4], f32::INFINITY);
        assert!(out.data().chunks_exact(4).skip(2).all(|px| px[..3].iter().all(|v| v.is_finite())));
        let empty = ImageBuf::new(0, 0);
        assert_eq!(with(GrainParams::default(), empty).width(), 0);
    }

    #[test]
    fn half_size_preview_matches_the_box_downscaled_full_size_grain() {
        let p = GrainParams { amount: 70.0, size: 1.0, roughness: 60.0, colour: true, seed: 7, scale: 1.0 };
        let full = with(p, flat(256, 256, [0.18; 3]));
        let half_of_full = box_down2(&full);
        let preview = with(GrainParams { scale: 2.0, ..p }, flat(128, 128, [0.18; 3]));
        let (m1, v1) = mean_var(&plane(&half_of_full));
        let (m2, v2) = mean_var(&plane(&preview));
        assert!((v1 / v2 - 1.0).abs() < 0.1, "variance {v1} vs {v2}");
        assert!((m1 - m2).abs() < 0.01 * m1 && (m1 - 0.18).abs() < 0.01 * m1, "mean {m1} vs {m2}");
        // Same structure, not just the same statistics: the pictures are close pixel by pixel.
        let diff = plane(&half_of_full).iter().zip(plane(&preview)).map(|(a, b)| (*a as f64 - b as f64).powi(2)).sum::<f64>() / (128.0 * 128.0);
        assert!(diff < 0.05 * v1, "mean square difference {diff} vs variance {v1}");
        // Without the averaging a half-size preview would be much louder than the downscaled export.
        let naive = with(p, flat(128, 128, [0.18; 3]));
        let (_, vn) = mean_var(&plane(&naive));
        assert!(vn > 1.5 * v1, "{vn} vs {v1}");
    }

    fn box_down(src: &ImageBuf, k: u32) -> ImageBuf {
        let (w, h) = (src.width() / k, src.height() / k);
        let mut out = ImageBuf::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let mut sum = 0.0;
                for dy in 0..k {
                    for dx in 0..k {
                        sum += src.data()[(((y * k + dy) * src.width() + x * k + dx) * 4) as usize];
                    }
                }
                let v = sum / (k * k) as f32;
                out.data_mut()[((y * w + x) * 4) as usize..][..3].fill(v);
            }
        }
        out
    }

    #[test]
    fn thumbnail_scales_keep_the_box_downscaled_amplitude() {
        for size in [1.0, 2.0] {
            let p = GrainParams { amount: 30.0, size, roughness: 50.0, colour: false, seed: 3, scale: 1.0 };
            let full = with(p, flat(2048, 2048, [0.18; 3]));
            for k in [8u32, 16] {
                let expect = mean_var(&plane(&box_down(&full, k))).1;
                let n = 2048 / k;
                let preview = with(GrainParams { scale: k as f32, ..p }, flat(n, n, [0.18; 3]));
                let got = mean_var(&plane(&preview)).1;
                assert!((got / expect - 1.0).abs() < 0.15, "size {size}, scale {k}: {got} vs {expect}");
            }
        }
    }

    /// `cargo test -p rawgraph-fx --release grain_timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn grain_timing() {
        for (w, h, scale, name) in [(2560u32, 1707u32, 2.34f32, "preview 2560x1707 scale 2.34"), (6000, 4000, 1.0, "export 6000x4000 scale 1")] {
            let mut img = flat(w, h, [0.18; 3]);
            let p = GrainParams { amount: 50.0, size: 1.0, roughness: 50.0, colour: true, seed: 1, scale };
            grain(&mut img, &p); // warm up the thread pool
            let t = std::time::Instant::now();
            let runs = 3;
            for _ in 0..runs {
                grain(&mut img, &p);
            }
            println!("grain {name}: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0 / runs as f64);
        }
    }

    #[test]
    fn grain_noise_is_the_field_grain_uses_and_grain_merge_reproduces_grain() {
        let (w, h) = (96u32, 80u32);
        for colour in [false, true] {
            let p = GrainParams { amount: 60.0, size: 1.5, roughness: 40.0, colour, seed: 11, scale: 1.0 };
            let base = flat(w, h, [0.3, 0.18, 0.05]);
            let expected = with(p, base.clone());
            // The noise field as a layer (encoded), merged with opacity = amount / 100.
            let noise = grain_noise(w, h, &p);
            assert_eq!(noise.len(), (w * h * 4) as usize);
            let mut layer = ImageBuf::new(w, h);
            for (o, n) in layer.data_mut().iter_mut().zip(&noise) {
                *o = encode_noise(*n);
            }
            // The Generator writes the field into RGB with alpha 1 (alpha is the layer's own
            // coverage, not noise); `grain_noise` returns alpha 1 as a raw value, not encoded.
            for px in layer.data_mut().chunks_exact_mut(4) {
                px[3] = 1.0;
            }
            let mut got = base.clone();
            grain_merge(&mut got, &layer, 0.6);
            // The only difference is the variance of the mean-preserving term (whole image instead
            // of a fixed grid); the field and the tone weight are the same.
            let worst = got.data().iter().zip(expected.data()).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            assert!(worst < 2e-3, "colour {colour}: worst difference {worst}");
            if colour {
                // Colour off would give the same noise in all channels; on it does not.
                assert!(noise.chunks_exact(4).any(|n| n[0] != n[1]));
            } else {
                assert!(noise.chunks_exact(4).all(|n| n[0] == n[1] && n[1] == n[2]));
            }
        }
        // Unit-ish deviation, zero mean, deterministic, other seed differs.
        let p = GrainParams { amount: 1.0, ..GrainParams::default() };
        let a = grain_noise(64, 64, &p);
        assert_eq!(a, grain_noise(64, 64, &p));
        assert_ne!(a, grain_noise(64, 64, &GrainParams { seed: 3, ..p }));
        let v: Vec<f32> = a.chunks_exact(4).map(|n| n[0]).collect();
        let (m, var) = mean_var(&v);
        assert!(m.abs() < 0.15 && (0.6..1.4).contains(&var), "mean {m}, variance {var}");
        assert!(grain_noise(0, 5, &p).is_empty());
        // Opacity 0 and mismatched sizes change nothing.
        let mut img = flat(8, 8, [0.2; 3]);
        let same = img.clone();
        grain_merge(&mut img, &flat(8, 8, [0.9; 3]), 0.0);
        grain_merge(&mut img, &flat(4, 4, [0.9; 3]), 1.0);
        assert_eq!(img.data(), same.data());
    }

    #[test]
    fn size_sets_the_correlation_length() {
        let lag1 = |size: f32| {
            let out = with(GrainParams { amount: 80.0, size, roughness: 0.0, ..GrainParams::default() }, flat(128, 128, [0.18; 3]));
            let v = plane(&out);
            let (m, var) = mean_var(&v);
            let cov = (0..128usize).flat_map(|y| (0..127usize).map(move |x| (x, y))).map(|(x, y)| (v[y * 128 + x] as f64 - m) * (v[y * 128 + x + 1] as f64 - m)).sum::<f64>() / (127.0 * 128.0);
            cov / var
        };
        let (fine, coarse) = (lag1(0.5), lag1(4.0));
        assert!(coarse > 0.8 && fine < 0.5, "fine {fine}, coarse {coarse}");
        // The spread of the grain does not collapse with the size.
        let std = |size: f32| mean_var(&plane(&with(GrainParams { amount: 80.0, size, roughness: 0.0, ..GrainParams::default() }, flat(128, 128, [0.18; 3])))).1.sqrt();
        let (s1, s4) = (std(1.0), std(4.0));
        assert!((s1 / s4 - 1.0).abs() < 0.3, "{s1} vs {s4}");
    }

    #[test]
    fn grain_is_strongest_in_the_midtones() {
        let spread = |y: f32| {
            let out = with(GrainParams { amount: 80.0, ..GrainParams::default() }, flat(96, 96, [y; 3]));
            let rel: Vec<f32> = plane(&out).iter().map(|v| ((v + EPS) / (y + EPS)).ln()).collect();
            mean_var(&rel).1.sqrt()
        };
        let (shadow, mid, high) = (spread(0.002), spread(0.18), spread(200.0));
        assert!(mid > 2.0 * shadow && mid > 2.0 * high, "{shadow} {mid} {high}");
        assert!(shadow > 0.0 && high > 0.0);
    }

    #[test]
    fn roughness_adds_fine_detail() {
        let lag1 = |roughness: f32| {
            let out = with(GrainParams { amount: 80.0, size: 3.0, roughness, ..GrainParams::default() }, flat(128, 128, [0.18; 3]));
            let v = plane(&out);
            let (m, var) = mean_var(&v);
            let cov = (0..128usize).flat_map(|y| (0..127usize).map(move |x| (x, y))).map(|(x, y)| (v[y * 128 + x] as f64 - m) * (v[y * 128 + x + 1] as f64 - m)).sum::<f64>() / (127.0 * 128.0);
            cov / var
        };
        assert!(lag1(0.0) > lag1(100.0) + 0.05);
    }
}
