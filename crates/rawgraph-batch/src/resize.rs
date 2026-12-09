//! Exact-size area-average (box) resampling in linear light.

use std::borrow::Cow;

use rawgraph_core::{ExportSize, ImageBuf, EXPORT_MAX_PIXELS};
use rayon::prelude::*;

/// Output size of an export of a `width` x `height` picture: aspect ratio kept, the variant of
/// `size` decides the scale (`Fit` = largest size inside the box, `Megapixels` = `w * h` close to
/// `MP * 1e6`, `Percent` scales both edges). Without `enlarge` the result is never larger than the
/// input; no edge is below 1 px; the result never exceeds [`EXPORT_MAX_PIXELS`].
pub fn target_dims(width: u32, height: u32, size: ExportSize, enlarge: bool) -> (u32, u32) {
    target_dims_capped(width, height, size, enlarge).0
}

/// [`target_dims`] plus whether the [`EXPORT_MAX_PIXELS`] cap reduced the size.
pub fn target_dims_capped(width: u32, height: u32, size: ExportSize, enlarge: bool) -> ((u32, u32), bool) {
    if width == 0 || height == 0 {
        return ((width, height), false);
    }
    let (w, h) = (width as f64, height as f64);
    // The scale and, for the edge variants, which edge is exactly the requested size.
    let (mut scale, exact): (f64, Option<(bool, u32)>) = match size {
        ExportSize::Original => (1.0, None),
        ExportSize::LongEdge(n) => (n as f64 / w.max(h), Some((width >= height, n))),
        ExportSize::ShortEdge(n) => (n as f64 / w.min(h), Some((width < height, n))),
        ExportSize::Width(n) => (n as f64 / w, Some((true, n))),
        ExportSize::Height(n) => (n as f64 / h, Some((false, n))),
        ExportSize::Fit { width: fw, height: fh } => {
            let (sx, sy) = (fw as f64 / w, fh as f64 / h);
            (sx.min(sy), None)
        }
        ExportSize::Percent(p) => (if p.is_finite() { p as f64 / 100.0 } else { 1.0 }, None),
        ExportSize::Megapixels(mp) => (if mp.is_finite() { (mp as f64 * 1e6 / (w * h)).sqrt() } else { 1.0 }, None),
    };
    if !scale.is_finite() || scale <= 0.0 {
        scale = 1.0;
    }
    let (mut nw, mut nh) = if !enlarge && scale >= 1.0 {
        (width, height)
    } else {
        let round = |v: f64| ((v * scale).round() as u64).clamp(1, u32::MAX as u64) as u32;
        let (mut nw, mut nh) = (round(w), round(h));
        match exact {
            Some((true, n)) => nw = n.max(1),
            Some((false, n)) => nh = n.max(1),
            None => {}
        }
        if let ExportSize::Fit { width: fw, height: fh } = size {
            nw = nw.min(fw.max(1));
            nh = nh.min(fh.max(1));
        }
        (nw, nh)
    };
    let mut capped = false;
    if nw as u64 * nh as u64 > EXPORT_MAX_PIXELS {
        let f = (EXPORT_MAX_PIXELS as f64 / (nw as f64 * nh as f64)).sqrt();
        nw = ((nw as f64 * f).floor() as u32).max(1);
        nh = ((nh as f64 * f).floor() as u32).max(1);
        while nw as u64 * nh as u64 > EXPORT_MAX_PIXELS {
            if nw >= nh { nw -= 1 } else { nh -= 1 }
        }
        capped = true;
    }
    ((nw, nh), capped)
}

/// Output size for a target long edge: aspect ratio preserved, long edge exactly
/// `long_edge`, never larger than the source. Returns the source size when no
/// shrinking is needed.
pub fn target_size(width: u32, height: u32, long_edge: u32) -> (u32, u32) {
    if long_edge == 0 {
        return (width, height);
    }
    target_dims(width, height, ExportSize::LongEdge(long_edge), false)
}

