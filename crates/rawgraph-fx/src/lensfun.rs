//! Lens correction from a lensfun profile ([`rawgraph_core::LensfunProfile`]).
//!
//! Radii are `rho = distance from the image centre / half the image diagonal` (1 = corner); the
//! optical centre is the image centre (lensfun's per-lens centre offsets are 0 for every lens of the
//! bundled files). For every output pixel the source position is the output position scaled about the
//! centre by `s`:
//!
//! ```text
//! green: s_g = 1 + amount (f(rho) - 1),  f = c0 + c1 rho + c2 rho^2 + c3 rho^3 + c4 rho^4
//! red / blue: s = s_g * t(r_g),  r_g = rho s_g,  t = t0 + t1 r_g + t2 r_g^2
//! ```
//!
//! (lensfun applies the distortion first and the TCA to the distorted coordinates; `amount` blends
//! the distortion between none (0) and the full profile (1), above 1 it overcorrects.) Sampling is
//! the bicubic of [`crate::lens`]; the output has the size of the input, source positions outside
//! the image give transparent black with a half pixel soft edge, like the DNG warp.
//!
//! The vignette is a gain `1 + amount (1 / (1 + k0 r^2 + k1 r^4 + k2 r^6) - 1)` on RGB, evaluated at
//! the pixel's position in the *uncorrected* picture, so it has to run before the warp.

use rawgraph_core::ImageBuf;
use rayon::prelude::*;

use crate::lens::{fin, sample};
use crate::util::transparent;

/// Largest gain the vignette correction applies.
const MAX_GAIN: f64 = 16.0;

fn poly4(c: &[f64; 5], x: f64) -> f64 {
    c[0] + x * (c[1] + x * (c[2] + x * (c[3] + x * c[4])))
}

fn cover(p: (f64, f64), w: usize, h: usize) -> f32 {
    let ex = p.0.min(w as f64 - p.0) + 0.5;
    let ey = p.1.min(h as f64 - p.1) + 0.5;
    if ex.is_nan() || ey.is_nan() {
        0.0
    } else {
        ex.min(ey).clamp(0.0, 1.0) as f32
    }
}

/// Distortion (`distortion`, scaled by `amount`) and chromatic aberration (`tca`: red, blue) of a
/// lensfun profile. Both `None` (or an identity result) returns a clone of `img`.
pub fn lensfun_warp(img: &ImageBuf, distortion: Option<[f64; 5]>, tca: Option<[[f64; 3]; 2]>, amount: f64) -> ImageBuf {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let amount = fin(amount, 1.0).clamp(0.0, 4.0);
    let dist = distortion.map(|c| c.map(|v| fin(v, 0.0))).filter(|_| amount > 0.0);
    let tca = tca.map(|t| t.map(|p| p.map(|v| fin(v, 0.0))));
    if w == 0 || h == 0 || img.data().len() < w * h * 4 || (dist.is_none() && tca.is_none()) {
        return img.clone();
    }
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    let m = cx.hypot(cy);
    let src = img.data();
    let mut out = transparent(img.width(), img.height());
    out.data_mut().par_chunks_exact_mut(w * 4).enumerate().for_each(|(y, row)| {
        let dy = y as f64 + 0.5 - cy;
        for (x, o) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let dx = x as f64 + 0.5 - cx;
            let rho = dx.hypot(dy) / m;
            let s_g = dist.map_or(1.0, |c| 1.0 + amount * (poly4(&c, rho) - 1.0));
            let r_g = rho * s_g;
            let scale = |ch: usize| match (&tca, ch) {
                (Some(t), 0) => s_g * (t[0][0] + r_g * (t[0][1] + r_g * t[0][2])),
                (Some(t), 2) => s_g * (t[1][0] + r_g * (t[1][1] + r_g * t[1][2])),
                _ => s_g,
            };
            let pos = |ch: usize| {
                let s = scale(ch);
                (cx + dx * s, cy + dy * s)
            };
            let pg = pos(1);
            let cov_g = cover(pg, w, h);
            if cov_g <= 0.0 || !pg.0.is_finite() || !pg.1.is_finite() {
                continue;
            }
            let mut v = [0.0f32; 4];
            for (c, vc) in v.iter_mut().enumerate().take(3) {
                let p = if tca.is_some() { pos(c) } else { pg };
                // A red / blue position off the picture falls back to the green one.
                let p = if cover(p, w, h) > 0.0 { p } else { pg };
                *vc = sample(src, w, h, p.0 as f32 - 0.5, p.1 as f32 - 0.5, c, c + 1)[c];
            }
            v[3] = sample(src, w, h, pg.0 as f32 - 0.5, pg.1 as f32 - 0.5, 3, 4)[3] * cov_g;
            o.copy_from_slice(&v);
        }
    });
    out
}

