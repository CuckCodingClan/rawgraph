//! The frequency scope view: radial spectrum (log amplitude over frequency) with the noise
//! floor and the resolution marker, or the 2D spectrum as a greyscale picture. The pure
//! mapping and text helpers are unit-tested.
//!
//! Everything is relative to the analysed picture (the preview size, 2560 px on the long
//! side by default), not to the full-resolution file.

use crate::geometry::centred_square;
use crate::prepare::PreparedFrequency;
use crate::style::{ScopeStyle, CB_TINT, CR_TINT, LUMA_TINT};
use crate::views::{alloc, badge, label_font, pointer, texture_name, upload, CURSOR};
use egui::{pos2, vec2, Align2, Color32, Rect, Response, Sense, Shape, Stroke, TextureHandle, Ui};

/// Lowest and highest amplitude of the plot, in 10-bit codes.
pub const AMP_MIN: f32 = 0.1;
pub const AMP_MAX: f32 = 1000.0;

/// Height reserved below the plot for the x labels.
const FOOTER: f32 = 15.0;
/// Width reserved left of the plot for the amplitude labels.
const GUTTER: f32 = 30.0;
const NOISE_COLOR: Color32 = Color32::from_rgb(232, 160, 64);

/// Position (0 = bottom, 1 = top) of an amplitude on the log axis.
pub fn amp_to_t(amp: f32) -> f32 {
    let a = if amp.is_finite() { amp } else { 0.0 };
    ((a.max(AMP_MIN) / AMP_MIN).ln() / (AMP_MAX / AMP_MIN).ln()).clamp(0.0, 1.0)
}

/// Inverse of [`amp_to_t`] (round-trip tested).
#[cfg(test)]
fn t_to_amp(t: f32) -> f32 {
    AMP_MIN * (AMP_MAX / AMP_MIN).powf(t.clamp(0.0, 1.0))
}

/// x position (0..1 of Nyquist) of the centre of ring `i` of `bins`.
pub fn ring_x(i: usize, bins: usize) -> f32 {
    (i as f32 + 0.5) / bins.max(1) as f32
}

/// Ring under the x position `t` (0..1 of the plot width).
pub fn ring_at(t: f32, bins: usize) -> usize {
    ((t.clamp(0.0, 1.0) * bins as f32) as usize).min(bins.saturating_sub(1))
}

/// Cycles per pixel of a share of Nyquist.
pub fn cycles_per_pixel(share: f32) -> f32 {
    share * 0.5
}

/// Line pairs across the long side of the picture for a share of Nyquist.
pub fn line_pairs(share: f32, width: u32, height: u32) -> f32 {
    share * 0.5 * width.max(height) as f32
}

fn one_decimal(v: Option<f32>) -> String {
    v.map_or("–".to_owned(), |v| format!("{v:.1}"))
}

/// "Noise Y 2.1 · Cb 0.8 · Cr 0.9 codes".
pub fn noise_text(noise: [Option<f32>; 3]) -> String {
    format!("Noise Y {} · Cb {} · Cr {} codes", one_decimal(noise[0]), one_decimal(noise[1]), one_decimal(noise[2]))
}

/// "Resolution 72 % of Nyquist" (a dash when no detail rises above the noise).
pub fn resolution_text(resolution: Option<f32>) -> String {
    match resolution {
        Some(r) => format!("Resolution {:.0} % of Nyquist", r * 100.0),
        None => "Resolution –".to_owned(),
    }
}

/// "measured at 2560×1707".
pub fn size_text(width: u32, height: u32) -> String {
    format!("measured at {width}×{height}")
}

/// Hover text on the curve.
pub fn curve_hover_text(share: f32, amp: f32, width: u32, height: u32) -> String {
    format!(
        "{:.0} % Nyquist · {:.2} c/px\n{:.0} lp · {} codes",
        share * 100.0,
        cycles_per_pixel(share),
        line_pairs(share, width, height),
        if amp < 10.0 { format!("{amp:.2}") } else { format!("{amp:.0}") }
    )
}

/// Hover text on the 2D spectrum: signed shares of Nyquist along x and y.
pub fn spectrum_hover_text(tx: f32, ty: f32) -> String {
    let (fx, fy) = spectrum_shares(tx, ty);
    format!("fx {:+.0} %  fy {:+.0} % Nyquist", fx * 100.0, fy * 100.0)
}

