//! Defringe: removes purple and green colour fringes (longitudinal chromatic aberration) along
//! high-contrast edges, like Lightroom's Defringe.
//!
//! Steps, all on scene-linear ACEScg data:
//! 1. Sobel gradient of the perceptual luminance `t = Y / (Y + 0.18)` (so the edge test does not
//!    depend on exposure), turned into an edge weight with a smoothstep over the gradient strength.
//! 2. The edge weight is dilated by `radius` pixels (separable max filter): fringes sit next to the
//!    edge, not on it.
//! 3. Pixels whose hue lies in the purple or green hue range (soft 10 degree borders, ranges wrap
//!    around 360) lose chroma: `rgb' = rgb - k (rgb - Y)` with `k = amount / 20 * hue weight * edge
//!    weight`. The pixel moves towards its own luminance `Y`, so luminance is kept.
//!
//! Hue is the chroma-vector hue of [`crate::util::chroma_vec`] (0 red, 120 green, 240 blue,
//! 300 magenta). Amount 0 (both colours) returns the image unchanged, bit for bit.

use rawgraph_core::ImageBuf;
use rayon::prelude::*;

use crate::util::{chroma_vec, finite_or, luma, perceptual, smoothstep};

/// Largest amount (Lightroom scale); an amount of 20 removes the chroma completely.
pub const AMOUNT_MAX: f32 = 20.0;
/// Largest dilation radius in pixels.
pub const RADIUS_MAX_PX: f32 = 32.0;
/// Width of the soft border outside a hue range, degrees.
const HUE_SOFT: f32 = 10.0;
/// Sobel gradient of the perceptual luminance (per pixel) below which a pixel is no edge ...
const EDGE_LO: f32 = 0.03;
/// ... and above which it is a full edge.
const EDGE_HI: f32 = 0.12;

/// Parameters of one Defringe evaluation. Hue ranges are in degrees and may wrap (`lo > hi`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Defringe {
    pub purple_amount: f32,
    pub purple_lo: f32,
    pub purple_hi: f32,
    pub green_amount: f32,
    pub green_lo: f32,
    pub green_hi: f32,
    /// Dilation of the edge map in pixels of this image (already scaled for a reduced preview).
    pub radius_px: f32,
}

impl Default for Defringe {
    fn default() -> Self {
        Self { purple_amount: 0.0, purple_lo: 260.0, purple_hi: 320.0, green_amount: 0.0, green_lo: 70.0, green_hi: 130.0, radius_px: 2.0 }
    }
}

/// Amount 0..=20 as a 0..1 fraction (non-finite counts as 0).
fn fraction(amount: f32) -> f32 {
    finite_or(amount, 0.0).clamp(0.0, AMOUNT_MAX) / AMOUNT_MAX
}

impl Defringe {
    /// True when the node cannot change a pixel.
    pub fn is_identity(&self) -> bool {
        fraction(self.purple_amount) <= 0.0 && fraction(self.green_amount) <= 0.0
    }

    fn radius(&self) -> usize {
        finite_or(self.radius_px, 0.0).round().clamp(0.0, RADIUS_MAX_PX) as usize
    }
}

/// Weight 0..1 of hue `h` (degrees) for the range `lo..hi` (degrees, wraps when `lo > hi`): 1
/// inside, falling smoothly to 0 over 10 degrees outside. A range of 360 degrees or more takes every hue.
pub fn hue_weight(h: f32, lo: f32, hi: f32) -> f32 {
    if !(h.is_finite() && lo.is_finite() && hi.is_finite()) {
        return 0.0;
    }
    if (hi - lo).abs() >= 360.0 {
        return 1.0;
    }
    let span = (hi - lo).rem_euclid(360.0);
    let d = (h - lo).rem_euclid(360.0);
    if d <= span {
        return 1.0;
    }
    let outside = (d - span).min(360.0 - d);
    1.0 - smoothstep(0.0, HUE_SOFT, outside)
}

/// Edge weight 0..1 of a luminance gradient strength.
pub fn edge_weight(gradient: f32) -> f32 {
    smoothstep(EDGE_LO, EDGE_HI, gradient)
}

/// Moves `rgb` towards its luminance by `k` (0 = unchanged, 1 = grey). Luminance is kept.
pub fn chroma_reduce(rgb: [f32; 3], k: f32) -> [f32; 3] {
    let y = luma(rgb[0], rgb[1], rgb[2]);
    [rgb[0] - k * (rgb[0] - y), rgb[1] - k * (rgb[1] - y), rgb[2] - k * (rgb[2] - y)]
}

