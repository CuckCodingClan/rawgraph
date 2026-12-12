//! Lightroom-like unsharp mask on luminance.

use rawgraph_core::ops;
use rawgraph_core::{ImageBuf, MaskBuf};
use rayon::prelude::*;

use crate::util::{c01, finite_or, luma, mask_plane, smoothstep};

/// Offset added to the local luminance wherever a detail is made relative to it, so the
/// relative detail stays defined (and shadow noise stays tame) near black. About 3 stops below
/// middle grey.
const EPS: f32 = 0.02;
/// Luminances at or below this stay untouched (no division by a near-zero Y).
const MIN_Y: f32 = 1.0e-6;
/// Gain of the unsharp mask at Amount 100: `Y' = Y + 1.2 * (Y - G(Y))`. Amount 40 (the default)
/// is a gain of 0.48 and Amount 150 (the maximum) 1.8. With a 1 px radius on a 24 MP file at full
/// size this is the mild, clean look of Lightroom's default (Amount 40, Radius 1.0).
const GAIN: f32 = 1.2;
/// Soft-clip threshold of the relative high pass at Detail 0 (5 % of the local luminance).
const DAMP_FLOOR: f32 = 0.05;
/// How fast the soft-clip threshold grows with Detail (see [`damping_threshold`]).
const DAMP_SCALE: f32 = 0.3;
/// Relative edge strength (contrast across one radius) that passes the Masking 100 mask fully.
/// The strength is measured on the BLURRED luminance, so even a hard 1:5 step reaches only about
/// 0.33 (a 0.5 limit left strong edges at 56 % of the full effect); 0.25 passes every clear edge
/// fully while flat noise (strength about 1e-5) and a 4 % contrast edge (about 0.01) stay shut.
const EDGE_FULL: f32 = 0.25;
/// The mask starts to open at this fraction of the full-pass edge strength.
const EDGE_START: f32 = 0.25;
/// Radii (sigma, pixels) below this use a true Gaussian; above, the core box-blur approximation.
const GAUSS_MAX_SIGMA: f32 = 4.0;

/// Normalised Gaussian taps for `sigma`, radius `ceil(3 sigma)` (at least 1).
fn gaussian_taps(sigma: f32) -> Vec<f32> {
    let r = (3.0 * sigma).ceil().max(1.0) as i32;
    let mut taps: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
    let sum: f32 = taps.iter().sum();
    taps.iter_mut().for_each(|t| *t /= sum);
    taps
}

/// Separable true Gaussian on a single-channel plane, edge-clamped.
fn gaussian_plane(src: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    let taps = gaussian_taps(sigma);
    let r = taps.len() / 2;
    // Horizontal pass: pad each row with replicated edges, then accumulate tap by tap.
    let mut tmp = vec![0.0f32; w * h];
    tmp.par_chunks_exact_mut(w).zip(src.par_chunks_exact(w)).for_each_init(
        || vec![0.0f32; w + 2 * r],
        |pad, (out, row)| {
            pad[..r].fill(row[0]);
            pad[r..r + w].copy_from_slice(row);
            pad[r + w..].fill(row[w - 1]);
            out.fill(0.0);
            for (k, &t) in taps.iter().enumerate() {
                for (o, p) in out.iter_mut().zip(&pad[k..k + w]) {
                    *o += t * p;
                }
            }
        },
    );
    // Vertical pass: each output row is a weighted sum of whole input rows.
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_exact_mut(w).enumerate().for_each(|(y, row)| {
        for (k, &t) in taps.iter().enumerate() {
            let sy = (y + k).saturating_sub(r).min(h - 1);
            for (o, p) in row.iter_mut().zip(&tmp[sy * w..sy * w + w]) {
                *o += t * p;
            }
        }
    });
    out
}

/// Blur of a plane: true Gaussian for small sigma, the core three-pass box blur otherwise.
fn blur_plane(src: Vec<f32>, w: u32, h: u32, sigma: f32) -> Vec<f32> {
    if sigma < GAUSS_MAX_SIGMA {
        return gaussian_plane(&src, w as usize, h as usize, sigma);
    }
    let mut lanes = ImageBuf::new(w, h);
    lanes.data_mut().par_chunks_exact_mut(4).zip(src.par_iter()).for_each(|(l, &v)| l.fill(v));
    drop(src);
    let blurred = ops::blur(&lanes, sigma);
    blurred.data().par_chunks_exact(4).map(|p| p[0]).collect()
}

/// Soft-clip threshold `t` of the relative high pass for a Detail of 0..100, `None` at 100
/// (no damping). `t = 0.05 + 0.3 d / (1 - d)` with `d = detail / 100`: 0.05 at Detail 0, 0.15 at
/// the default 25, 0.3 at 50 and unbounded at 100. A high-pass value `h` becomes
/// `h t / (t + |h|)`: fine texture (|h| much smaller than t) passes almost unchanged, a strong
/// edge (|h| much larger than t) is limited to about `t`, which is what keeps halos small.
pub fn damping_threshold(detail: f32) -> Option<f32> {
    let d = finite_or(detail, 100.0).clamp(0.0, 100.0) / 100.0;
    if d >= 1.0 {
        None
    } else {
        Some(DAMP_FLOOR + DAMP_SCALE * d / (1.0 - d))
    }
}