/// Position in the 2D spectrum square (0..1 each) as signed shares of Nyquist (-1..1; DC centred).
pub fn spectrum_shares(tx: f32, ty: f32) -> (f32, f32) {
    ((tx.clamp(0.0, 1.0) - 0.5) * 2.0, (ty.clamp(0.0, 1.0) - 0.5) * 2.0)
}

/// Greyscale premultiplied RGBA8 of a log-amplitude spectrum, normalised between its 2nd and
/// 99.8th percentile.
pub fn spectrum_to_rgba(log_amplitude: &[f32]) -> Vec<u8> {
    let mut sorted: Vec<f32> = log_amplitude.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_by(f32::total_cmp);
    let at = |p: f32| sorted.get(((sorted.len().max(1) - 1) as f32 * p).round() as usize).copied().unwrap_or(0.0);
    let (lo, hi) = (at(0.02), at(0.998));
    let range = (hi - lo).max(0.1);
    let mut out = Vec::with_capacity(log_amplitude.len() * 4);
    for v in log_amplitude {
        let g = if v.is_finite() { (((v - lo) / range).clamp(0.0, 1.0) * 255.0).round() as u8 } else { 0 };
        out.extend([g, g, g, 255]);
    }
    out
}

fn tint(t: [f32; 3]) -> Color32 {
    Color32::from_rgb((t[0] * 255.0) as u8, (t[1] * 255.0) as u8, (t[2] * 255.0) as u8)
}

/// Frequency scope.
#[derive(Default)]
pub struct FrequencyView {
    data: Option<PreparedFrequency>,
    tex: Option<TextureHandle>,
}

impl FrequencyView {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores the analysis and uploads the 2D spectrum (cheap).
    pub fn set_prepared(&mut self, ctx: &egui::Context, f: &PreparedFrequency) {
        match &f.spectrum {
            Some(t) => upload(ctx, &mut self.tex, &texture_name("frequency"), &t.rgba, t.width, t.height),
            None => self.tex = None,
        }
        self.data = Some(f.clone());
    }

    pub fn clear(&mut self) {
        self.data = None;
        self.tex = None;
    }

    pub fn has_data(&self) -> bool {
        self.data.is_some()
    }

    pub fn show(&mut self, ui: &mut Ui, style: &ScopeStyle) -> Response {
        let (outer, resp) = alloc(ui);
        let p = ui.painter().with_clip_rect(outer);
        let line_h = style.label_size + 3.0;
        let rows = if self.data.is_some() && outer.height() >= 140.0 { 2 } else { 0 };
        let readout_h = rows as f32 * line_h;
        let footer = if style.graticule && !style.frequency_2d { FOOTER } else { 0.0 };
        let gutter = if style.graticule && !style.frequency_2d { GUTTER } else { 4.0 };
        let plot = Rect::from_min_max(
            pos2(outer.left() + gutter, outer.top() + 6.0),
            pos2(outer.right() - 6.0, outer.bottom() - footer - readout_h - 1.0),
        );
        if plot.width() < 24.0 || plot.height() < 16.0 {
            return resp;
        }
        p.rect_filled(plot, 0.0, style.background);
        let font = label_font(style);
        if style.frequency_2d {
            self.show_2d(&p, plot, &resp, style);
        } else {
            self.show_curve(&p, plot, &resp, style);
        }
        if let (Some(d), true) = (&self.data, rows > 0) {
            let a = &d.analysis;
            let top = outer.bottom() - readout_h;
            p.text(pos2(outer.left() + 4.0, top), Align2::LEFT_TOP, noise_text(a.noise), font.clone(), style.label_color);
            let long = format!("{} · {}", resolution_text(a.resolution), size_text(a.width, a.height));
            let text = if p.layout_no_wrap(long.clone(), font.clone(), style.label_color).size().x <= outer.width() - 8.0 {
                long
            } else {
                resolution_text(a.resolution)
            };
            p.text(pos2(outer.left() + 4.0, top + line_h), Align2::LEFT_TOP, text, font, style.label_color);
            let note = Rect::from_min_max(pos2(outer.left(), top), outer.max);
            ui.interact(note, resp.id.with("freq-note"), Sense::hover())
                .on_hover_text("Relative to the analysed picture (the preview size), not the full-resolution file.");
        }
        resp
    }