/// Chroma reduction 0..1 of a pixel next to an edge of weight `edge`.
fn strength(p: &Defringe, rgb: [f32; 3], edge: f32) -> f32 {
    let (a, b) = chroma_vec(rgb[0], rgb[1], rgb[2]);
    let c = a.hypot(b);
    if !c.is_finite() || c <= 0.0 {
        return 0.0;
    }
    let h = b.atan2(a).to_degrees().rem_euclid(360.0);
    let purple = fraction(p.purple_amount) * hue_weight(h, p.purple_lo, p.purple_hi);
    let green = fraction(p.green_amount) * hue_weight(h, p.green_lo, p.green_hi);
    (purple + green).min(1.0) * edge
}

/// Perceptual luminance plane (non-finite pixels count as black).
fn perceptual_plane(img: &ImageBuf) -> Vec<f32> {
    img.data()
        .par_chunks_exact(4)
        .map(|p| {
            let y = luma(p[0], p[1], p[2]);
            if y.is_finite() {
                perceptual(y)
            } else {
                0.0
            }
        })
        .collect()
}

/// Sobel gradient magnitude per pixel (edge-clamped), in luminance units per pixel.
fn gradient_plane(t: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_exact_mut(w).enumerate().for_each(|(y, row)| {
        let (y0, y1) = (y.saturating_sub(1), (y + 1).min(h - 1));
        let (r0, r1, r2) = (&t[y0 * w..y0 * w + w], &t[y * w..y * w + w], &t[y1 * w..y1 * w + w]);
        for (x, o) in row.iter_mut().enumerate() {
            let (x0, x1) = (x.saturating_sub(1), (x + 1).min(w - 1));
            let gx = (r0[x1] - r0[x0]) + 2.0 * (r1[x1] - r1[x0]) + (r2[x1] - r2[x0]);
            let gy = (r2[x0] + 2.0 * r2[x] + r2[x1]) - (r0[x0] + 2.0 * r0[x] + r0[x1]);
            *o = gx.hypot(gy) / 8.0;
        }
    });
    out
}

/// Horizontal max filter of radius `r`.
fn max_rows(src: &[f32], w: usize, r: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; src.len()];
    out.par_chunks_exact_mut(w).zip(src.par_chunks_exact(w)).for_each(|(o, row)| {
        for (x, v) in o.iter_mut().enumerate() {
            let (lo, hi) = (x.saturating_sub(r), (x + r).min(w - 1));
            *v = row[lo..=hi].iter().fold(0.0f32, |m, &e| m.max(e));
        }
    });
    out
}

/// Vertical max filter of radius `r`.
fn max_cols(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; src.len()];
    out.par_chunks_exact_mut(w).enumerate().for_each(|(y, row)| {
        let (lo, hi) = (y.saturating_sub(r), (y + r).min(h - 1));
        for sy in lo..=hi {
            for (o, &s) in row.iter_mut().zip(&src[sy * w..sy * w + w]) {
                *o = o.max(s);
            }
        }
    });
    out
}

/// Edge weight per pixel, dilated by `radius` pixels.
pub(crate) fn edge_map(img: &ImageBuf, radius: usize) -> Vec<f32> {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let mut edge = gradient_plane(&perceptual_plane(img), w, h);
    edge.par_iter_mut().for_each(|g| *g = edge_weight(*g));
    if radius == 0 {
        return edge;
    }
    max_cols(&max_rows(&edge, w, radius), w, h, radius)
}

/// Defringe. Pixels away from edges, outside both hue ranges or without chroma stay as they are;
/// alpha is never touched.
pub fn defringe(img: &ImageBuf, p: &Defringe) -> ImageBuf {
    let mut out = img.clone();
    if p.is_identity() || img.width() == 0 || img.height() == 0 {
        return out;
    }
    let edge = edge_map(img, p.radius());
    out.data_mut().par_chunks_exact_mut(4).zip(edge.par_iter()).for_each(|(px, &e)| {
        if e <= 0.0 {
            return;
        }
        let rgb = [px[0], px[1], px[2]];
        let k = strength(p, rgb, e);
        if k > 0.0 {
            let out = chroma_reduce(rgb, k);
            px[..3].copy_from_slice(&out);
        }
    });
    out
}
