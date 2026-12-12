//! Post-processing of AI masks on a scalar plane (0..1): guided-filter edge refinement, expand /
//! contract and feather. Pure CPU code, no model needed.

use std::collections::VecDeque;

use rawgraph_core::MaskBuf;

/// Pixel amounts of the node are measured on an image with this long edge and scaled in
/// proportion for other sizes, so a reduced preview and the full-size export agree.
const REFERENCE_LONG_EDGE: f32 = 2048.0;

/// `px` (a node setting) as a whole number of pixels of a `width` x `height` image.
pub(crate) fn scaled_px(px: f32, width: u32, height: u32) -> usize {
    if !px.is_finite() || px <= 0.0 {
        return 0;
    }
    (px * width.max(height) as f32 / REFERENCE_LONG_EDGE).round() as usize
}

/// Mean over a (2r+1) x (2r+1) window, shrinking at the borders (a constant plane stays constant).
pub(crate) fn box_mean(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    if r == 0 || w == 0 || h == 0 || src.len() != w * h {
        return src.to_vec();
    }
    let mut mid = vec![0.0_f32; w * h];
    for (row_in, row_out) in src.chunks(w).zip(mid.chunks_mut(w)) {
        let mut acc: f64 = row_in[..(r + 1).min(w)].iter().map(|&v| f64::from(v)).sum();
        for (x, o) in row_out.iter_mut().enumerate() {
            let count = (x + r).min(w - 1) - x.saturating_sub(r) + 1;
            *o = (acc / count as f64) as f32;
            if x + r + 1 < w {
                acc += f64::from(row_in[x + r + 1]);
            }
            if x >= r {
                acc -= f64::from(row_in[x - r]);
            }
        }
    }
    let mut out = vec![0.0_f32; w * h];
    let mut acc = vec![0.0_f64; w];
    for row in mid.chunks(w).take(r + 1) {
        for (a, &v) in acc.iter_mut().zip(row) {
            *a += f64::from(v);
        }
    }
    for (y, out_row) in out.chunks_mut(w).enumerate() {
        let count = (y + r).min(h - 1) - y.saturating_sub(r) + 1;
        for (o, a) in out_row.iter_mut().zip(&acc) {
            *o = (*a / count as f64) as f32;
        }
        if y + r + 1 < h {
            for (a, &v) in acc.iter_mut().zip(&mid[(y + r + 1) * w..(y + r + 2) * w]) {
                *a += f64::from(v);
            }
        }
        if y >= r {
            for (a, &v) in acc.iter_mut().zip(&mid[(y - r) * w..(y - r + 1) * w]) {
                *a -= f64::from(v);
            }
        }
    }
    out
}

/// Guided filter (He et al.): `p` filtered so that its edges follow those of `guide`.
fn guided_filter(guide: &[f32], p: &[f32], w: usize, h: usize, r: usize, eps: f32) -> Vec<f32> {
    // Buffers are reused (a and b overwrite corr_ip and mean_p) to keep the peak at a few planes.
    let mean_i = box_mean(guide, w, h, r);
    let mut mean_p = box_mean(p, w, h, r);
    let ip: Vec<f32> = guide.iter().zip(p).map(|(i, p)| i * p).collect();
    let mut a = box_mean(&ip, w, h, r);
    drop(ip);
    let ii: Vec<f32> = guide.iter().map(|i| i * i).collect();
    let corr_ii = box_mean(&ii, w, h, r);
    drop(ii);
    for (k, (ak, bk)) in a.iter_mut().zip(mean_p.iter_mut()).enumerate() {
        let var = corr_ii[k] - mean_i[k] * mean_i[k];
        let cov = *ak - mean_i[k] * *bk;
        let slope = cov / (var.max(0.0) + eps);
        *bk -= slope * mean_i[k];
        *ak = slope;
    }
    drop(corr_ii);
    let mean_a = box_mean(&a, w, h, r);
    let mean_b = box_mean(&mean_p, w, h, r);
    guide.iter().zip(mean_a.iter().zip(&mean_b)).map(|(i, (a, b))| (a * i + b).clamp(0.0, 1.0)).collect()
}