/// Smoothstep edges `(start, full)` of the edge mask for a Masking of 0..100, `None` at 0
/// (sharpen everywhere). `full = 0.25 m` and `start = 0.25 full` with `m = masking / 100`, in units
/// of the relative edge strength (see [`sharpen`]).
pub fn edge_thresholds(masking: f32) -> Option<(f32, f32)> {
    let m = finite_or(masking, 0.0).clamp(0.0, 100.0) / 100.0;
    if m <= 0.0 {
        return None;
    }
    let full = EDGE_FULL * m;
    Some((EDGE_START * full, full))
}

/// Unsharp gain for an Amount of 0..150: `amount / 100 * 1.2` (40 = 0.48, 150 = 1.8). Non-finite
/// and negative amounts count as 0.
pub fn sharpen_gain(amount: f32) -> f32 {
    finite_or(amount, 0.0).max(0.0) / 100.0 * GAIN
}

/// Lightroom-like unsharp mask on luminance only, in linear light.
///
/// * `amount` 0..150: `gain = amount / 100 * 1.2` ([`sharpen_gain`], 40 = 0.48). 0 returns a clone.
/// * `radius_px` > 0: sigma of the Gaussian in pixels of THIS image. The caller scales the
///   Radius control (pixels of the full-size file) by the render's resolution factor, so a
///   reduced preview sharpens the same picture detail as the export. Below 4 px a true Gaussian,
///   above it the core box-blur approximation. 0 or less returns a clone.
/// * `detail` 0..100: halo damping, see [`damping_threshold`]. With `Y` the pixel luminance
///   (ACEScg), `G` its Gaussian blur and `b = max(G, 0) + 0.02`, the relative high pass is
///   `h = (Y - G) / b`, soft-clipped to `h' = h t / (t + |h|)`. Detail 100 leaves `h` alone
///   (a plain linear unsharp mask).
/// * `masking` 0..100: edge mask from the gradient magnitude of `G` (already a slightly blurred
///   luminance). `e = |grad G| * radius_px / b` is the relative luminance change across one
///   radius (central differences, per pixel, so it does not depend on the resolution); the mask is
///   `smoothstep(0.25 f, f, e)` with `f = 0.25 * masking / 100`. Masking 0 sharpens everywhere,
///   100 only strong edges, flat noise stays untouched.
/// * `mask` (optional control map): scales the gain per pixel.
///
/// The new luminance is `Y' = max(Y + gain * mask * h' * b, 0)` and RGB is multiplied by `Y' / Y`,
/// so hue and saturation of the pixel are kept (no colour fringes). Pixels with `Y <= 1e-6` are
/// left alone and alpha is untouched. HDR values are fine: the detail is relative to the
/// local luminance.
pub fn sharpen(img: &ImageBuf, amount: f32, radius_px: f32, detail: f32, masking: f32, mask: Option<&MaskBuf>) -> ImageBuf {
    let amount = finite_or(amount, 0.0).max(0.0);
    let radius = finite_or(radius_px, 0.0);
    if amount == 0.0 || radius <= 0.0 || img.width() == 0 || img.height() == 0 {
        return img.clone();
    }
    let gain = sharpen_gain(amount);
    let damp = damping_threshold(detail);
    let edge = edge_thresholds(masking);
    let (w, h) = (img.width(), img.height());
    let (wu, hu) = (w as usize, h as usize);

    let mut plane = vec![0.0f32; wu * hu];
    plane.par_iter_mut().zip(img.data().par_chunks_exact(4)).for_each(|(y, px)| {
        *y = luma(px[0], px[1], px[2]).max(0.0);
    });
    let blurred = blur_plane(plane.clone(), w, h, radius);
    let control = mask.map(|m| mask_plane(m, w, h));
    // Magnitude of the gradient of the blurred luminance at pixel `i` (central differences).
    let gradient = |i: usize| -> f32 {
        let (x, y) = (i % wu, i / wu);
        let gx = blurred[y * wu + (x + 1).min(wu - 1)] - blurred[y * wu + x.saturating_sub(1)];
        let gy = blurred[(y + 1).min(hu - 1) * wu + x] - blurred[y.saturating_sub(1) * wu + x];
        0.5 * gx.hypot(gy)
    };

    let mut out = img.clone();
    out.data_mut().par_chunks_exact_mut(4).enumerate().for_each(|(i, px)| {
        let y0 = plane[i];
        if y0 <= MIN_Y {
            return;
        }
        let b = blurred[i].max(0.0) + EPS;
        let mut high = (y0 - blurred[i]) / b;
        if let Some(t) = damp {
            high *= t / (t + high.abs());
        }
        let mut amt = gain;
        if let Some(p) = &control {
            amt *= c01(p[i]);
        }
        if let Some((start, full)) = edge {
            amt *= smoothstep(start, full, gradient(i) * radius / b);
        }
        if amt == 0.0 {
            return;
        }
        let scale = (y0 + amt * high * b).max(0.0) / y0;
        if scale.is_finite() {
            px[0] *= scale;
            px[1] *= scale;
            px[2] *= scale;
        }
    });
    out
}
