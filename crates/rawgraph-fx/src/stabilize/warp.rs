//! Warp of a picture by a stabilisation similarity (Catmull-Rom or bilinear, in linear light).

use rawgraph_core::ImageBuf;
use rayon::prelude::*;

use super::path::Crop;
use super::Sim;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// Outside the source: transparent black.
    Transparent,
    /// Outside the source: the picture mirrored at its border.
    Mirror,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interp {
    Bilinear,
    Bicubic,
}

/// Output size of a `w` x `h` source under `crop` (the same factor for every frame of a sequence).
pub fn crop_size(w: u32, h: u32, crop: &Crop) -> (u32, u32) {
    (((w as f64 * crop.k).round() as u32).clamp(1, w.max(1)), ((h as f64 * crop.k).round() as u32).clamp(1, h.max(1)))
}

fn mirror(i: i64, n: i64) -> usize {
    let m = 2 * n;
    let mut i = i.rem_euclid(m);
    if i >= n {
        i = m - 1 - i;
    }
    i as usize
}

fn cr(t: f32) -> [f32; 4] {
    let (t2, t3) = (t * t, t * t * t);
    [(-0.5 * t3 + t2 - 0.5 * t), (1.5 * t3 - 2.5 * t2 + 1.0), (-1.5 * t3 + 2.0 * t2 + 0.5 * t), (0.5 * t3 - 0.5 * t2)]
}

/// Moves `src` by `corr` (source normalised coordinates to output coordinates). The output covers the
/// `crop` rectangle (`Crop::FULL` = the whole picture) at the source's pixel size times `crop.k`.
pub fn warp(src: &ImageBuf, corr: &Sim, crop: &Crop, edge: Edge, interp: Interp) -> ImageBuf {
    let (w, h) = (src.width() as usize, src.height() as usize);
    let (ow, oh) = crop_size(src.width(), src.height(), crop);
    let (ow, oh) = (ow as usize, oh as usize);
    let l = w.max(h) as f64;
    let inv = corr.inverse();
    let data = src.data();
    let mut out = vec![0.0f32; ow * oh * 4];
    out.par_chunks_mut(ow * 4).enumerate().for_each(|(oy, row)| {
        for ox in 0..ow {
            let v = [crop.cx + (ox as f64 + 0.5 - ow as f64 / 2.0) / l, crop.cy + (oy as f64 + 0.5 - oh as f64 / 2.0) / l];
            let q = inv.apply(v);
            let (sx, sy) = (q[0] * l + w as f64 / 2.0 - 0.5, q[1] * l + h as f64 / 2.0 - 0.5);
            let px = &mut row[ox * 4..ox * 4 + 4];
            if edge == Edge::Transparent && (sx < -0.5 || sy < -0.5 || sx > w as f64 - 0.5 || sy > h as f64 - 0.5) {
                continue; // transparent black
            }
            let idx = |x: i64, y: i64| {
                let (xx, yy) = match edge {
                    Edge::Mirror => (mirror(x, w as i64), mirror(y, h as i64)),
                    Edge::Transparent => (x.clamp(0, w as i64 - 1) as usize, y.clamp(0, h as i64 - 1) as usize),
                };
                (yy * w + xx) * 4
            };
            let (x0, y0) = (sx.floor(), sy.floor());
            let (fx, fy) = ((sx - x0) as f32, (sy - y0) as f32);
            let (x0, y0) = (x0 as i64, y0 as i64);
            match interp {
                Interp::Bilinear => {
                    for c in 0..4 {
                        let g = |x: i64, y: i64| data[idx(x, y) + c];
                        let top = g(x0, y0) + (g(x0 + 1, y0) - g(x0, y0)) * fx;
                        let bot = g(x0, y0 + 1) + (g(x0 + 1, y0 + 1) - g(x0, y0 + 1)) * fx;
                        px[c] = top + (bot - top) * fy;
                    }
                }
                Interp::Bicubic => {
                    let (wx, wy) = (cr(fx), cr(fy));
                    for c in 0..4 {
                        let mut acc = 0.0;
                        for (j, wyj) in wy.iter().enumerate() {
                            let mut r = 0.0;
                            for (i, wxi) in wx.iter().enumerate() {
                                r += wxi * data[idx(x0 - 1 + i as i64, y0 - 1 + j as i64) + c];
                            }
                            acc += wyj * r;
                        }
                        px[c] = acc;
                    }
                }
            }
            for c in 0..3 {
                px[c] = px[c].max(0.0);
            }
            px[3] = px[3].clamp(0.0, 1.0);
        }
    });
    ImageBuf::from_rgba(ow as u32, oh as u32, out).unwrap_or_else(|| ImageBuf::new(0, 0))
}
