//! Pure mapping functions behind the hover readouts, vectorscope margin and tick density.

use crate::geometry::{
    level_to_y, scope_uv_to_pos, vectorscope_target_pos, waveform_ticks, Tick, CODE_MAX,
};
use crate::style::ScaleKind;
use egui::{Pos2, Rect};
pub use rawgraph_scope_prep::readout::{
    clip_spans, format_clip_share, gamut_radius, hue_saturation, mean_saturation, saturation_spans,
    spans_text, ReadoutSpan, SpanTone,
};

/// Waveform ticks thinned for the available plot height: the full set from 110 pt
/// up, every second one from 60 pt, otherwise every fourth. The top tick is always kept.
pub fn waveform_ticks_for_height(scale: ScaleKind, height: f32) -> Vec<Tick> {
    let all = waveform_ticks(scale);
    let stride = if height >= 110.0 {
        1
    } else if height >= 60.0 {
        2
    } else {
        4
    };
    let last = all.len() - 1;
    all.into_iter()
        .enumerate()
        .filter(|(i, _)| i % stride == 0 || *i == last)
        .map(|(_, t)| t)
        .collect()
}

/// Fraction of the vectorscope square kept free around the Cb/Cr area so that dots
/// and 100 % targets on the +-0.5 border stay fully visible.
pub const VS_MARGIN: f32 = 0.05;

/// The rectangle that the Cb/Cr range (-0.5..=0.5) maps onto inside the scope square.
pub fn vectorscope_inner(square: Rect) -> Rect {
    square.shrink(square.width() * VS_MARGIN)
}

/// Inverse of `level_to_y`, clamped to 0..=1.
pub fn level_at_y(rect: Rect, y: f32) -> f32 {
    if rect.height() <= 0.0 {
        return 0.0;
    }
    ((rect.bottom() - y) / rect.height()).clamp(0.0, 1.0)
}

/// Readout text of a level: 10-bit code value (0..=1023) or percent with one decimal.
pub fn format_level(level: f32, scale: ScaleKind) -> String {
    match scale {
        ScaleKind::TenBit => format!("{}", (level.clamp(0.0, 1.0) * CODE_MAX).round() as u32),
        ScaleKind::Percent => format!("{:.1}", level.clamp(0.0, 1.0) * 100.0),
    }
}

/// Inverse of `scope_uv_to_pos`.
pub fn scope_pos_to_uv(rect: Rect, pos: Pos2, zoom: bool) -> (f32, f32) {
    let u = (pos.x - rect.left()) / rect.width().max(1e-6);
    let v = (pos.y - rect.top()) / rect.height().max(1e-6);
    if zoom {
        ((u - 0.5) / 2.0 + 0.5, (v - 0.5) / 2.0 + 0.5)
    } else {
        (u, v)
    }
}

/// Readout for a pointer over the vectorscope: `(hue degrees, saturation percent)`;
/// `None` when the pointer is outside the Cb/Cr area `inner`.
pub fn vectorscope_readout(inner: Rect, pos: Pos2, zoom: bool) -> Option<(f32, f32)> {
    if !inner.contains(pos) {
        return None;
    }
    let (u, v) = scope_pos_to_uv(inner, pos, zoom);
    Some(hue_saturation(u - 0.5, 0.5 - v))
}

/// Histogram bin under screen x `x` (nearest, clamped).
pub fn histogram_bin_at(rect: Rect, x: f32, bins: usize) -> usize {
    if bins <= 1 || rect.width() <= 0.0 {
        return 0;
    }
    let t = ((x - rect.left()) / rect.width()).clamp(0.0, 1.0);
    ((t * (bins - 1) as f32).round() as usize).min(bins - 1)
}

/// Level (0..=1) of a histogram bin.
pub fn histogram_bin_level(bin: usize, bins: usize) -> f32 {
    if bins <= 1 {
        0.0
    } else {
        bin as f32 / (bins - 1) as f32
    }
}

/// Screen y of a level (re-export for symmetry with [`level_at_y`]).
pub fn y_of_level(rect: Rect, level: f32) -> f32 {
    level_to_y(rect, level)
}

