//! Pure readout helpers: the 100 % gamut hexagon, saturation and the clipping text.

use rawgraph_scopes::vectorscope_targets;

/// The six 100 % targets as `(angle, Cb, Cr)`, sorted by angle.
fn gamut_points() -> Vec<(f32, f32, f32)> {
    let mut pts: Vec<(f32, f32, f32)> = vectorscope_targets()
        .iter()
        .map(|&(_, cb, cr)| (cr.atan2(cb), cb, cr))
        .collect();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    pts
}

/// Distance from the centre to the 100 % colour gamut hexagon (through the six 100 %
/// targets) along the direction `angle` (radians, atan2(Cr, Cb)).
pub fn gamut_radius(angle: f32) -> f32 {
    gamut_radius_in(&gamut_points(), angle)
}

fn gamut_radius_in(pts: &[(f32, f32, f32)], angle: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    let a = angle.rem_euclid(TAU);
    let a = if a > PI { a - TAU } else { a };
    let n = pts.len();
    let (dx, dy) = (angle.cos(), angle.sin());
    for i in 0..n {
        let p1 = pts[i];
        let p2 = pts[(i + 1) % n];
        let (lo, mut hi) = (p1.0, p2.0);
        if hi < lo {
            hi += TAU;
        }
        let aa = if a < lo { a + TAU } else { a };
        if aa >= lo && aa <= hi {
            let (ex, ey) = (p2.1 - p1.1, p2.2 - p1.2);
            let den = dx * ey - dy * ex;
            if den.abs() > 1e-9 {
                return (p1.1 * ey - p1.2 * ex) / den;
            }
        }
    }
    0.5
}

/// Hue angle in degrees (0..360, counter-clockwise from +Cb, Cr up) and saturation in
/// percent (distance from the centre relative to the 100 % gamut edge at that hue).
pub fn hue_saturation(cb: f32, cr: f32) -> (f32, f32) {
    let ang = cr.atan2(cb);
    let r = gamut_radius(ang).max(1e-6);
    let sat = (cb * cb + cr * cr).sqrt() / r * 100.0;
    (ang.to_degrees().rem_euclid(360.0), sat)
}

/// Mean saturation of the image in percent of the 100 % gamut edge, from vectorscope
/// counts (`counts[y * size + x]`, bin centres as `vectorscope_bin` places them).
/// `None` for empty data.
pub fn mean_saturation(counts: &[u32], size: usize) -> Option<f32> {
    if size == 0 || counts.len() < size * size {
        return None;
    }
    let pts = gamut_points();
    let s = (size.max(2) - 1) as f32;
    let (mut sum, mut total) = (0.0f64, 0u64);
    for (i, &n) in counts[..size * size].iter().enumerate() {
        if n == 0 {
            continue;
        }
        let cb = (i % size) as f32 / s - 0.5;
        let cr = 0.5 - (i / size) as f32 / s;
        let r = gamut_radius_in(&pts, cr.atan2(cb)).max(1e-6);
        let sat = ((cb * cb + cr * cr).sqrt() / r * 100.0).min(150.0);
        sum += f64::from(sat) * f64::from(n);
        total += u64::from(n);
    }
    (total > 0).then(|| (sum / total as f64) as f32)
}

/// What a span of the clipping / saturation readout row stands for (the view maps it
/// to a colour).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanTone {
    /// Words and separators.
    Label,
    /// A value of exactly zero.
    Zero,
    /// The "hi" marker word (colour of the top edge markers).
    High,
    /// The "lo" marker word (colour of the bottom edge markers).
    Low,
    /// Non-zero values of R, G, B and luma.
    Red,
    Green,
    Blue,
    Luma,
    /// The saturation value.
    Saturation,
}

/// A piece of text of the readout row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadoutSpan {
    pub text: String,
    pub tone: SpanTone,
}

fn span(text: impl Into<String>, tone: SpanTone) -> ReadoutSpan {
    ReadoutSpan { text: text.into(), tone }
}

/// One share as text: `1.2 %`; exactly `0.0 %` only when there is no such pixel, and
/// `<0.1 %` for a non-zero share that would round to zero. `compact` drops the unit.
pub fn format_clip_share(count: u64, samples: u64, compact: bool) -> String {
    let unit = if compact { "" } else { " %" };
    if count == 0 || samples == 0 {
        return format!("0.0{unit}");
    }
    let pct = count as f64 / samples as f64 * 100.0;
    if pct < 0.05 {
        format!("<0.1{unit}")
    } else {
        format!("{pct:.1}{unit}")
    }
}

/// The clipping part of the readout row, coloured per channel; empty when no value is
/// clipped. `compact` shortens it for narrow panels.
///
/// Full: `clip hi: R 1.2 % G 0.4 % B 0.0 % Y 0.0 % · lo: R 0.0 % ...`
/// Compact: `hi R1.2 G0.4 B0.0 Y0.0 · lo R0.0 ...`
pub fn clip_spans(stats: &rawgraph_scopes::ClipStats, compact: bool) -> Vec<ReadoutSpan> {
    if !stats.any_clipped() {
        return Vec::new();
    }
    const NAMES: [&str; 4] = ["R", "G", "B", "Y"];
    const TONES: [SpanTone; 4] = [SpanTone::Red, SpanTone::Green, SpanTone::Blue, SpanTone::Luma];
    let mut out = Vec::new();
    for (i, (word, counts, tone)) in
        [("hi", &stats.high, SpanTone::High), ("lo", &stats.low, SpanTone::Low)].into_iter().enumerate()
    {
        if i == 0 {
            out.push(span(if compact { "" } else { "clip " }, SpanTone::Label));
        } else {
            out.push(span(" \u{b7} ", SpanTone::Label));
        }
        out.push(span(if compact { word.to_owned() } else { format!("{word}:") }, tone));
        for c in 0..4 {
            out.push(span(format!(" {}{}", NAMES[c], if compact { "" } else { " " }), SpanTone::Label));
            let t = if counts[c] == 0 { SpanTone::Zero } else { TONES[c] };
            out.push(span(format_clip_share(counts[c], stats.samples, compact), t));
        }
    }
    out
}

