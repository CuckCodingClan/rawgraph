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

/// Lattice value at integer cell (`ix`, `iy`): uniform in +-sqrt(3).
#[inline]
fn lattice(ix: i32, iy: i32, key: u32) -> f32 {
    let h = mix32(mix32(key ^ (ix as u32).wrapping_mul(0x85EB_CA6B)) ^ (iy as u32).wrapping_mul(0xC2B2_AE35));
    ((h >> 8) as f32 * (1.0 / 16_777_216.0) * 2.0 - 1.0) * SQRT3
}

#[inline]
fn fade(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// Smooth value noise at lattice position (`qx`, `qy`), about unit variance.
#[inline]
fn value_noise(qx: f32, qy: f32, key: u32) -> f32 {
    let (fx, fy) = (qx.floor(), qy.floor());
    let (tx, ty) = (fade(qx - fx), fade(qy - fy));
    // `as i32` saturates, so absurd positions cannot panic.
    let (ix, iy) = (fx as i32, fy as i32);
    let a = lattice(ix, iy, key);
    let b = lattice(ix.wrapping_add(1), iy, key);
    let c = lattice(ix, iy.wrapping_add(1), key);
    let d = lattice(ix.wrapping_add(1), iy.wrapping_add(1), key);
    let top = a + (b - a) * tx;
    let bottom = c + (d - c) * tx;
    (top + (bottom - top) * ty) * VALUE_NOISE_NORM
}

/// Grain field at the full-resolution position (`x`, `y`) for the channel key `key`.
#[inline]
fn field(x: f32, y: f32, size: f32, rough: f32, key: u32) -> f32 {
    // Rotated lattices (3-4-5 triangle) spread the sampling phases, so the standard deviation
    // does not depend on whether `size` happens to divide the pixel grid.
    let inv = 1.0 / size;
    let n1 = value_noise((0.8 * x + 0.6 * y) * inv, (-0.6 * x + 0.8 * y) * inv, key);
    if rough <= 0.0 {
        return n1;
    }
    let inv2 = 2.0 * inv;
    let n2 = value_noise((0.28 * x + 0.96 * y) * inv2, (-0.96 * x + 0.28 * y) * inv2, key ^ SALT_ROUGH);
    (n1 + rough * n2) / (1.0 + rough * rough).sqrt()
}

/// Variance of the mean of the grain over a `scale x scale` box of full-resolution pixels.
/// The autocorrelation of the smoothstep value noise is modelled per axis as a Gaussian whose
/// integral is `1.37 size` (measured); the box mean of a separable field has the product of the
/// per-axis variances. The second octave is half as wide.
fn box_variance(size: f32, rough: f32, scale: f32) -> f32 {
    let axis = |a: f32| -> f32 {
        // (2 / L^2) * integral_0^L (L - u) rho(u) du, midpoint rule.
        const STEPS: usize = 128;
        let du = scale / STEPS as f32;
        let sum: f32 = (0..STEPS)
            .map(|i| {
                let u = (i as f32 + 0.5) * du;
                (scale - u) * (-std::f32::consts::PI * (u / a) * (u / a)).exp()
            })
            .sum();
        2.0 * sum * du / (scale * scale)
    };
    let (v1, v2) = (axis(1.37 * size), axis(0.685 * size));
    (v1 * v1 + rough * rough * v2 * v2) / (1.0 + rough * rough)
}

/// Sum of the `sub x sub` noise samples of the pixel whose full-resolution corner is (`x0`, `y0`).
#[inline]
fn averaged(x0: f32, y0: f32, step: f32, sub: u32, size: f32, rough: f32, key: u32) -> f32 {
    let mut sum = 0.0;
    for sy in 0..sub {
        let fy = y0 + (sy as f32 + 0.5) * step;
        for sx in 0..sub {
            sum += field(x0 + (sx as f32 + 0.5) * step, fy, size, rough, key);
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
            let n = averaged(ix as f32 * 7.31 * scale, iy as f32 * 7.31 * scale, step, sub, size, rough, key) * inv_n;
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
    let size = finite_or(p.size, 1.0).clamp(0.5, 4.0);
    let rough = finite_or(p.roughness, 0.0).clamp(0.0, 100.0) / 100.0;
    let scale = finite_or(p.scale, 1.0).clamp(0.05, 1.0e4);
    let k = STRENGTH * amount / 100.0;
    let sub = (scale - 1.0e-3).ceil().clamp(1.0, MAX_SUB as f32) as u32;
    let step = scale / sub as f32;
    let base_key = mix32(p.seed.wrapping_add(0x9E37_79B9));
    let keys = [base_key, mix32(base_key ^ 0x0100_0193), mix32(base_key ^ 0x0200_03A7)];
    let channels = if p.colour { 3 } else { 1 };
    let mut inv_n = 1.0 / (sub * sub) as f32;
    let mut var = averaged_variance(size, rough, scale, sub, keys[0], inv_n);
    if scale > sub as f32 && var > 0.0 {
        // More pixels covered than sampled: the samples are (nearly) independent, so their mean is
        // too loud; scale it to what averaging every covered pixel would leave.
        let comp = (box_variance(size, rough, scale) / var).sqrt().min(1.0);
        inv_n *= comp;
        var *= comp * comp;
    }

    img.data_mut().par_chunks_exact_mut(w * 4).enumerate().for_each(|(y, row)| {
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let (r, g, b) = (px[0], px[1], px[2]);
            if !(r.is_finite() && g.is_finite() && b.is_finite()) {
                continue;
            }
            if r <= 0.0 && g <= 0.0 && b <= 0.0 {
                continue;
            }
            let mut noise = [0.0f32; 3];
            for (n, &key) in noise.iter_mut().zip(&keys).take(channels) {
                *n = averaged(x as f32 * scale, y as f32 * scale, step, sub, size, rough, key) * inv_n;
            }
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
                let n = if p.colour { noise[c] } else { noise[0] };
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
            let p = GrainParams { amount: 100.0, size, roughness: 50.0, colour: false, seed: 3, scale: 1.0 };
            let full = with(p, flat(1024, 1024, [0.18; 3]));
            for k in [8u32, 16] {
                let expect = mean_var(&plane(&box_down(&full, k))).1;
                let n = 1024 / k;
                let preview = with(GrainParams { scale: k as f32, ..p }, flat(n, n, [0.18; 3]));
                let got = mean_var(&plane(&preview)).1;
                assert!((got / expect - 1.0).abs() < 0.15, "size {size}, scale {k}: {got} vs {expect}");
            }
        }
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
