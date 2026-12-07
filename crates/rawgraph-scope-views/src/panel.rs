//! `ScopePanel`: all four views plus a compact toolbar and an adaptive layout.

use crate::layout::{arrange, content_rect, PanelLayout, ScopeKind};
use crate::prepare::{analyze_panes, PrepareSettings, PreparedScopes};
use crate::readout::{clip_spans, saturation_spans, ReadoutSpan, SpanTone};
use crate::style::{parade_mode_label, HistogramMode, ScaleKind, ScopeStyle, WaveformMode};
use crate::freq_view::FrequencyView;
use crate::views::{
    HistogramView, ParadeView, VectorscopeView, WaveformView, CLIP_HIGH, CLIP_LOW,
};
use egui::text::{LayoutJob, TextFormat};
use egui::{pos2, Color32, FontId, Rect, Ui, UiBuilder, Vec2};
use rawgraph_scopes::{ClipStats, DisplayImage, ParadeMode};

/// Height of the one-line clipping / saturation readout under the toolbar.
const READOUT_ROW_H: f32 = 18.0;

/// A slot retains its selection and draw-only settings even when hidden.
struct Pane {
    kind: ScopeKind,
    style: ScopeStyle,
    waveform: WaveformView,
    parade: ParadeView,
    vectorscope: VectorscopeView,
    histogram: HistogramView,
    frequency: FrequencyView,
}

/// Serializable settings only: no prepared data, textures, or transient pointer state.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PanelPreferences {
    pub layout: PanelLayout,
    pub focus: ScopeKind,
    pub panes: [PanePreferences; 9],
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PanePreferences {
    pub kind: ScopeKind,
    pub style: ScopeStyle,
}

impl Default for PanelPreferences {
    fn default() -> Self {
        Self { layout: PanelLayout::Auto, focus: ScopeKind::Waveform,
            panes: std::array::from_fn(|i| PanePreferences { kind: ScopeKind::CLASSIC[i % 4], style: ScopeStyle::default() }) }
    }
}

/// All four scopes with a toolbar. Embed with [`ScopePanel::show`] and feed it with
/// [`ScopePanel::set_image`], or (off the UI thread) with
/// [`ScopePanel::prepare_settings`] -> [`prepare`] -> [`ScopePanel::set_prepared`].
pub struct ScopePanel {
    pub layout: PanelLayout,
    /// Scope shown when the arrangement has fewer than four cells (Auto fallback).
    pub focus: ScopeKind,
    pub style: ScopeStyle,
    /// Pixel sampling step handed to `analyze` (1 = every pixel).
    pub sample_step: usize,
    /// Simulated pointer, relative to the panel's top-left corner (tests, screenshots).
    pub simulated_pointer: Option<Vec2>,
    pub waveform: WaveformView,
    pub parade: ParadeView,
    pub vectorscope: VectorscopeView,
    pub histogram: HistogramView,
    /// Scopes drawn in the last frame (index = `ScopeKind`).
    visible: [bool; ScopeKind::COUNT],
    /// Settings the displayed data was prepared with.
    shown: Option<PrepareSettings>,
    /// Clipping statistics of the shown data.
    clipping: Option<ClipStats>,
    /// Mean saturation (percent) of the shown data.
    mean_saturation: Option<f32>,
    panes: [Pane; 9],
    visible_count: usize,
}

impl Default for ScopePanel {
    fn default() -> Self {
        Self::new()
    }
}

impl ScopePanel {
    pub fn new() -> Self {
        Self {
            layout: PanelLayout::Auto,
            focus: ScopeKind::Waveform,
            style: ScopeStyle::default(),
            sample_step: 1,
            simulated_pointer: None,
            waveform: WaveformView::new(),
            parade: ParadeView::new(),
            vectorscope: VectorscopeView::new(),
            histogram: HistogramView::new(),
            // Before the first draw the default panes (the classic scopes) count as visible.
            visible: std::array::from_fn(|i| ScopeKind::CLASSIC.contains(&ScopeKind::ALL[i])),
            shown: None,
            clipping: None,
            mean_saturation: None,
            panes: std::array::from_fn(|i| Pane { kind: ScopeKind::CLASSIC[i % 4], style: ScopeStyle::default(), waveform: WaveformView::new(), parade: ParadeView::new(), vectorscope: VectorscopeView::new(), histogram: HistogramView::new(), frequency: FrequencyView::new() }),
            visible_count: 4,
        }
    }

    pub fn preferences(&self) -> PanelPreferences {
        PanelPreferences { layout: self.layout, focus: self.focus,
            panes: std::array::from_fn(|i| PanePreferences { kind: self.panes[i].kind, style: self.panes[i].style.clone() }) }
    }

