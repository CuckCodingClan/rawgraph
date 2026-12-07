//! Pure pixel functions of the Virtual Webcam: fit / fill / mirror scaling and the conversion
//! of display-referred sRGB RGBA8 into the two wire formats (NV12 BT.709 limited, BGRA).

use rayon::prelude::*;

/// An sRGB RGBA8 picture (display-referred, what the viewer shows).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// How the picture meets the camera frame when the aspect ratios differ.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fit {
    /// Whole picture visible, black bars where the ratios differ.
    #[default]
    Fit,
    /// Frame filled, the overhang is cropped (centred).
    Fill,
}

impl Fit {
    pub fn from_index(i: usize) -> Fit {
        if i == 1 { Fit::Fill } else { Fit::Fit }
    }
}

/// Where the scaled source lands in the destination: (x, y, w, h), x/y may be negative (Fill).
pub fn placement(sw: u32, sh: u32, dw: u32, dh: u32, fit: Fit) -> (i64, i64, i64, i64) {
    let (sw, sh, dw, dh) = (i64::from(sw.max(1)), i64::from(sh.max(1)), i64::from(dw.max(1)), i64::from(dh.max(1)));
    // Compare dw/sw with dh/sh without floats.
    let width_limited = dw * sh <= dh * sw;
    let use_width = match fit {
        Fit::Fit => width_limited,
        Fit::Fill => !width_limited,
    };
    let (w, h) = if use_width {
        (dw, ((sh * dw + sw / 2) / sw).max(1))
    } else {
        (((sw * dh + sh / 2) / sh).max(1), dh)
    };
    ((dw - w) / 2, (dh - h) / 2, w, h)
}

/// Averages `factor` x `factor` blocks (edges are clamped). `factor` 1 returns a clone.
pub fn box_reduce(src: &Rgba, factor: u32) -> Rgba {
    if factor <= 1 || src.width == 0 || src.height == 0 {
        return src.clone();
    }
    let (sw, sh, f) = (src.width as usize, src.height as usize, factor as usize);
    let (w, h) = (sw.div_ceil(f), sh.div_ceil(f));
    let mut data = vec![255u8; w * h * 4];
    data.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let mut sum = [0u32; 3];
            let mut n = 0u32;
            for yy in (y * f)..((y + 1) * f).min(sh) {
                for xx in (x * f)..((x + 1) * f).min(sw) {
                    let i = (yy * sw + xx) * 4;
                    for c in 0..3 {
                        sum[c] += u32::from(src.data[i + c]);
                    }
                    n += 1;
                }
            }
            for c in 0..3 {
                row[x * 4 + c] = ((sum[c] + n / 2) / n.max(1)) as u8;
            }
        }
    });
    Rgba { width: w as u32, height: h as u32, data }
}

/// Reduces `src` by an integer factor so its long edge stays at least `long_edge`.
pub fn reduce_to_long_edge(src: &Rgba, long_edge: u32) -> Rgba {
    let long = src.width.max(src.height);
    let factor = long.checked_div(long_edge).unwrap_or(1).max(1);
    box_reduce(src, factor)
}

/// Scales `src` into a `dw` x `dh` RGBA8 frame: fit (black bars) or fill (crop), optionally
/// mirrored left-right. Bilinear; a picture much larger than the target is box-reduced first.
pub fn compose(src: &Rgba, dw: u32, dh: u32, fit: Fit, mirror: bool) -> Vec<u8> {
    let (dwu, dhu) = (dw as usize, dh as usize);
    let mut out = vec![0u8; dwu * dhu * 4];
    for px in out.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    if dwu == 0 || dhu == 0 || src.width == 0 || src.height == 0 || src.data.len() != src.width as usize * src.height as usize * 4 {
        return out;
    }
    let (px, py, pw, ph) = placement(src.width, src.height, dw, dh, fit);
    // Fast path: same size, no bars, no flip.
    if !mirror && pw == i64::from(src.width) && ph == i64::from(src.height) && pw == i64::from(dw) && ph == i64::from(dh) {
        out.copy_from_slice(&src.data);
        return out;
    }
    let reduced;
    let src = {
        let f = (src.width as i64 / pw.max(1)).min(src.height as i64 / ph.max(1)).max(1) as u32;
        if f > 1 {
            reduced = box_reduce(src, f);
            &reduced
        } else {
            src
        }
    };
    let (sw, sh) = (src.width as usize, src.height as usize);
    // Per destination column: left source index, right source index, weight of the right (0..=256).
    let cols: Vec<Option<(usize, usize, u32)>> = (0..dwu)
        .map(|x| {
            let xs = if mirror { dwu - 1 - x } else { x } as i64;
            let rel = xs - px;
            if rel < 0 || rel >= pw {
                return None;
            }
            let f = ((2 * rel + 1) * sw as i64 * 128 / pw) - 128; // 8.8 fixed point, centre aligned
            let f = f.clamp(0, (sw as i64 - 1) * 256);
            Some(((f >> 8) as usize, (((f >> 8) + 1) as usize).min(sw - 1), (f & 255) as u32))
        })
        .collect();
    out.par_chunks_mut(dwu * 4).enumerate().for_each(|(y, row)| {
        let rel = y as i64 - py;
        if rel < 0 || rel >= ph {
            return;
        }
        let f = ((2 * rel + 1) * sh as i64 * 128 / ph) - 128;
        let f = f.clamp(0, (sh as i64 - 1) * 256);
        let (y0, y1, wy) = ((f >> 8) as usize, (((f >> 8) + 1) as usize).min(sh - 1), (f & 255) as u32);
        for (x, col) in cols.iter().enumerate() {
            let Some((x0, x1, wx)) = *col else { continue };
            for c in 0..3 {
                let at = |yy: usize, xx: usize| u32::from(src.data[(yy * sw + xx) * 4 + c]);
                let top = at(y0, x0) * (256 - wx) + at(y0, x1) * wx;
                let bottom = at(y1, x0) * (256 - wx) + at(y1, x1) * wx;
                row[x * 4 + c] = ((top * (256 - wy) + bottom * wy + 32768) >> 16) as u8;
            }
        }
    });
    out
}