/// Sharpens the edges of `mask` onto those of the image: guided filter of radius `radius` px
/// against `guide` (display-referred luma, 0..1, one value per pixel).
pub(crate) fn refine(mask: &MaskBuf, guide: &[f32], radius: usize) -> MaskBuf {
    let (w, h) = (mask.width as usize, mask.height as usize);
    if radius == 0 || guide.len() != mask.data.len() || mask.data.len() != w * h {
        return mask.clone();
    }
    MaskBuf { width: mask.width, height: mask.height, data: guided_filter(guide, &mask.data, w, h, radius, 2e-3) }
}

/// Sliding-window maximum (or minimum) of `line` over `[i - r, i + r]`.
fn slide_extreme(line: &[f32], r: usize, max: bool, out: &mut [f32]) {
    let n = line.len();
    let mut dq: VecDeque<usize> = VecDeque::new();
    let mut j = 0;
    while j < n + r {
        if j < n {
            while dq.back().is_some_and(|&b| if max { line[b] <= line[j] } else { line[b] >= line[j] }) {
                dq.pop_back();
            }
            dq.push_back(j);
        }
        if j >= r {
            let i = j - r;
            while dq.front().is_some_and(|&f| f + r < i) {
                dq.pop_front();
            }
            if let Some(&f) = dq.front() {
                out[i] = line[f];
            }
        }
        j += 1;
    }
}

/// Expands (`grow`) or contracts the selected area by `radius` px (square structuring element:
/// separable maximum / minimum filter). Feather rounds the corners.
pub(crate) fn expand(mask: &MaskBuf, grow: bool, radius: usize) -> MaskBuf {
    let (w, h) = (mask.width as usize, mask.height as usize);
    if radius == 0 || w == 0 || h == 0 || mask.data.len() != w * h {
        return mask.clone();
    }
    let mut mid = vec![0.0_f32; w * h];
    for (row_in, row_out) in mask.data.chunks(w).zip(mid.chunks_mut(w)) {
        slide_extreme(row_in, radius, grow, row_out);
    }
    let mut out = vec![0.0_f32; w * h];
    let (mut col, mut res) = (vec![0.0_f32; h], vec![0.0_f32; h]);
    for x in 0..w {
        for (y, c) in col.iter_mut().enumerate() {
            *c = mid[y * w + x];
        }
        slide_extreme(&col, radius, grow, &mut res);
        for (y, v) in res.iter().enumerate() {
            out[y * w + x] = *v;
        }
    }
    MaskBuf { width: mask.width, height: mask.height, data: out }
}

