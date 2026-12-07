//! Pixel helpers of the scopes panel: premultiplied RGBA pictures, the parade concatenation
//! and the histogram rasters (overlay / stacked, linear / log, scaled to the tallest inner bin).

use rawgraph_scope_prep::render::histogram_to_rgba;
use rawgraph_scope_prep::{HistogramMode, PreparedHistogram, PreparedTrace};
use slint::{Rgba8Pixel, SharedPixelBuffer};

/// Raster size of the histogram picture (stacked: four rows of a quarter of the height).
pub const HISTOGRAM_SIZE: (usize, usize) = (256, 128);

/// Premultiplied RGBA8 picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Raw {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl Raw {
    pub fn from_trace(t: &PreparedTrace) -> Option<Raw> {
        (t.width > 0 && t.height > 0 && t.rgba.len() == t.width * t.height * 4)
            .then(|| Raw { width: t.width, height: t.height, rgba: t.rgba.clone() })
    }

    /// Add the same glow kernel as the scope renderer to a prepared trace, preserving hue.
    pub fn glow(&mut self) {
        let brightness: Vec<f32> = self.rgba.as_chunks::<4>().0.iter().map(|p| f32::from(p[3]) / 255.0).collect();
        let (filtered, sources) = rawgraph_scope_prep::render::glow_filter_src(&brightness, self.width, self.height);
        let original = self.rgba.clone();
        for (i, (&value, &source)) in filtered.iter().zip(&sources).enumerate() {
            if brightness[i] > 0.0 || value <= 0.0 { continue; }
            let source = source as usize;
            let scale = value / brightness[source];
            for channel in 0..4 {
                self.rgba[i * 4 + channel] = (f32::from(original[source * 4 + channel]) * scale + 0.5) as u8;
            }
        }
    }

    /// Make the trace neutral white/grey: the shared mono tint `LUMA_TINT` (0.72, 1.0, 0.78) has a green
    /// cast, so red and blue are set to the alpha (= the brightest channel = green) of every pixel.
    pub fn neutralise(&mut self) {
        for p in self.rgba.as_chunks_mut::<4>().0.iter_mut() {
            let v = p[3];
            p[0] = v;
            p[1] = v;
            p[2] = v;
        }
    }

    /// Premultiplied buffer for `Image::from_rgba8_premultiplied`.
    pub fn to_buffer(&self) -> SharedPixelBuffer<Rgba8Pixel> {
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&self.rgba, self.width as u32, self.height as u32)
    }
}

/// Planes side by side (the parade). `None` when empty or when sizes disagree.
pub fn hconcat(traces: &[PreparedTrace]) -> Option<Raw> {
    let height = traces.first()?.height;
    if height == 0 || traces.iter().any(|t| t.height != height || t.width == 0 || t.rgba.len() != t.width * height * 4) {
        return None;
    }
    let width: usize = traces.iter().map(|t| t.width).sum();
    let mut out = vec![0u8; width * height * 4];
    let mut x0 = 0;
    for t in traces {
        let row = t.width * 4;
        for y in 0..height {
            let dst = (y * width + x0) * 4;
            out[dst..dst + row].copy_from_slice(&t.rgba[y * row..(y + 1) * row]);
        }
        x0 += t.width;
    }
    Some(Raw { width, height, rgba: out })
}

/// The count drawn at full height: the tallest bin without the two end bins (pure black and
/// white collect every clipped pixel and would flatten the rest); only when nothing else has
/// a count do the end bins set it. Same rule as egui's `histogram_scale`.
pub fn inner_scale(channels: &[&[u32]]) -> u32 {
    let peak = |inner: bool| {
        channels
            .iter()
            .flat_map(|c| if inner { c.get(1..c.len().saturating_sub(1)).unwrap_or(&[]) } else { c })
            .copied()
            .max()
            .unwrap_or(0)
    };
    match peak(true) {
        0 => peak(false),
        m => m,
    }
}

/// Clipped end bins of the histogram: (low end, high end) is true when the end bin of any
/// channel is taller than the scale the picture is drawn with (so it runs off the top).
pub fn clipped_ends(channels: &[&[u32]]) -> (bool, bool) {
    let scale = inner_scale(channels);
    let over = |first: bool| {
        channels.iter().any(|c| {
            let v = if first { c.first() } else { c.last() };
            c.len() >= 2 && v.is_some_and(|&v| v > scale)
        })
    };
    (over(true), over(false))
}