/// BGRA, alpha 255, same size.
pub fn rgba_to_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    out
}

// BT.709 limited range, 16.16 fixed point (coefficients already include the 219/255 and 224/255 scaling).
const KY: [i32; 3] = [11966, 40254, 4064];
const KCB: [i32; 3] = [-6595, -22189, 28784];
const KCR: [i32; 3] = [28784, -26145, -2640];

fn dot(k: &[i32; 3], r: i32, g: i32, b: i32) -> i32 {
    (k[0] * r + k[1] * g + k[2] * b + 32768) >> 16
}

/// NV12 (Y plane, then interleaved CbCr at half resolution), BT.709 limited range.
/// `None` for odd sizes or a buffer of the wrong length.
pub fn rgba_to_nv12(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 || rgba.len() != w * h * 4 {
        return None;
    }
    let mut out = vec![0u8; w * h * 3 / 2];
    let (y_plane, uv_plane) = out.split_at_mut(w * h);
    y_plane.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let i = (y * w + x) * 4;
            *o = (16 + dot(&KY, i32::from(rgba[i]), i32::from(rgba[i + 1]), i32::from(rgba[i + 2]))).clamp(16, 235) as u8;
        }
    });
    uv_plane.par_chunks_mut(w).enumerate().for_each(|(cy, row)| {
        for cx in 0..w / 2 {
            let mut s = [0i32; 3];
            for dy in 0..2 {
                for dx in 0..2 {
                    let i = ((cy * 2 + dy) * w + cx * 2 + dx) * 4;
                    for c in 0..3 {
                        s[c] += i32::from(rgba[i + c]);
                    }
                }
            }
            let (r, g, b) = ((s[0] + 2) / 4, (s[1] + 2) / 4, (s[2] + 2) / 4);
            row[cx * 2] = (128 + dot(&KCB, r, g, b)).clamp(16, 240) as u8;
            row[cx * 2 + 1] = (128 + dot(&KCR, r, g, b)).clamp(16, 240) as u8;
        }
    });
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, c: [u8; 3]) -> Rgba {
        let mut data = Vec::new();
        for _ in 0..w * h {
            data.extend_from_slice(&[c[0], c[1], c[2], 255]);
        }
        Rgba { width: w, height: h, data }
    }

    fn nv12_of(c: [u8; 3]) -> (u8, u8, u8) {
        let v = rgba_to_nv12(&solid(2, 2, c).data, 2, 2).unwrap();
        (v[0], v[4], v[5])
    }

    #[test]
    fn known_colours_convert_to_bt709_limited() {
        assert_eq!(nv12_of([0, 0, 0]), (16, 128, 128));
        assert_eq!(nv12_of([255, 255, 255]), (235, 128, 128));
        assert_eq!(nv12_of([255, 0, 0]), (63, 102, 240));
        assert_eq!(nv12_of([0, 255, 0]), (173, 42, 26));
        assert_eq!(nv12_of([0, 0, 255]), (32, 240, 118));
        let (y, cb, cr) = nv12_of([128, 128, 128]);
        assert!((124..=127).contains(&y) && cb == 128 && cr == 128, "{y} {cb} {cr}");
    }

    #[test]
    fn nv12_layout_and_refusals() {
        // 4x2: left half red, right half blue. Chroma is averaged per 2x2 block.
        let mut data = Vec::new();
        for _ in 0..2 {
            for x in 0..4 {
                data.extend_from_slice(if x < 2 { &[255, 0, 0, 255] } else { &[0, 0, 255, 255] });
            }
        }
        let v = rgba_to_nv12(&data, 4, 2).unwrap();
        assert_eq!(v.len(), 12);
        assert_eq!(&v[..4], &[63, 63, 32, 32]);
        assert_eq!(&v[8..], &[102, 240, 240, 118]);
        assert!(rgba_to_nv12(&data, 3, 2).is_none());
        assert!(rgba_to_nv12(&data[1..], 4, 2).is_none());
        assert!(rgba_to_nv12(&[], 0, 0).is_none());
    }

    #[test]
    fn bgra_swaps_channels() {
        assert_eq!(rgba_to_bgra(&[1, 2, 3, 9, 4, 5, 6, 0]), vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn placement_fit_and_fill() {
        // 4:3 picture into 16:9: fit is pillarboxed, fill is cropped top and bottom.
        assert_eq!(placement(400, 300, 1920, 1080, Fit::Fit), (240, 0, 1440, 1080));
        assert_eq!(placement(400, 300, 1920, 1080, Fit::Fill), (0, -180, 1920, 1440));
        // Same ratio: identical.
        assert_eq!(placement(1280, 720, 1920, 1080, Fit::Fit), (0, 0, 1920, 1080));
        assert_eq!(placement(1280, 720, 1920, 1080, Fit::Fill), (0, 0, 1920, 1080));
        // Wide picture: letterbox.
        assert_eq!(placement(200, 50, 640, 360, Fit::Fit), (0, 100, 640, 160));
    }

    #[test]
    fn compose_letterboxes_with_black_bars_and_opaque_alpha() {
        let out = compose(&solid(4, 4, [200, 100, 50]), 8, 4, Fit::Fit, false);
        let px = |x: usize, y: usize| &out[(y * 8 + x) * 4..(y * 8 + x) * 4 + 4];
        assert_eq!(px(0, 0), &[0, 0, 0, 255]);
        assert_eq!(px(7, 3), &[0, 0, 0, 255]);
        assert_eq!(px(4, 2), &[200, 100, 50, 255]);
        assert_eq!(px(2, 0), &[200, 100, 50, 255]);
        assert_eq!(px(1, 0), &[0, 0, 0, 255]);
    }

    #[test]
    fn compose_fill_crops_and_covers_every_pixel() {
        let out = compose(&solid(4, 4, [10, 20, 30]), 8, 4, Fit::Fill, false);
        assert!(out.as_chunks::<4>().0.iter().all(|p| *p == [10, 20, 30, 255]));
    }

    #[test]
    fn mirror_flips_left_and_right() {
        // Left column red, right column blue; same size so only the flip differs.
        let src = Rgba { width: 2, height: 2, data: vec![255, 0, 0, 255, 0, 0, 255, 255, 255, 0, 0, 255, 0, 0, 255, 255] };
        assert_eq!(compose(&src, 2, 2, Fit::Fit, false), src.data);
        let flipped = compose(&src, 2, 2, Fit::Fit, true);
        assert_eq!(&flipped[..8], &[0, 0, 255, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn scaling_keeps_flat_colours_and_blends_edges() {
        let big = solid(64, 36, [90, 90, 90]);
        assert!(compose(&big, 16, 9, Fit::Fit, false).as_chunks::<4>().0.iter().all(|p| *p == [90, 90, 90, 255]));
        let up = compose(&solid(2, 2, [255, 255, 255]), 5, 5, Fit::Fit, false);
        assert!(up.as_chunks::<4>().0.iter().all(|p| *p == [255, 255, 255, 255]));
        // Black/white halves upscaled: the middle is a mix.
        let src = Rgba { width: 2, height: 1, data: vec![0, 0, 0, 255, 255, 255, 255, 255] };
        let out = compose(&src, 4, 2, Fit::Fit, false);
        assert_eq!(out[0], 0);
        assert!(out[4] > 0 && out[4] < 128 && out[8] > 128 && out[8] < 255, "{:?}", out);
        assert_eq!(out[12], 255);
    }

    #[test]
    fn box_reduce_averages_blocks() {
        let src = Rgba { width: 2, height: 2, data: vec![0, 0, 0, 255, 100, 100, 100, 255, 200, 200, 200, 255, 100, 100, 100, 255] };
        let r = box_reduce(&src, 2);
        assert_eq!((r.width, r.height, &r.data[..]), (1, 1, &[100u8, 100, 100, 255][..]));
        let big = solid(100, 50, [1, 2, 3]);
        let r = reduce_to_long_edge(&big, 40);
        assert_eq!((r.width, r.height), (50, 25));
        assert_eq!(reduce_to_long_edge(&big, 100).width, 100);
    }

    #[test]
    fn bad_input_gives_a_black_frame_not_a_panic() {
        let out = compose(&Rgba { width: 2, height: 2, data: vec![1, 2, 3] }, 4, 2, Fit::Fit, false);
        assert!(out.as_chunks::<4>().0.iter().all(|p| *p == [0, 0, 0, 255]));
        assert!(compose(&solid(2, 2, [1, 1, 1]), 0, 0, Fit::Fit, false).is_empty());
    }
}