    pub fn apply_preferences(&mut self, prefs: &PanelPreferences) {
        self.layout = prefs.layout;
        self.focus = prefs.focus;
        for (pane, saved) in self.panes.iter_mut().zip(&prefs.panes) {
            pane.kind = saved.kind;
            pane.style = saved.style.clone();
        }
    }

    /// Current state as the settings the pixels have to be prepared with.
    pub fn prepare_settings(&self) -> PrepareSettings {
        PrepareSettings {
            panes: self.panes.iter().take(self.visible_count).map(|p| {
                let mut s = PrepareSettings {
                    waveform: p.kind == ScopeKind::Waveform,
                    parade: p.kind == ScopeKind::Parade,
                    vectorscope: p.kind == ScopeKind::Vectorscope,
                    histogram: p.kind == ScopeKind::Histogram,
                    frequency: p.kind == ScopeKind::Frequency,
                    frequency_2d: p.kind == ScopeKind::Frequency && p.style.frequency_2d,
                    step: self.sample_step.max(1),
                    clipping: self.style.clip_readout,
                    ..Default::default()
                };
                if !matches!(p.kind, ScopeKind::Histogram | ScopeKind::Frequency) {
                    s.gain = p.style.gain;
                    s.colourise = p.style.colourise;
                }
                if matches!(p.kind, ScopeKind::Waveform | ScopeKind::Parade) {
                    s.glow = p.style.glow;
                    s.lowpass = p.style.lowpass;
                }
                if p.kind == ScopeKind::Waveform {
                    s.waveform_mode = p.style.waveform_mode;
                    s.rgb_overlay = p.style.waveform_rgb;
                }
                if p.kind == ScopeKind::Parade { s.parade_mode = p.style.parade_mode; }
                s
            }).collect(),
            waveform: self.visible[ScopeKind::Waveform.index()],
            parade: self.visible[ScopeKind::Parade.index()],
            vectorscope: self.visible[ScopeKind::Vectorscope.index()],
            histogram: self.visible[ScopeKind::Histogram.index()],
            frequency: self.visible[ScopeKind::Frequency.index()],
            frequency_2d: self.panes.iter().take(self.visible_count).any(|p| p.kind == ScopeKind::Frequency && p.style.frequency_2d),
            rgb_overlay: self.style.waveform_rgb,
            gain: self.style.gain,
            colourise: self.style.colourise,
            glow: self.style.glow,
            step: self.sample_step.max(1),
            waveform_mode: self.style.waveform_mode,
            parade_mode: self.style.parade_mode,
            lowpass: self.style.lowpass,
            clipping: self.style.clip_readout || self.style.clip_markers,
            vectorscope_band: rawgraph_scopes::LumaBand::Full,
        }
    }

    /// True when the panel's settings differ from those of the shown data: ask the worker
    /// (or call [`ScopePanel::set_image`]) again.
    pub fn needs_refresh(&self) -> bool {
        self.shown.as_ref() != Some(&self.prepare_settings())
    }

    /// Same as [`ScopePanel::needs_refresh`] (kept for the first API).
    pub fn needs_image(&self) -> bool {
        self.needs_refresh()
    }

    /// Uploads prepared pixels to the GPU textures. No analysis, no pixel conversion.
    pub fn set_prepared(&mut self, ctx: &egui::Context, prepared: PreparedScopes) {
        if prepared.settings != self.prepare_settings() { return; }
        for (index, pane) in self.panes.iter_mut().enumerate() {
            let data = prepared.panes.get(index);
            let wave = data.and_then(|d| d.waveform.as_ref());
            let parade = data.and_then(|d| d.parade_traces().map(|t| (d.parade_mode, t)));
            let vector = data.and_then(|d| d.vectorscope.as_ref());
            let hist = data.and_then(|d| d.histogram.as_ref());
            let freq = data.and_then(|d| d.frequency.as_ref());
            match wave { Some(t) => pane.waveform.set_pixels(ctx, t), None => pane.waveform.clear() }
            match parade { Some((mode, t)) => pane.parade.set_planes(ctx, mode, t), None => pane.parade.clear() }
            match vector { Some(t) => pane.vectorscope.set_pixels(ctx, t), None => pane.vectorscope.clear() }
            match hist { Some(t) => pane.histogram.set_prepared(t), None => pane.histogram.clear() }
            match freq { Some(f) => pane.frequency.set_prepared(ctx, f), None => pane.frequency.clear() }
        }
        match &prepared.waveform {
            Some(t) => self.waveform.set_pixels(ctx, t),
            None => self.waveform.clear(),
        }
        match prepared.parade_traces() {
            Some(t) => self.parade.set_planes(ctx, prepared.parade_mode, t),
            None => self.parade.clear(),
        }
        self.clipping = prepared.clipping.or_else(|| prepared.panes.iter().find_map(|p| p.clipping));
        self.mean_saturation = prepared.mean_saturation.or_else(|| prepared.panes.iter().find_map(|p| p.mean_saturation));
        match &prepared.vectorscope {
            Some(t) => self.vectorscope.set_pixels(ctx, t),
            None => self.vectorscope.clear(),
        }
        match &prepared.histogram {
            Some(h) => self.histogram.set_prepared(h),
            None => self.histogram.clear(),
        }
        self.shown = Some(prepared.settings);
    }