/// The mean-saturation part of the readout row, e.g. ` · sat 56 %`.
pub fn saturation_spans(sat: f32, leading_separator: bool) -> Vec<ReadoutSpan> {
    let mut out = Vec::new();
    if leading_separator {
        out.push(span(" \u{b7} ", SpanTone::Label));
    }
    out.push(span("sat ", SpanTone::Label));
    out.push(span(format!("{:.0} %", sat.clamp(0.0, 999.0)), SpanTone::Saturation));
    out
}

/// Plain text of spans (tests, accessibility).
pub fn spans_text(spans: &[ReadoutSpan]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(high: [u64; 4], low: [u64; 4], samples: u64) -> rawgraph_scopes::ClipStats {
        rawgraph_scopes::ClipStats { samples, high, low, ..Default::default() }
    }

    #[test]
    fn gamut_radius_hits_all_targets() {
        for (_, cb, cr) in vectorscope_targets() {
            let want = (cb * cb + cr * cr).sqrt();
            assert!((gamut_radius(cr.atan2(cb)) - want).abs() < 1e-3);
        }
    }

    #[test]
    fn clip_readout_text_formatting() {
        let s = stats([12, 4, 0, 0], [0, 0, 0, 0], 1000);
        assert_eq!(
            spans_text(&clip_spans(&s, false)),
            "clip hi: R 1.2 % G 0.4 % B 0.0 % Y 0.0 % \u{b7} lo: R 0.0 % G 0.0 % B 0.0 % Y 0.0 %"
        );
        assert_eq!(
            spans_text(&clip_spans(&s, true)),
            "hi R1.2 G0.4 B0.0 Y0.0 \u{b7} lo R0.0 G0.0 B0.0 Y0.0"
        );
        // Tiny non-zero shares are never shown as zero; full share is 100.0.
        assert_eq!(format_clip_share(1, 100_000, false), "<0.1 %");
        assert_eq!(format_clip_share(0, 100_000, false), "0.0 %");
        assert_eq!(format_clip_share(5, 1000, true), "0.5");
        assert_eq!(format_clip_share(1000, 1000, false), "100.0 %");
        assert_eq!(format_clip_share(3, 0, false), "0.0 %");
    }

    #[test]
    fn clip_readout_is_hidden_when_nothing_is_clipped_and_colours_values() {
        assert!(clip_spans(&stats([0; 4], [0; 4], 1000), false).is_empty());
        assert!(clip_spans(&rawgraph_scopes::ClipStats::default(), true).is_empty());
        let s = stats([12, 0, 0, 7], [0, 0, 3, 0], 1000);
        let spans = clip_spans(&s, false);
        let tone_of = |text: &str| spans.iter().find(|x| x.text == text).map(|x| x.tone);
        assert_eq!(tone_of("1.2 %"), Some(SpanTone::Red));
        assert_eq!(tone_of("0.7 %"), Some(SpanTone::Luma));
        assert_eq!(tone_of("0.3 %"), Some(SpanTone::Blue));
        // Zero values are dimmed, the hi / lo words carry the marker colours.
        assert!(spans.iter().any(|x| x.text == "0.0 %" && x.tone == SpanTone::Zero));
        assert_eq!(tone_of("hi:"), Some(SpanTone::High));
        assert_eq!(tone_of("lo:"), Some(SpanTone::Low));
        // A lone low-side clip still shows the row.
        assert!(!clip_spans(&stats([0; 4], [0, 0, 0, 1], 10), false).is_empty());
    }

    #[test]
    fn saturation_text_and_mean() {
        assert_eq!(spans_text(&saturation_spans(56.25, false)), "sat 56 %");
        assert_eq!(spans_text(&saturation_spans(3.4, true)), " \u{b7} sat 3 %");
        // One bin at the 75 % red target: 75 %. Centre bin: 0 %.
        let size = 256;
        let (_, cb, cr) = vectorscope_targets()[0];
        let (x, y) = rawgraph_scopes::vectorscope_bin(cb * 0.75, cr * 0.75, size);
        let mut c = vec![0u32; size * size];
        c[y * size + x] = 10;
        let sat = mean_saturation(&c, size).unwrap();
        assert!((sat - 75.0).abs() < 1.5, "{sat}");
        let mut c2 = vec![0u32; size * size];
        c2[(size / 2) * size + size / 2] = 3;
        c2[y * size + x] = 3;
        let both = mean_saturation(&c2, size).unwrap();
        assert!((both - 37.5).abs() < 2.0, "{both}");
        assert_eq!(mean_saturation(&vec![0; size * size], size), None);
        assert_eq!(mean_saturation(&[], 0), None);
        assert_eq!(mean_saturation(&[1, 2], 4), None);
    }
}