/// Vignetting correction `k` (`1 / (1 + k0 r^2 + k1 r^4 + k2 r^6)`, `r` = `rho`), scaled by `amount`.
/// Alpha is untouched; all-zero `k` or zero `amount` leave the picture bit-exact.
pub fn lensfun_vignette(img: &mut ImageBuf, k: [f64; 3], amount: f64) {
    let k = k.map(|v| fin(v, 0.0));
    let amount = fin(amount, 1.0).clamp(0.0, 4.0);
    let (w, h) = (img.width() as usize, img.height() as usize);
    if k == [0.0; 3] || amount == 0.0 || w == 0 || h == 0 || img.data().len() < w * h * 4 {
        return;
    }
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    let m = cx.hypot(cy);
    img.data_mut().par_chunks_exact_mut(w * 4).enumerate().for_each(|(y, row)| {
        let dy = (y as f64 + 0.5 - cy) / m;
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let dx = (x as f64 + 0.5 - cx) / m;
            let r2 = dx * dx + dy * dy;
            let den = 1.0 + r2 * (k[0] + r2 * (k[1] + r2 * k[2]));
            if den <= 1.0 / MAX_GAIN {
                continue;
            }
            let g = (1.0 + amount * (1.0 / den - 1.0)).clamp(0.0, MAX_GAIN) as f32;
            px[0] *= g;
            px[1] *= g;
            px[2] *= g;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opaque picture with every colour channel at `v`.
    fn flat(w: u32, h: u32, v: f32) -> ImageBuf {
        let data = (0..w * h).flat_map(|_| [v, v, v, 1.0]).collect();
        ImageBuf::from_rgba(w, h, data).expect("buf")
    }

    #[test]
    fn identity_inputs_clone_the_picture() {
        let img = flat(8, 6, 0.5);
        assert_eq!(lensfun_warp(&img, None, None, 1.0).data(), img.data());
        assert_eq!(lensfun_warp(&img, Some([1.0, 0.0, 0.0, 0.0, 0.0]), None, 0.0).data(), img.data());
        let mut v = img.clone();
        lensfun_vignette(&mut v, [0.0; 3], 1.0);
        assert_eq!(v.data(), img.data());
    }

    #[test]
    fn vignette_brightens_the_corner_by_the_inverse_polynomial() {
        let mut img = flat(40, 30, 0.5);
        lensfun_vignette(&mut img, [-0.5, 0.0, 0.0], 1.0);
        let at = |x: usize, y: usize| img.data()[(y * 40 + x) * 4];
        // Corner pixel centre: rho^2 = 1 - small; gain close to 1 / (1 - 0.5) = 2.
        assert!(at(0, 0) > 0.5 * 1.8 && at(0, 0) < 0.5 * 2.05, "{}", at(0, 0));
        // Centre: no change to within the tiny rho there.
        assert!((at(20, 15) - 0.5).abs() < 0.01);
        // Half amount: halfway between.
        let mut half = flat(40, 30, 0.5);
        lensfun_vignette(&mut half, [-0.5, 0.0, 0.0], 0.5);
        let corner = half.data()[0];
        assert!((corner - (0.5 + (at(0, 0) - 0.5) / 2.0)).abs() < 1e-4, "{corner}");
    }

    #[test]
    fn distortion_moves_the_source_radius_by_the_polynomial() {
        // f = 1 + 0.1 rho^2: the corner samples from 1.1 x its radius, outside the picture: transparent.
        let img = flat(40, 30, 0.5);
        let out = lensfun_warp(&img, Some([1.0, 0.0, 0.1, 0.0, 0.0]), None, 1.0);
        assert!(out.data()[3].abs() < 1e-9, "the corner has no source");
        let mid = (15 * 40 + 20) * 4;
        assert!((out.data()[mid] - 0.5).abs() < 1e-5 && out.data()[mid + 3] > 0.99);
        // Barrel correction `f < 1` samples inside: the whole picture stays opaque.
        let inward = lensfun_warp(&img, Some([1.0, 0.0, -0.1, 0.0, 0.0]), None, 1.0);
        assert!(inward.data().as_chunks::<4>().0.iter().all(|p| p[3] > 0.99));
    }

    #[test]
    fn tca_shifts_only_red_and_blue() {
        // A vertical edge at x = 20: red sampled from further out moves the edge.
        let (w, h) = (40u32, 30u32);
        let mut d = vec![0.0f32; (w * h * 4) as usize];
        for (i, px) in d.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = (i as u32) % w;
            let v = if x >= 30 { 1.0 } else { 0.0 };
            px.copy_from_slice(&[v, v, v, 1.0]);
        }
        let img = ImageBuf::from_rgba(w, h, d).expect("buf");
        let out = lensfun_warp(&img, None, Some([[1.1, 0.0, 0.0], [1.0, 0.0, 0.0]]), 1.0);
        let row = 15 * w as usize;
        let px = |x: usize| &out.data()[(row + x) * 4..(row + x) * 4 + 4];
        // Pixel centre x = 28 (dx 8.5): red samples at 20 + 8.5 * 1.1 = 29.35, still left of the edge (30);
        // x = 29 (dx 9.5): 30.45, past it. Green and blue are unchanged.
        assert!(px(28)[0] < 0.2 && px(29)[0] > 0.4, "{:?} {:?}", px(28), px(29));
        assert!(px(29)[1] < 0.2 && px(29)[2] < 0.2, "green and blue keep the edge at 30");
    }
}