    /// Analyses `img` and prepares + uploads every visible scope (analyze -> prepare ->
    /// set_prepared). Fine for tests and simple use; apps should run the first two
    /// steps on a worker thread.
    pub fn set_image(&mut self, ctx: &egui::Context, img: &DisplayImage) {
        let settings = self.prepare_settings();
        let prepared = analyze_panes(img, &settings, false);
        self.set_prepared(ctx, prepared);
    }

    /// True when a visible Frequency pane has its 2D spectrum texture.
    pub fn frequency_spectrum_shown(&self) -> bool {
        self.panes.iter().take(self.visible_count).any(|p| p.kind == ScopeKind::Frequency && p.frequency.has_spectrum())
    }

    /// Forgets all data; the empty graticules are shown.
    pub fn clear(&mut self) {
        self.waveform.clear();
        self.parade.clear();
        self.vectorscope.clear();
        self.histogram.clear();
        for pane in &mut self.panes {
            pane.waveform.clear(); pane.parade.clear(); pane.vectorscope.clear(); pane.histogram.clear(); pane.frequency.clear();
        }
        self.clipping = None;
        self.mean_saturation = None;
        self.shown = None;
    }

    /// Title of a scope cell: the parade and waveform names follow their modes.
    #[cfg(test)]
    fn title(&self, kind: ScopeKind) -> String {
        match kind {
            ScopeKind::Parade => {
                let mode = if self.parade.has_data() { self.parade.mode() } else { self.style.parade_mode };
                format!("{} Parade", parade_mode_label(mode))
            }
            ScopeKind::Waveform => match self.effective_waveform_mode() {
                WaveformMode::Luma => "Waveform".to_owned(),
                m => format!("Waveform ({})", m.label()),
            },
            k => k.title().to_owned(),
        }
    }

    /// The waveform mode in force: the old `waveform_rgb` flag wins over the mode field.
    #[cfg(test)]
    fn effective_waveform_mode(&self) -> WaveformMode {
        if self.style.waveform_rgb {
            WaveformMode::Rgb
        } else {
            self.style.waveform_mode
        }
    }

    /// The readout row: clipping shares (when something is clipped) and the mean
    /// saturation, in the widest variant that fits `width`. Empty when there is nothing
    /// to say or the row is switched off.
    fn readout_spans(&self, ui: &Ui, width: f32) -> Vec<ReadoutSpan> {
        if !self.style.clip_readout {
            return Vec::new();
        }
        let sat = self.mean_saturation.filter(|_| self.visible[ScopeKind::Vectorscope.index()]);
        let clip = |compact| self.clipping.map(|c| clip_spans(&c, compact)).unwrap_or_default();
        let build = |compact: bool, with_sat: bool| -> Vec<ReadoutSpan> {
            let mut v = clip(compact);
            if let (true, Some(sat)) = (with_sat, sat) {
                v.extend(saturation_spans(sat, !v.is_empty()));
            }
            v
        };
        let font = FontId::proportional(self.style.label_size.max(12.0));
        for (compact, with_sat) in [(false, true), (false, false), (true, true), (true, false)] {
            let spans = build(compact, with_sat);
            if spans.is_empty() || ui.painter().layout_job(spans_job(&spans, &font, &self.style)).size().x <= width {
                return spans;
            }
        }
        build(true, false)
    }