/// Screen position of a Cb/Cr pair inside `inner` for the given zoom (bin-exact).
pub fn chroma_pos(inner: Rect, cb: f32, cr: f32, size: usize, zoom: bool) -> Pos2 {
    vectorscope_target_pos(inner, cb, cr, size, zoom)
}

/// Screen position of normalised scope coordinates (thin wrapper kept next to the inverse).
pub fn uv_pos(inner: Rect, u: f32, v: f32, zoom: bool) -> Pos2 {
    scope_uv_to_pos(inner, u, v, zoom)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};
    use rawgraph_scopes::vectorscope_targets;

    fn rect() -> Rect {
        Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 100.0))
    }

    #[test]
    fn readout_waveform_levels() {
        let r = rect();
        assert_eq!(format_level(level_at_y(r, r.top()), ScaleKind::TenBit), "1023");
        assert_eq!(format_level(level_at_y(r, r.top()), ScaleKind::Percent), "100.0");
        assert_eq!(format_level(level_at_y(r, r.bottom()), ScaleKind::TenBit), "0");
        assert_eq!(format_level(level_at_y(r, r.top() - 50.0), ScaleKind::TenBit), "1023");
        assert_eq!(format_level(level_at_y(r, r.center().y), ScaleKind::Percent), "50.0");
    }

    #[test]
    fn readout_vectorscope_centre_and_red_target() {
        let sq = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        let inner = vectorscope_inner(sq);
        let (_, sat) = vectorscope_readout(inner, inner.center(), false).unwrap();
        assert!(sat < 1.0, "centre saturation {sat}");
        let (_, cb, cr) = vectorscope_targets()[0];
        let (red_hue, _) = hue_saturation(cb, cr);
        for amp in [0.75f32, 1.0] {
            let pos = chroma_pos(inner, cb * amp, cr * amp, 256, false);
            let (hue, sat) = vectorscope_readout(inner, pos, false).unwrap();
            assert!((sat - amp * 100.0).abs() < 2.0, "sat {sat} for {amp}");
            assert!((hue - red_hue).abs() < 2.0, "hue {hue} vs {red_hue}");
        }
        assert!(vectorscope_readout(inner, pos2(1.0, 1.0), false).is_none());
        let p = inner.center() + vec2(100.0, 0.0);
        let a = vectorscope_readout(inner, p, false).unwrap().1;
        let b = vectorscope_readout(inner, p, true).unwrap().1;
        assert!((a / b - 2.0).abs() < 0.05);
    }

    #[test]
    fn vectorscope_margin_keeps_border_bins_inside() {
        let sq = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 300.0));
        let inner = vectorscope_inner(sq);
        assert!(sq.contains_rect(inner) && inner.left() >= 14.9);
        let p = chroma_pos(inner, 0.0, 0.5, 256, false);
        assert!(p.y - sq.top() > 10.0);
        let _ = (uv_pos(inner, 0.5, 0.5, false), y_of_level(rect(), 1.0));
    }

    #[test]
    fn readout_histogram_bin() {
        let r = rect();
        assert_eq!(histogram_bin_at(r, r.left(), 256), 0);
        assert_eq!(histogram_bin_at(r, r.right(), 256), 255);
        assert_eq!(histogram_bin_at(r, r.center().x, 256), 128);
        assert_eq!(histogram_bin_at(r, 1e6, 256), 255);
        assert_eq!(histogram_bin_at(r, 5.0, 0), 0);
        assert!((histogram_bin_level(255, 256) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn tick_density_follows_height() {
        assert_eq!(waveform_ticks_for_height(ScaleKind::TenBit, 300.0).len(), 9);
        let mid = waveform_ticks_for_height(ScaleKind::TenBit, 80.0);
        let labels: Vec<&str> = mid.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["0", "256", "512", "768", "1023"]);
        let small = waveform_ticks_for_height(ScaleKind::Percent, 40.0);
        assert_eq!(small.first().unwrap().label, "0");
        assert_eq!(small.last().unwrap().label, "100");
        assert!(small.len() <= 4);
    }
}
