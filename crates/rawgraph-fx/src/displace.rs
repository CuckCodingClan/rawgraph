//! Displace: moves the pixels of an image by a map.
//!
//! Inverse mapping: `out(x) = in(x - d(x))`, `d` being the displacement the map gives at `x`, in pixels.
//! A positive `d` therefore moves the picture content in the direction of `d` (a push to the right
//! moves content to the right). The map is resampled (bilinear, pixel centres) to the image size.
//!
//! * Offset mode: `d = (R, G) * amount_px`; the channels are signed floats, 0 = no move, 1 = `amount_px`.
//! * Direction mode: the hue of the map colour is the direction angle (the convention of the Filter node's
//!   "Direction (hue)": 0 = red = to the right, hue sectors of 60 degrees, y down) and the brightness (the
//!   largest channel) is the strength 0..1; grey has no direction and does not move.

use std::f32::consts::FRAC_PI_3;

use rawgraph_core::ImageBuf;
use rayon::prelude::*;

use crate::util::bilinear;

/// What happens to samples that fall outside the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edges {
    /// Repeat the border pixel.
    Clamp,
    /// Reflect at the border.
    Mirror,
    /// Border colour with alpha 0.
    Transparent,
}

impl Edges {
    /// From the stored choice index (Clamp, Mirror, Transparent).
    pub fn from_index(i: usize) -> Self {
        match i {
            1 => Edges::Mirror,
            2 => Edges::Transparent,
            _ => Edges::Clamp,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplaceParams {
    /// Direction (hue) mode instead of Offset (RG).
    pub direction: bool,
    /// Distance in pixels of a map value of 1.0.
    pub amount_px: f32,
    pub edges: Edges,
    /// Catmull-Rom instead of bilinear sampling.
    pub bicubic: bool,
}

/// Displacement (x, y) of one map pixel, in units of the amount.
fn map_vector(p: [f32; 4], direction: bool) -> (f32, f32) {
    let (r, g, b) = (p[0], p[1], p[2]);
    if !(r.is_finite() && g.is_finite() && b.is_finite()) {
        return (0.0, 0.0);
    }
    if !direction {
        return (r, g);
    }
    let max = r.max(g).max(b);
    let delta = max - r.min(g).min(b);
    if delta <= 0.0 || max <= 0.0 {
        return (0.0, 0.0);
    }
    let hue = if max == r {
        ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    let a = hue * FRAC_PI_3;
    (a.cos() * max, a.sin() * max)
}

/// Reflects an index into `0..n` (period `2n`).
fn mirror(i: i64, n: i64) -> i64 {
    if n <= 1 {
        return 0;
    }
    let m = i.rem_euclid(2 * n);
    if m < n {
        m
    } else {
        2 * n - 1 - m
    }
}

#[inline]
fn fetch(data: &[f32], w: i64, h: i64, x: i64, y: i64, edges: Edges) -> [f32; 4] {
    let outside = x < 0 || y < 0 || x >= w || y >= h;
    let (xi, yi) = match edges {
        Edges::Mirror => (mirror(x, w), mirror(y, h)),
        _ => (x.clamp(0, w - 1), y.clamp(0, h - 1)),
    };
    let i = ((yi * w + xi) * 4) as usize;
    let mut px = [data[i], data[i + 1], data[i + 2], data[i + 3]];
    if outside && edges == Edges::Transparent {
        px[3] = 0.0;
    }
    px
}

/// Catmull-Rom weights of the taps at -1, 0, 1, 2 for the fraction `f`.
#[inline]
fn catmull_rom(f: f32) -> [f32; 4] {
    let (f2, f3) = (f * f, f * f * f);
    [0.5 * (-f3 + 2.0 * f2 - f), 0.5 * (3.0 * f3 - 5.0 * f2 + 2.0), 0.5 * (-3.0 * f3 + 4.0 * f2 + f), 0.5 * (f3 - f2)]
}

/// Sample of an RGBA buffer at pixel-index coordinates (pixel centres at integers).
fn sample(data: &[f32], w: usize, h: usize, x: f32, y: f32, edges: Edges, bicubic: bool) -> [f32; 4] {
    if edges == Edges::Clamp && !bicubic {
        return bilinear(data, w, h, x, y);
    }
    let (wi, hi) = (w as i64, h as i64);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (x0, y0) = (x0 as i64, y0 as i64);
    let mut out = [0.0f32; 4];
    if bicubic {
        let (wx, wy) = (catmull_rom(fx), catmull_rom(fy));
        for (j, wyj) in wy.iter().enumerate() {
            for (i, wxi) in wx.iter().enumerate() {
                let p = fetch(data, wi, hi, x0 + i as i64 - 1, y0 + j as i64 - 1, edges);
                let k = wxi * wyj;
                for (o, v) in out.iter_mut().zip(p) {
                    *o += v * k;
                }
            }
        }
    } else {
        let (wx, wy) = ([1.0 - fx, fx], [1.0 - fy, fy]);
        for (j, wyj) in wy.iter().enumerate() {
            for (i, wxi) in wx.iter().enumerate() {
                let k = wxi * wyj;
                if k == 0.0 {
                    continue;
                }
                let p = fetch(data, wi, hi, x0 + i as i64, y0 + j as i64, edges);
                for (o, v) in out.iter_mut().zip(p) {
                    *o += v * k;
                }
            }
        }
    }
    out
}

/// Displaces `img` by `map` (any size; resampled to the image). A pixel whose displacement is exactly
/// zero is copied unchanged, so a zero map gives the input back bit for bit.
pub fn displace(img: &ImageBuf, map: &ImageBuf, p: &DisplaceParams) -> ImageBuf {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let (mw, mh) = (map.width() as usize, map.height() as usize);
    if w == 0 || h == 0 || mw == 0 || mh == 0 || !p.amount_px.is_finite() {
        return img.clone();
    }
    let (src, mdata) = (img.data(), map.data());
    let (sx, sy) = (mw as f32 / w as f32, mh as f32 / h as f32);
    let same = (mw, mh) == (w, h);
    let mut out = img.clone();
    out.data_mut().par_chunks_exact_mut(w * 4).enumerate().for_each(|(y, row)| {
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let m = if same {
                let i = (y * w + x) * 4;
                [mdata[i], mdata[i + 1], mdata[i + 2], mdata[i + 3]]
            } else {
                bilinear(mdata, mw, mh, (x as f32 + 0.5) * sx - 0.5, (y as f32 + 0.5) * sy - 0.5)
            };
            let (vx, vy) = map_vector(m, p.direction);
            let (dx, dy) = (vx * p.amount_px, vy * p.amount_px);
            if dx == 0.0 && dy == 0.0 {
                continue;
            }
            let v = sample(src, w, h, x as f32 - dx, y as f32 - dy, p.edges, p.bicubic);
            px.copy_from_slice(&v);
        }
    });
    out
}