    fn layout_combo(&mut self, ui: &mut Ui) {
        let text = match self.layout {
            PanelLayout::Auto => "Auto",
            PanelLayout::Grid2x2 => "2 x 2",
            PanelLayout::Wide2 => "Side by side",
            PanelLayout::Grid3x3 => "3 x 3",
            PanelLayout::Row4 => "Row",
            PanelLayout::Column4 => "Column",
            PanelLayout::Single(k) => k.short(),
        };
        egui::ComboBox::from_id_salt("scope-layout")
            .selected_text(text)
            .width(70.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.layout, PanelLayout::Auto, "Auto");
                ui.selectable_value(&mut self.layout, PanelLayout::Grid2x2, "2 x 2");
                ui.selectable_value(&mut self.layout, PanelLayout::Wide2, "Side by side");
                ui.selectable_value(&mut self.layout, PanelLayout::Grid3x3, "3 x 3");
                ui.selectable_value(&mut self.layout, PanelLayout::Row4, "Row of four");
                ui.selectable_value(&mut self.layout, PanelLayout::Column4, "Column of four");
                for k in ScopeKind::ALL {
                    ui.selectable_value(&mut self.layout, PanelLayout::Single(k), k.title());
                }
            });
    }

    fn focus_combo(&mut self, ui: &mut Ui) {
        egui::ComboBox::from_id_salt("scope-focus")
            .selected_text(self.focus.short())
            .width(60.0)
            .show_ui(ui, |ui| {
                for k in ScopeKind::ALL {
                    ui.selectable_value(&mut self.focus, k, k.title());
                }
            });
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            for (layout, cols, rows, icon, name) in [
                (PanelLayout::Single(ScopeKind::Waveform), 1, 1, rawgraph_icons::Icon::LayoutSingle, "Single"),
                (PanelLayout::Wide2, 2, 1, rawgraph_icons::Icon::LayoutSideBySide, "Side by side"),
                (PanelLayout::Grid2x2, 2, 2, rawgraph_icons::Icon::Layout2x2, "2 × 2"),
                (PanelLayout::Column4, 1, 4, rawgraph_icons::Icon::LayoutFourStacked, "Four stacked"),
                (PanelLayout::Grid3x3, 3, 3, rawgraph_icons::Icon::Layout3x3, "3 × 3"),
            ] {
                let selected = match layout {
                    PanelLayout::Single(_) => matches!(self.layout, PanelLayout::Single(_)),
                    _ => self.layout == layout,
                };
                let _ = (cols, rows); // only the test hook below needs the grid shape; the SVG carries the drawing
                let response = ui.add_sized([24.0, 22.0], egui::Button::new("").selected(selected));
                #[cfg(test)]
                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("scope-layout-test", cols, rows)), response.rect.center()));
                response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, name));
                rawgraph_icons::paint(ui.painter(), icon, response.rect.center(), ui.visuals().widgets.inactive.fg_stroke.color);
                if response.on_hover_text(name).clicked() { self.layout = layout; }
            }
            ui.menu_button("Shared analysis", |ui| {
                ui.checkbox(&mut self.style.clip_readout, "Clip + saturation readout");
                ui.separator();
                self.layout_combo(ui);
                if self.layout == PanelLayout::Auto { self.focus_combo(ui); }
            });
        });
    }

    /// Toolbar followed by the scopes, filling exactly the available rectangle
    /// (never draws outside it).
    pub fn show(&mut self, ui: &mut Ui) {
        let full = ui.available_rect_before_wrap();
        ui.scope_builder(UiBuilder::new().max_rect(full), |ui| {
            let clip = full.intersect(ui.clip_rect());
            ui.set_clip_rect(clip);
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 2.0);
            self.toolbar(ui);
            let mut top = (ui.min_rect().bottom() + 4.0).min(full.bottom());
            let spans = self.readout_spans(ui, full.width());
            if !spans.is_empty() && full.bottom() - top > READOUT_ROW_H + 40.0 {
                let font = FontId::proportional(self.style.label_size.max(12.0));
                let galley = ui.painter().layout_job(spans_job(&spans, &font, &self.style));
                ui.painter().with_clip_rect(clip).galley(pos2(full.left() + 1.0, top), galley, self.style.label_color);
                top += READOUT_ROW_H;
            }
            let area = Rect::from_min_max(pos2(full.left(), top), full.max);
            let cells = arrange(self.layout, area, self.focus);
            self.visible_count = cells.len();
            self.visible = [false; ScopeKind::COUNT];
            for i in 0..cells.len() {
                self.visible[self.panes[i].kind.index()] = true;
            }
            for (i, (_, cell)) in cells.into_iter().enumerate() {
                #[cfg(test)]
                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("scope-cell-test", i)), cell));
                ui.scope_builder(UiBuilder::new().id_salt(("scope-pane", i)).max_rect(cell), |ui| {
                    ui.set_clip_rect(clip.intersect(cell));
                    ui.horizontal(|ui| {
                        let pane = &mut self.panes[i];
                        let selector_width = (cell.width() - 42.0).clamp(0.0, 60.0);
                        egui::ComboBox::from_id_salt("kind").selected_text(pane.kind.short()).width(selector_width).show_ui(ui, |ui| {
                            for kind in ScopeKind::ALL { ui.selectable_value(&mut pane.kind, kind, kind.title()); }
                        });
                        let (settings_response, _) = egui::containers::menu::MenuButton::from_button(egui::Button::new("").min_size(egui::vec2(22.0, 20.0)))
                            // Stay open while sliders are dragged, clicked or double-click reset.
                            .config(egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside))
                            .ui(ui, |ui| {
                            ui.checkbox(&mut pane.style.graticule, "Graticule");
                            ui.checkbox(&mut pane.style.readout, "Hover readout");
                            match pane.kind {
                                ScopeKind::Histogram => {
                                    for mode in HistogramMode::ALL { ui.selectable_value(&mut pane.style.histogram_mode, mode, mode.label()); }
                                    ui.checkbox(&mut pane.style.histogram_log, "Logarithmic");
                                    crate::two_line_slider::two_line(ui, &mut pane.style.gain, 0.25..=4.0, 1.0, false, "Gain", 3);
                                }
                                ScopeKind::Vectorscope => {
                                    ui.checkbox(&mut pane.style.zoom, "Zoom 2×");
                                    ui.checkbox(&mut pane.style.targets_100, "100% targets");
                                    ui.checkbox(&mut pane.style.skin_line, "Skin line");
                                }
                                ScopeKind::Waveform => {
                                    for mode in WaveformMode::ALL {
                                        if ui.selectable_value(&mut pane.style.waveform_mode, mode, mode.label()).changed() {
                                            pane.style.waveform_rgb = mode == WaveformMode::Rgb;
                                        }
                                    }
                                    ui.checkbox(&mut pane.style.clip_markers, "Clip markers");
                                }
                                ScopeKind::Frequency => {
                                    ui.horizontal(|ui| {
                                        ui.label("View");
                                        ui.selectable_value(&mut pane.style.frequency_2d, false, "Curve");
                                        ui.selectable_value(&mut pane.style.frequency_2d, true, "2D");
                                    });
                                    ui.checkbox(&mut pane.style.frequency_chroma, "Chroma");
                                }
                                ScopeKind::Parade => {
                                    for mode in [ParadeMode::Rgb, ParadeMode::Yrgb, ParadeMode::YCbCr] {
                                        ui.selectable_value(&mut pane.style.parade_mode, mode, parade_mode_label(mode));
                                    }
                                    ui.checkbox(&mut pane.style.clip_markers, "Clip markers");
                                }
                            }
                            if !matches!(pane.kind, ScopeKind::Histogram | ScopeKind::Frequency) {
                                crate::two_line_slider::two_line(ui, &mut pane.style.gain, 0.25..=4.0, 1.0, true, "Gain", 3);
                                ui.checkbox(&mut pane.style.colourise, "Colorize");
                                if matches!(pane.kind, ScopeKind::Waveform | ScopeKind::Parade) {
                                    ui.checkbox(&mut pane.style.glow, "Glow");
                                    ui.checkbox(&mut pane.style.lowpass, "Low-pass");
                                }
                            }
                            if matches!(pane.kind, ScopeKind::Waveform | ScopeKind::Parade | ScopeKind::Histogram) {
                                ui.horizontal(|ui| {
                                    ui.selectable_value(&mut pane.style.scale, ScaleKind::TenBit, "10-bit");
                                    ui.selectable_value(&mut pane.style.scale, ScaleKind::Percent, "%");
                                });
                            }
                            if ui.button("Reset pane settings").clicked() { pane.style = ScopeStyle::default(); }
                        });
                        #[cfg(test)]
                        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("scope-settings-test", i)), settings_response.rect.center()));
                        settings_response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Pane {} settings", i + 1)));
                        rawgraph_icons::paint(ui.painter(), rawgraph_icons::Icon::Settings, settings_response.rect.center(), ui.visuals().widgets.inactive.fg_stroke.color);
                        settings_response.on_hover_text("Pane settings");
                    });
                });
                let content = content_rect(cell);
                let pane = &mut self.panes[i];
                let mut style = pane.style.clone();
                style.pointer_override = self.simulated_pointer.map(|v| full.min + v);
                ui.scope_builder(UiBuilder::new().id_salt(("scope-content", i)).max_rect(content), |ui| {
                    ui.set_clip_rect(clip.intersect(content));
                    match pane.kind {
                        ScopeKind::Waveform => pane.waveform.show(ui, &style),
                        ScopeKind::Parade => pane.parade.show(ui, &style),
                        ScopeKind::Vectorscope => pane.vectorscope.show(ui, &style),
                        ScopeKind::Histogram => pane.histogram.show(ui, &style),
                        ScopeKind::Frequency => pane.frequency.show(ui, &style),
                    };
                });
            }
        });
        ui.advance_cursor_after_rect(full);
    }
}