/// Resizes `img` to exactly `w` x `h` (area average down, bilinear up); borrows the input when it
/// already has that size.
pub fn resize_to(img: &ImageBuf, w: u32, h: u32) -> Cow<'_, ImageBuf> {
    if (w, h) == (img.width(), img.height()) {
        Cow::Borrowed(img)
    } else {
        Cow::Owned(resize_area(img, w, h))
    }
}

/// Shrinks `img` so its long edge is exactly `long_edge`; borrows the input when it is already
/// that small (never upscales).
pub fn resize_to_long_edge(img: &ImageBuf, long_edge: u32) -> Cow<'_, ImageBuf> {
    let (w, h) = target_size(img.width(), img.height(), long_edge);
    resize_to(img, w, h)
}

struct Span {
    start: usize,
    weights: Vec<f32>,
}

/// For each destination index the covered source range with fractional edge weights (sum = 1).
fn spans(src: usize, dst: usize) -> Vec<Span> {
    let ratio = src as f64 / dst as f64;
    if dst > src {
        // Enlarging: bilinear between the two nearest source samples (pixel centres).
        return (0..dst)
            .map(|d| {
                let c = (d as f64 + 0.5) * ratio - 0.5;
                if c <= 0.0 {
                    return Span { start: 0, weights: vec![1.0] };
                }
                let i0 = c.floor() as usize;
                if i0 + 1 >= src {
                    return Span { start: src - 1, weights: vec![1.0] };
                }
                let t = (c - i0 as f64) as f32;
                Span { start: i0, weights: vec![1.0 - t, t] }
            })
            .collect();
    }
    (0..dst)
        .map(|d| {
            let a = d as f64 * ratio;
            let b = ((d + 1) as f64 * ratio).min(src as f64);
            let first = (a.floor() as usize).min(src - 1);
            let last = (b.ceil() as usize).clamp(first + 1, src);
            let mut w: Vec<f64> = (first..last)
                .map(|i| (b.min((i + 1) as f64) - a.max(i as f64)).max(0.0))
                .collect();
            let sum: f64 = w.iter().sum();
            if sum > 0.0 {
                w.iter_mut().for_each(|v| *v /= sum);
            } else {
                w = vec![1.0];
            }
            Span { start: first, weights: w.into_iter().map(|v| v as f32).collect() }
        })
        .collect()
}

/// Area-average resampling to exactly `dw` x `dh`: every destination pixel is the mean of the
/// source area it covers, with fractional weights at the edges. Works on linear float data, so
/// highlights above 1.0 are averaged correctly. Zero target sizes yield an empty-size buffer.
pub fn resize_area(src: &ImageBuf, dw: u32, dh: u32) -> ImageBuf {
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
        return ImageBuf::new(dw, dh);
    }
    if (dw, dh) == (src.width(), src.height()) {
        return src.clone();
    }
    let (dwu, dhu) = (dw as usize, dh as usize);
    let xs = spans(sw, dwu);
    let ys = spans(sh, dhu);
    let data = src.data();
    let mut out = ImageBuf::new(dw, dh);
    out.data_mut().par_chunks_mut(dwu * 4).enumerate().for_each(|(y, dst)| {
        dst.fill(0.0);
        let yspan = &ys[y];
        for (k, &wy) in yspan.weights.iter().enumerate() {
            let sy = yspan.start + k;
            let row = &data[sy * sw * 4..(sy + 1) * sw * 4];
            for (x, xspan) in xs.iter().enumerate() {
                let mut acc = [0.0f32; 4];
                for (j, &wx) in xspan.weights.iter().enumerate() {
                    let i = (xspan.start + j) * 4;
                    for c in 0..4 {
                        acc[c] += row[i + c] * wx;
                    }
                }
                for c in 0..4 {
                    dst[x * 4 + c] += acc[c] * wy;
                }
            }
        }
    });
    out
}