    fn show_curve(&self, p: &egui::Painter, plot: Rect, resp: &Response, style: &ScopeStyle) {
        let font = label_font(style);
        let x_at = |share: f32| plot.left() + share * plot.width();
        let y_at = |amp: f32| plot.bottom() - amp_to_t(amp) * plot.height();
        if style.graticule {
            for amp in [0.1f32, 1.0, 10.0, 100.0, 1000.0] {
                let y = y_at(amp);
                p.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0, style.graticule_color));
                p.text(pos2(plot.left() - 3.0, y), Align2::RIGHT_CENTER, format!("{amp}"), font.clone(), style.label_color);
            }
            let narrow = plot.width() < 200.0;
            let (w, h) = self.data.as_ref().map_or((0, 0), |d| (d.analysis.width, d.analysis.height));
            for i in 0..=4 {
                let share = i as f32 / 4.0;
                let x = x_at(share);
                let color = if i == 0 || i == 4 { style.graticule_strong } else { style.graticule_color };
                p.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, color));
                if narrow && i % 2 == 1 {
                    continue;
                }
                let (anchor, text) = match i {
                    0 => (Align2::LEFT_TOP, "0".to_owned()),
                    4 if w > 0 && !narrow => (Align2::RIGHT_TOP, format!("100 % · {:.0} lp", line_pairs(1.0, w, h))),
                    4 => (Align2::RIGHT_TOP, "100 %".to_owned()),
                    _ => (Align2::CENTER_TOP, format!("{}", i * 25)),
                };
                p.text(pos2(x, plot.bottom() + 2.0), anchor, text, font.clone(), style.label_color);
            }
        }
        let Some(d) = &self.data else { return };
        let a = &d.analysis;
        let bins = a.radial[0].len();
        if bins == 0 {
            return;
        }
        let curve = |c: usize| -> Vec<egui::Pos2> {
            a.radial[c].iter().enumerate().map(|(i, &v)| pos2(x_at(ring_x(i, bins)), y_at(v))).collect()
        };
        if style.frequency_chroma {
            p.add(Shape::line(curve(1), Stroke::new(1.0, tint(CB_TINT).gamma_multiply(0.85))));
            p.add(Shape::line(curve(2), Stroke::new(1.0, tint(CR_TINT).gamma_multiply(0.85))));
        }
        if let Some(n) = a.noise[0].filter(|n| *n > 0.0) {
            let y = y_at(n);
            p.extend(Shape::dashed_line(&[pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0, NOISE_COLOR), 5.0, 4.0));
        }
        if let Some(r) = a.resolution {
            let x = x_at(r);
            p.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, CURSOR.gamma_multiply(0.7)));
        }
        p.add(Shape::line(curve(0), Stroke::new(1.4, tint(LUMA_TINT))));
        if let Some(pos) = pointer(resp, style).filter(|q| plot.contains(*q)) {
            let i = ring_at((pos.x - plot.left()) / plot.width(), bins);
            let share = ring_x(i, bins);
            let x = x_at(share);
            let amp = a.radial[0][i];
            p.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0, CURSOR.gamma_multiply(0.8)));
            p.circle_filled(pos2(x, y_at(amp)), 2.5, CURSOR);
            // Top right: the spectrum of a photo falls from left to right, so that corner is free
            // (the badge has its own dark backing where the cursor line crosses it).
            let m = 4.0;
            let (anchor, at) = (Align2::RIGHT_TOP, plot.right_top() + vec2(-m, m));
            badge(&p.with_clip_rect(plot), at, anchor, curve_hover_text(share, amp, a.width, a.height), style, CURSOR);
        }
    }

    fn show_2d(&self, p: &egui::Painter, plot: Rect, resp: &Response, style: &ScopeStyle) {
        let square = centred_square(plot);
        if let Some(tex) = &self.tex {
            p.image(tex.id(), square, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        if style.graticule {
            let c = square.center();
            let stroke = Stroke::new(1.0, style.graticule_color.gamma_multiply(0.8));
            p.line_segment([pos2(square.left(), c.y), pos2(square.right(), c.y)], stroke);
            p.line_segment([pos2(c.x, square.top()), pos2(c.x, square.bottom())], stroke);
        }
        if let Some(pos) = pointer(resp, style).filter(|q| square.contains(*q) && self.tex.is_some()) {
            let (tx, ty) = ((pos.x - square.left()) / square.width(), (pos.y - square.top()) / square.height());
            badge(&p.with_clip_rect(plot), square.left_top() + vec2(4.0, 4.0), Align2::LEFT_TOP, spectrum_hover_text(tx, ty), style, CURSOR);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amplitude_axis_is_log_and_clamped() {
        assert_eq!(amp_to_t(AMP_MIN), 0.0);
        assert!((amp_to_t(AMP_MAX) - 1.0).abs() < 1e-6);
        assert_eq!(amp_to_t(0.0), 0.0);
        assert_eq!(amp_to_t(f32::NAN), 0.0);
        assert_eq!(amp_to_t(1e6), 1.0);
        // Equal ratios are equally far apart.
        let (a, b, c) = (amp_to_t(1.0), amp_to_t(10.0), amp_to_t(100.0));
        assert!(((b - a) - (c - b)).abs() < 1e-5);
        for v in [0.2f32, 1.0, 7.5, 120.0] {
            assert!((t_to_amp(amp_to_t(v)) / v - 1.0).abs() < 1e-4, "{v}");
        }
    }

    #[test]
    fn rings_map_to_x_and_back() {
        let bins = 64;
        assert!((ring_x(0, bins) - 0.5 / 64.0).abs() < 1e-6);
        assert!((ring_x(63, bins) - 63.5 / 64.0).abs() < 1e-6);
        for i in 0..bins {
            assert_eq!(ring_at(ring_x(i, bins), bins), i);
        }
        assert_eq!(ring_at(-1.0, bins), 0);
        assert_eq!(ring_at(2.0, bins), bins - 1);
        assert_eq!(ring_at(0.5, 0), 0);
    }

    #[test]
    fn frequency_units() {
        assert_eq!(cycles_per_pixel(1.0), 0.5);
        assert_eq!(line_pairs(1.0, 2560, 1707), 1280.0);
        assert_eq!(line_pairs(0.5, 1000, 3000), 750.0);
    }

    #[test]
    fn readout_texts() {
        assert_eq!(noise_text([Some(2.14), Some(0.8), Some(0.91)]), "Noise Y 2.1 · Cb 0.8 · Cr 0.9 codes");
        assert_eq!(noise_text([Some(2.0), None, Some(0.0)]), "Noise Y 2.0 · Cb – · Cr 0.0 codes");
        assert_eq!(resolution_text(Some(0.724)), "Resolution 72 % of Nyquist");
        assert_eq!(resolution_text(None), "Resolution –");
        assert_eq!(size_text(2560, 1707), "measured at 2560×1707");
        assert!(curve_hover_text(0.5, 3.0, 2560, 1707).contains("50 % Nyquist"));
        assert!(curve_hover_text(0.5, 3.0, 2560, 1707).contains("640 lp"));
        assert_eq!(spectrum_hover_text(0.5, 0.5), "fx +0 %  fy +0 % Nyquist");
        assert_eq!(spectrum_shares(1.0, 0.0), (1.0, -1.0));
    }

    #[test]
    fn spectrum_is_normalised_between_percentiles() {
        let v: Vec<f32> = (0..1000).map(|i| i as f32 / 100.0).collect();
        let rgba = spectrum_to_rgba(&v);
        assert_eq!(rgba.len(), 4000);
        assert!(rgba.chunks(4).all(|c| c[0] == c[1] && c[1] == c[2] && c[3] == 255));
        assert_eq!(rgba[0], 0);
        assert_eq!(rgba[4 * 999], 255);
        assert!(rgba.chunks(4).map(|c| c[0]).collect::<Vec<_>>().windows(2).all(|w| w[0] <= w[1]));
        // A constant spectrum does not blow up.
        assert!(spectrum_to_rgba(&[1.0; 16]).chunks(4).all(|c| c[0] == 0));
        assert!(spectrum_to_rgba(&[]).is_empty());
    }
}