/// Colour of a readout span.
fn tone_color(tone: SpanTone, style: &ScopeStyle) -> Color32 {
    match tone {
        SpanTone::Label => style.label_color,
        SpanTone::Zero => Color32::from_rgb(170, 170, 176),
        SpanTone::High => CLIP_HIGH,
        SpanTone::Low => CLIP_LOW,
        SpanTone::Red => Color32::from_rgb(255, 112, 104),
        SpanTone::Green => Color32::from_rgb(110, 232, 124),
        SpanTone::Blue => Color32::from_rgb(124, 154, 255),
        SpanTone::Luma => Color32::from_rgb(235, 235, 235),
        SpanTone::Saturation => Color32::from_rgb(235, 200, 150),
    }
}

/// One-line layout job with a colour per span.
fn spans_job(spans: &[ReadoutSpan], font: &FontId, style: &ScopeStyle) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_rows = 1;
    job.wrap.max_width = f32::INFINITY;
    for s in spans {
        job.append(&s.text, 0.0, TextFormat::simple(font.clone(), tone_color(s.tone, style)));
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_scopes::patterns;

    fn frame(panel: &mut ScopePanel, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(800.0, 600.0))), events, ..Default::default() }, |ui| {
            egui::CentralPanel::default().show(ui, |ui| panel.show(ui));
        });
        out.textures_delta.clear();
        out
    }

    fn find_text(out: &egui::FullOutput, text: &str) -> Vec<egui::Pos2> {
        fn visit(shape: &egui::Shape, text: &str, found: &mut Vec<egui::Pos2>) {
            match shape {
                egui::Shape::Text(t) if t.galley.job.text == text => found.push(t.pos + t.galley.size() * 0.5),
                egui::Shape::Vec(shapes) => for s in shapes { visit(s, text, found); },
                _ => {}
            }
        }
        let mut found = Vec::new();
        for s in &out.shapes { visit(&s.shape, text, &mut found); }
        found
    }

    fn click(panel: &mut ScopePanel, ctx: &egui::Context, pos: egui::Pos2) -> egui::FullOutput {
        let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        frame(panel, ctx, vec![egui::Event::PointerMoved(pos), button(true)]);
        frame(panel, ctx, vec![button(false)])
    }

    #[test]
    fn pane_menu_changes_only_selected_slot_and_retains_hidden_settings() {
        let ctx = egui::Context::default();
        let mut panel = ScopePanel::new();
        panel.layout = PanelLayout::Wide2;
        let out = frame(&mut panel, &ctx, vec![]);
        let p = find_text(&out, "Wave")[0];
        click(&mut panel, &ctx, p);
        let out = frame(&mut panel, &ctx, vec![]);
        let p = find_text(&out, "Vectorscope")[0];
        click(&mut panel, &ctx, p);
        assert_eq!(panel.panes[0].kind, ScopeKind::Vectorscope);
        assert_eq!(panel.panes[1].kind, ScopeKind::Parade);
        frame(&mut panel, &ctx, vec![]);
        let p = ctx.data(|d| d.get_temp::<egui::Pos2>(egui::Id::unique(("scope-settings-test", 0))).unwrap());
        click(&mut panel, &ctx, p);
        let out = frame(&mut panel, &ctx, vec![]);
        let p = find_text(&out, "Zoom 2×")[0];
        click(&mut panel, &ctx, p);
        assert!(panel.panes[0].style.zoom);
        assert!(!panel.panes[1].style.zoom);
        panel.layout = PanelLayout::Single(ScopeKind::Waveform);
        frame(&mut panel, &ctx, vec![]);
        panel.layout = PanelLayout::Grid3x3;
        frame(&mut panel, &ctx, vec![]);
        assert!(panel.panes[0].style.zoom);
        assert_eq!(panel.panes[0].kind, ScopeKind::Vectorscope);
        frame(&mut panel, &ctx, vec![]);
        // The menu stays open after an item click (sliders need that); reopen only if closed.
        let mut out = frame(&mut panel, &ctx, vec![]);
        if find_text(&out, "Reset pane settings").is_empty() {
            let p = ctx.data(|d| d.get_temp::<egui::Pos2>(egui::Id::unique(("scope-settings-test", 0))).unwrap());
            click(&mut panel, &ctx, p);
            out = frame(&mut panel, &ctx, vec![]);
        }
        let p = find_text(&out, "Reset pane settings")[0];
        click(&mut panel, &ctx, p);
        assert!(!panel.panes[0].style.zoom);
        assert_eq!(panel.panes[0].kind, ScopeKind::Vectorscope);
    }

    #[test]
    fn layout_icons_and_panes_fit_narrow_and_wide() {
        for width in [320.0, 1000.0] {
            let ctx = egui::Context::default();
            let mut panel = ScopePanel::new();
            let run = |panel: &mut ScopePanel, events| {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(width, 420.0))), events, ..Default::default() }, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| panel.show(ui));
                });
                out.textures_delta.clear();
            };
            run(&mut panel, vec![]);
            let p = ctx.data(|d| d.get_temp::<egui::Pos2>(egui::Id::unique(("scope-layout-test", 2_usize, 1_usize))).unwrap());
            let button = |pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            run(&mut panel, vec![egui::Event::PointerMoved(p), button(true)]);
            run(&mut panel, vec![button(false)]);
            assert_eq!(panel.layout, PanelLayout::Wide2);
            run(&mut panel, vec![]);
            let cell = |i| ctx.data(|d| d.get_temp::<Rect>(egui::Id::unique(("scope-cell-test", i))).unwrap());
            let (a, b) = (cell(0_usize), cell(1_usize));
            assert!((b.left() - a.right() - crate::layout::GAP).abs() < 0.01);
            assert!((a.width() - b.width()).abs() < 0.01);
            for i in 0..2 {
                let c = cell(i);
                let settings = ctx.data(|d| d.get_temp::<egui::Pos2>(egui::Id::unique(("scope-settings-test", i))).unwrap());
                assert!(c.contains(settings));
                let content = content_rect(c);
                let square = crate::geometry::centred_square(content);
                assert!(content.contains_rect(square));
                assert!((square.width() - square.height()).abs() < 0.01);
            }
        }
    }

    #[test]
    fn same_scope_modes_prepare_distinct_pixels_and_identical_panes_share() {
        let mut panel = ScopePanel::new();
        panel.visible_count = 3;
        for p in &mut panel.panes[..3] { p.kind = ScopeKind::Waveform; }
        panel.panes[0].style.waveform_mode = WaveformMode::Red;
        panel.panes[1].style.waveform_mode = WaveformMode::Blue;
        panel.panes[2].style.waveform_mode = WaveformMode::Red;
        let settings = panel.prepare_settings();
        let image = patterns::flat(64, 32, [0.8, 0.3, 0.1]);
        let prepared = analyze_panes(&image, &settings, false);
        assert_ne!(prepared.panes[0].waveform.as_ref().unwrap().rgba, prepared.panes[1].waveform.as_ref().unwrap().rgba);
        assert!(std::sync::Arc::ptr_eq(&prepared.panes[0], &prepared.panes[2]));
        let ctx = egui::Context::default();
        panel.set_prepared(&ctx, prepared);
        assert!(!panel.needs_refresh());
        panel.panes[1].kind = ScopeKind::Parade;
        panel.panes[1].style.parade_mode = ParadeMode::YCbCr;
        let result = analyze_panes(&image, &panel.prepare_settings(), false);
        assert_eq!(result.panes[1].parade_mode, ParadeMode::YCbCr);
        assert_eq!(result.panes[1].parade_traces().unwrap().len(), 3);
    }

    #[test]
    fn needs_refresh_follows_data_modes_only() {
        let ctx = egui::Context::default();
        let img = patterns::color_bars(128, 16, 0.75);
        let mut panel = ScopePanel::new();
        assert!(panel.needs_refresh(), "nothing shown yet");
        panel.set_image(&ctx, &img);
        assert!(!panel.needs_refresh());
        // The histogram mode and marker switches only change drawing.
        panel.style.histogram_mode = HistogramMode::Stacked;
        panel.style.clip_markers = true;
        assert!(!panel.needs_refresh());
        let changes: [fn(&mut ScopePanel); 5] = [
            |p| p.style.parade_mode = ParadeMode::Yrgb,
            |p| p.style.parade_mode = ParadeMode::YCbCr,
            |p| p.style.waveform_mode = WaveformMode::Red,
            |p| p.style.waveform_mode = WaveformMode::Rgb,
            |p| p.style.lowpass = true,
        ];
        for change in changes {
            let mut p = ScopePanel::new();
            p.set_image(&ctx, &img);
            change(&mut p);
            assert!(p.needs_refresh());
            p.set_image(&ctx, &img);
            assert!(!p.needs_refresh(), "set_image brings it back in step");
        }
        // The old flag still switches the overlay on.
        let mut p = ScopePanel::new();
        p.style.waveform_rgb = true;
        assert!(p.prepare_settings().request().waveform.is_none());
        assert_eq!(p.effective_waveform_mode(), WaveformMode::Rgb);
    }

    #[test]
    fn modes_flow_into_the_settings_and_request() {
        let mut p = ScopePanel::new();
        p.style.parade_mode = ParadeMode::Yrgb;
        p.style.waveform_mode = WaveformMode::Blue;
        p.style.lowpass = true;
        let s = p.prepare_settings();
        assert_eq!((s.parade_mode, s.waveform_mode, s.lowpass), (ParadeMode::Yrgb, WaveformMode::Blue, true));
        let r = s.request();
        assert_eq!(r.parade_mode, ParadeMode::Yrgb);
        assert_eq!(r.waveform_channel, rawgraph_scopes::WaveformChannel::Blue);
        assert!(r.lowpass && r.clip_stats);
        p.style.clip_readout = false;
        p.style.clip_markers = false;
        assert!(!p.prepare_settings().request().clip_stats);
    }

    #[test]
    fn frequency_pane_asks_for_the_analysis_only_while_visible() {
        let mut panel = ScopePanel::new();
        assert!(!panel.prepare_settings().wants_frequency(), "default panes are the four classic scopes");
        assert_eq!(panel.panes[4].kind, ScopeKind::Waveform);
        panel.layout = PanelLayout::Single(ScopeKind::Waveform);
        panel.visible_count = 1;
        panel.panes[0].kind = ScopeKind::Frequency;
        panel.visible = [false, false, false, false, true];
        let s = panel.prepare_settings();
        assert!(s.frequency && s.wants_frequency() && !s.frequency_2d);
        assert!(s.panes[0].frequency && !s.panes[0].waveform);
        assert_eq!(s.effective_step(), 1);
        panel.panes[0].style.frequency_2d = true;
        assert!(panel.prepare_settings().panes[0].frequency_2d);
        // A hidden frequency pane (not among the visible panes) costs nothing.
        panel.visible = [true, false, false, false, false];
        panel.visible_count = 1;
        panel.panes[0].kind = ScopeKind::Waveform;
        assert!(!panel.prepare_settings().wants_frequency());
    }

    #[test]
    fn frequency_pane_draws_and_takes_prepared_data() {
        let ctx = egui::Context::default();
        let mut panel = ScopePanel::new();
        panel.layout = PanelLayout::Single(ScopeKind::Frequency);
        panel.panes[0].kind = ScopeKind::Frequency;
        frame(&mut panel, &ctx, vec![]);
        let img = patterns::flat(256, 256, [0.5; 3]);
        panel.set_image(&ctx, &img);
        assert!(!panel.needs_refresh());
        assert!(panel.panes[0].frequency.has_data());
        panel.panes[0].style.frequency_2d = true;
        assert!(panel.needs_refresh(), "the 2D view needs the spectrum");
        panel.set_image(&ctx, &img);
        assert!(panel.panes[0].frequency.has_spectrum(), "the 2D view has its texture");
        frame(&mut panel, &ctx, vec![]);
    }

    #[test]
    fn titles_follow_the_modes() {
        let mut p = ScopePanel::new();
        assert_eq!(p.title(ScopeKind::Parade), "RGB Parade");
        assert_eq!(p.title(ScopeKind::Waveform), "Waveform");
        p.style.parade_mode = ParadeMode::YCbCr;
        p.style.waveform_mode = WaveformMode::Green;
        assert_eq!(p.title(ScopeKind::Parade), "YCbCr Parade");
        assert_eq!(p.title(ScopeKind::Waveform), "Waveform (G)");
        assert_eq!(p.title(ScopeKind::Histogram), "Histogram");
    }

    #[test]
    fn pane_gain_sliders_are_two_line_and_drag_and_reset_in_the_menu() {
        for (kind, log) in [(ScopeKind::Histogram, false), (ScopeKind::Waveform, true)] {
            let ctx = egui::Context::default();
            let mut panel = ScopePanel::new();
            panel.layout = PanelLayout::Single(kind);
            frame(&mut panel, &ctx, vec![]);
            frame(&mut panel, &ctx, vec![]);
            let p = ctx.data(|d| d.get_temp::<egui::Pos2>(egui::Id::unique(("scope-settings-test", 0))).unwrap());
            click(&mut panel, &ctx, p);
            let out = frame(&mut panel, &ctx, vec![]);
            let label = find_text(&out, "Gain")[0];
            // The menu paints the track 4 px line under the label; locate it from the shapes.
            fn track(shape: &egui::Shape, label: egui::Pos2, best: &mut Option<[egui::Pos2; 2]>) {
                match shape {
                    egui::Shape::LineSegment { points, stroke } if stroke.width == 4.0 && points[0].y > label.y && (points[0].x - label.x).abs() < 60.0 => {
                        if best.is_none_or(|b| points[0].y < b[0].y) { *best = Some(*points); }
                    }
                    egui::Shape::Vec(v) => for s in v { track(s, label, best); },
                    _ => {}
                }
            }
            let mut best = None;
            for s in &out.shapes { track(&s.shape, label, &mut best); }
            let [l, r] = best.expect("gain track under its label");
            assert!(r.x - l.x > 80.0, "gain track must be full width, was {}", r.x - l.x);
            let at = |f: f32| egui::pos2(l.x + (r.x - l.x) * f, l.y);
            let press = |p, pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            frame(&mut panel, &ctx, vec![egui::Event::PointerMoved(at(0.9))]);
            frame(&mut panel, &ctx, vec![press(at(0.9), true)]);
            frame(&mut panel, &ctx, vec![egui::Event::PointerMoved(at(0.8))]);
            frame(&mut panel, &ctx, vec![press(at(0.8), false)]);
            let high = panel.panes[0].style.gain;
            assert!(high > 1.2, "{kind:?}: drag should raise gain, got {high}");
            assert_eq!(log, kind != ScopeKind::Histogram);
            // Double-clicking the label resets to the default gain.
            for _ in 0..2 { click(&mut panel, &ctx, label); }
            assert!((panel.panes[0].style.gain - 1.0).abs() < 1e-3, "{kind:?}: reset gave {}", panel.panes[0].style.gain);
        }
    }
}