/// Softens the edges: three box passes of `radius` px (close to a Gaussian with sigma = radius).
pub(crate) fn feather(mask: &MaskBuf, radius: usize) -> MaskBuf {
    let (w, h) = (mask.width as usize, mask.height as usize);
    if radius == 0 {
        return mask.clone();
    }
    let mut data = mask.data.clone();
    for _ in 0..3 {
        data = box_mean(&data, w, h, radius);
    }
    MaskBuf { width: mask.width, height: mask.height, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    /// `w` x `h` plane, white where `x < edge`.
    fn left_white(w: u32, h: u32, edge: u32) -> MaskBuf {
        let mut m = MaskBuf::new(w, h, 0.0);
        for y in 0..h {
            for x in 0..edge {
                m.data[(y * w + x) as usize] = 1.0;
            }
        }
        m
    }

    #[test]
    fn scaled_px_follows_the_image_size() {
        assert_eq!(scaled_px(10.0, 2048, 1000), 10);
        assert_eq!(scaled_px(10.0, 1024, 600), 5);
        assert_eq!(scaled_px(10.0, 4096, 100), 20);
        assert_eq!(scaled_px(0.0, 2048, 10), 0);
        assert_eq!(scaled_px(-3.0, 2048, 10), 0);
        assert_eq!(scaled_px(f32::NAN, 2048, 10), 0);
    }

    #[test]
    fn box_mean_keeps_constants_and_averages_a_window() {
        let flat = vec![0.25_f32; 7 * 5];
        assert!(box_mean(&flat, 7, 5, 2).iter().all(|&v| close(v, 0.25)));
        let mut spike = vec![0.0_f32; 9];
        spike[4] = 3.0;
        let out = box_mean(&spike, 9, 1, 1);
        assert!(close(out[3], 1.0) && close(out[4], 1.0) && close(out[5], 1.0) && close(out[2], 0.0));
        // Radius larger than the plane averages everything that exists.
        assert!(box_mean(&spike, 9, 1, 50).iter().all(|&v| close(v, 3.0 / 9.0)));
    }

    #[test]
    fn expand_and_contract_move_the_edge_by_the_radius() {
        let m = left_white(20, 6, 8);
        let grown = expand(&m, true, 3);
        assert!(close(grown.data[10], 1.0) && close(grown.data[11], 0.0));
        let shrunk = expand(&m, false, 3);
        // The window at the border sees only the plane (edge-clamped), so the left side stays white.
        assert!(close(shrunk.data[0], 1.0) && close(shrunk.data[4], 1.0) && close(shrunk.data[5], 0.0));
        assert_eq!(expand(&m, true, 0), m);
        // Grow then contract by the same amount keeps a convex shape.
        let back = expand(&grown, false, 3);
        assert!(back.data.iter().zip(&m.data).all(|(a, b)| close(*a, *b)));
    }

    #[test]
    fn expand_works_in_both_directions_for_a_blob() {
        let mut m = MaskBuf::new(11, 11, 0.0);
        m.data[5 * 11 + 5] = 1.0;
        let grown = expand(&m, true, 2);
        assert_eq!(grown.data.iter().filter(|&&v| v > 0.5).count(), 25);
        assert!(expand(&m, false, 1).data.iter().all(|&v| close(v, 0.0)));
    }

    #[test]
    fn feather_softens_the_edge_and_keeps_the_mean_of_a_flat_area() {
        let m = left_white(40, 4, 20);
        let f = feather(&m, 3);
        assert!(f.data[0] > 0.99 && f.data[39] < 0.01);
        assert!(f.data[19] > 0.5 && f.data[20] < 0.5);
        assert!(f.data[17] < 1.0 && f.data[22] > 0.0);
        assert!(f.data.iter().all(|v| (0.0..=1.0).contains(v)));
        assert_eq!(feather(&m, 0), m);
        assert!(feather(&MaskBuf::new(8, 8, 0.5), 2).data.iter().all(|&v| close(v, 0.5)));
    }

    #[test]
    fn guided_refine_snaps_a_blurry_edge_to_the_image_edge() {
        // Image edge between x = 19 and 20; the model's mask edge is a soft ramp around it.
        let (w, h) = (40_u32, 8_u32);
        let guide: Vec<f32> = (0..w * h).map(|i| if i % w < 20 { 0.9 } else { 0.1 }).collect();
        let soft = MaskBuf { width: w, height: h, data: (0..w * h).map(|i| ((19.5 - (i % w) as f32) / 6.0 + 0.5).clamp(0.0, 1.0)).collect() };
        let fixed = refine(&soft, &guide, 4);
        let row = &fixed.data[3 * w as usize..4 * w as usize];
        let before = &soft.data[3 * w as usize..4 * w as usize];
        assert!(row[18] > before[18] && row[19] > before[19], "inside the edge gets whiter: {} {}", row[18], row[19]);
        assert!(row[21] < before[21] && row[20] < before[20], "outside gets darker: {} {}", row[20], row[21]);
        assert!(row[2] > 0.99 && row[37] < 0.01);
        assert!(row.iter().all(|v| (0.0..=1.0).contains(v)));
        // Radius 0 and a guide of the wrong size leave the mask alone.
        assert_eq!(refine(&soft, &guide, 0), soft);
        assert_eq!(refine(&soft, &guide[..10], 4), soft);
    }
}