fn clamped(v: &[u32], max: u32) -> Vec<u32> {
    v.iter().map(|&c| c.min(max)).collect()
}

/// Overlay (R, G, B areas + luma outline) or stacked (R, G, B, luma rows, each scaled to its own
/// channel) histogram. End bins above the scale reach the top.
pub fn histogram_raw(h: &PreparedHistogram, log: bool, mode: HistogramMode, colourise: bool, gain: f32) -> Raw {
    let (width, height) = HISTOGRAM_SIZE;
    if mode == HistogramMode::Luma {
        let max = inner_scale(&[&h.luma]);
        let l = clamped(&h.luma, max);
        // Equal RGB areas produce a neutral fill; retain the shared luma outline.
        return Raw { width, height, rgba: histogram_to_rgba(&l, &l, &l, &l, width, height, true, log, gain) };
    }
    if mode == HistogramMode::Overlay {
        let max = inner_scale(&[&h.r, &h.g, &h.b, &h.luma]);
        let (r, g, b, l) = (clamped(&h.r, max), clamped(&h.g, max), clamped(&h.b, max), clamped(&h.luma, max));
        return Raw { width, height, rgba: histogram_to_rgba(&r, &g, &b, &l, width, height, colourise, log, gain) };
    }
    let row_h = height / 4;
    let mut rgba = Vec::with_capacity(width * row_h * 4 * 4);
    for i in 0..4 {
        let src = [&h.r, &h.g, &h.b, &h.luma][i];
        let c = clamped(src, inner_scale(&[src]));
        let zero = vec![0u32; c.len()];
        let (r, g, b, l) = match i {
            // The luma argument draws the outline on top of each row's own area.
            0 => (&c, &zero, &zero, &c),
            1 => (&zero, &c, &zero, &c),
            2 => (&zero, &zero, &c, &c),
            _ => (&c, &c, &c, &c),
        };
        rgba.extend(histogram_to_rgba(r, g, b, l, width, row_h, colourise, log, gain));
    }
    Raw { width, height: row_h * 4, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace(w: usize, h: usize, fill: u8) -> PreparedTrace {
        PreparedTrace { width: w, height: h, rgba: vec![fill; w * h * 4], edges: Vec::new() }
    }

    #[test]
    fn glow_spreads_premultiplied_colour_without_changing_trace() {
        let mut raw = Raw { width: 5, height: 5, rgba: vec![0; 5 * 5 * 4] };
        let center = (2 * 5 + 2) * 4;
        raw.rgba[center..center + 4].copy_from_slice(&[200, 100, 50, 200]);
        raw.glow();
        assert_eq!(&raw.rgba[center..center + 4], &[200, 100, 50, 200]);
        let above = (5 + 2) * 4;
        assert_eq!(&raw.rgba[above..above + 2], &[70, 35]);
        assert_eq!(raw.rgba[above + 3], 70);
    }

    #[test]
    fn mono_trace_pixels_are_neutral_after_neutralise() {
        use rawgraph_scope_prep::render::{layers_to_rgba_glow, Layer};
        let counts: Vec<u32> = (0..16).map(|i| i * 7).collect();
        let layers = [Layer { counts: &counts, tint: rawgraph_scope_prep::LUMA_TINT }];
        let rgba = layers_to_rgba_glow(&layers, 4, 4, 1.0, 105, true);
        let raw = Raw { width: 4, height: 4, rgba };
        assert!(raw.rgba.as_chunks::<4>().0.iter().any(|p| p[1].abs_diff(p[0]) > 2), "the shared tint is green");
        let mut raw = raw;
        raw.glow();
        raw.neutralise();
        assert!(raw.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        for p in raw.rgba.as_chunks::<4>().0 {
            assert!(p[0].abs_diff(p[1]) <= 2 && p[1].abs_diff(p[2]) <= 2, "{p:?}");
        }
    }

    #[test]
    fn hconcat_places_planes_left_to_right() {
        let r = hconcat(&[trace(2, 2, 1), trace(3, 2, 2), trace(1, 2, 3)]).unwrap();
        assert_eq!((r.width, r.height, r.rgba.len()), (6, 2, 6 * 2 * 4));
        for y in 0..2 {
            let row: Vec<u8> = (0..6).map(|x| r.rgba[(y * 6 + x) * 4]).collect();
            assert_eq!(row, [1, 1, 2, 2, 2, 3]);
        }
    }

    #[test]
    fn hconcat_rejects_mismatches() {
        assert!(hconcat(&[]).is_none());
        assert!(hconcat(&[trace(2, 2, 0), trace(2, 3, 0)]).is_none());
        let mut bad = trace(2, 2, 0);
        bad.rgba.pop();
        assert!(hconcat(&[bad]).is_none());
        assert!(Raw::from_trace(&trace(0, 4, 0)).is_none());
    }

    #[test]
    fn buffer_keeps_size_and_bytes() {
        let raw = Raw { width: 3, height: 2, rgba: (0..24).collect() };
        let b = raw.to_buffer();
        assert_eq!((b.width(), b.height()), (3, 2));
        assert_eq!(b.as_bytes(), &raw.rgba[..]);
    }

    #[test]
    fn scale_ignores_end_bins_unless_alone() {
        assert_eq!(inner_scale(&[&[100, 5, 10, 3, 100]]), 10);
        assert_eq!(inner_scale(&[&[100, 0, 0, 0, 40], &[0, 7, 0, 0, 0]]), 7);
        assert_eq!(inner_scale(&[&[100, 0, 0, 0, 40]]), 100);
        assert_eq!(inner_scale(&[&[9, 9]]), 9);
        assert_eq!(inner_scale(&[]), 0);
    }

    #[test]
    fn clipped_end_bins_are_reported() {
        assert_eq!(clipped_ends(&[&[100, 5, 10, 3, 4]]), (true, false));
        assert_eq!(clipped_ends(&[&[1, 5, 10, 3, 100]]), (false, true));
        assert_eq!(clipped_ends(&[&[1, 5, 0, 0, 0], &[0, 0, 0, 0, 50]]), (false, true));
        assert_eq!(clipped_ends(&[&[1, 5, 10, 3, 4]]), (false, false));
        // Only end bins have counts: they set the scale, nothing runs off.
        assert_eq!(clipped_ends(&[&[100, 0, 0, 0, 40]]), (false, false));
        assert_eq!(clipped_ends(&[]), (false, false));
    }

    #[test]
    fn luma_mode_ignores_rgb_channels() {
        let mut h = PreparedHistogram { r: vec![0, 100, 0, 0], g: vec![0; 4], b: vec![0; 4], luma: vec![0, 0, 10, 0] };
        let luma = histogram_raw(&h, false, HistogramMode::Luma, true, 1.0);
        assert_ne!(luma, histogram_raw(&h, false, HistogramMode::Overlay, true, 1.0));
        h.r = vec![900; 4];
        h.g = vec![400; 4];
        assert_eq!(luma, histogram_raw(&h, false, HistogramMode::Luma, true, 1.0));
        let pixel = &luma.rgba[(100 * luma.width + 140) * 4..][..4];
        assert!(pixel[0] > 0 && pixel[0] == pixel[1] && pixel[1] == pixel[2]);
    }

    #[test]
    fn histogram_is_scaled_to_the_inner_peak() {
        let bins = vec![100u32, 5, 10, 3, 100];
        let z = vec![0u32; 5];
        let h = PreparedHistogram { r: bins.clone(), g: z.clone(), b: z.clone(), luma: z };
        let r = histogram_raw(&h, false, HistogramMode::Overlay, true, 1.0);
        assert_eq!((r.width, r.height, r.rgba.len()), (256, 128, 256 * 128 * 4));
        let alpha = |x: usize, y: usize| r.rgba[(y * r.width + x) * 4 + 3];
        assert!(alpha(0, 0) > 0, "clipped end bin reaches the top");
        assert!(alpha(128, 0) > 0, "inner peak (bin 2) reaches the top");
        assert_eq!(alpha(77, 0), 0, "bin 1 (5 of 10) stays below");
        let s = histogram_raw(&h, true, HistogramMode::Stacked, true, 1.0);
        assert_eq!((s.width, s.height, s.rgba.len()), (256, 128, 256 * 128 * 4));
        // Stacked: the R row (first quarter) has filled bins, the empty G row only a baseline.
        let row_sum = |row: usize| s.rgba[row * 32 * 256 * 4..(row + 1) * 32 * 256 * 4].iter().map(|&b| u32::from(b)).sum::<u32>();
        assert!(row_sum(0) > row_sum(1), "{} {}", row_sum(0), row_sum(1));
    }
}
