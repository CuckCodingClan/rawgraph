//! Slint-free result of one analysis: what each visible pane draws.

use rawgraph_scope_prep::{readout, ClipStats, PreparedScopes};
use rawgraph_scopes::vectorscope_bin;
use rawgraph_scopes::vectorscope_targets;
use rawgraph_scope_prep::VECTORSCOPE_SIZE;

use super::freq::{self, FreqHover};
use super::layout::{Kind, Panel, Slot};
use super::raster::{clipped_ends, hconcat, histogram_raw, Raw};

/// Everything one pane shows.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneView {
    pub slot: Slot,
    pub prepared: Option<std::sync::Arc<PreparedScopes>>,
    pub picture: Option<Raw>,
    /// Parade columns.
    pub planes: i32,
    /// Radial amplitudes retained so the UI can regenerate paths for each plot size.
    pub radial: [Vec<f32>; 3],
    pub curves: [String; 3],
    /// Fractions of the plot, -1 when absent.
    pub noise_line: f32,
    pub res_line: f32,
    pub axis_end: String,
    pub noise_text: String,
    pub res_text: String,
    pub hover: FreqHover,
    /// Histogram: the (low, high) end bin runs off the top of the plot.
    pub hist_clip: (bool, bool),
}

impl PaneView {
    /// A pane without data (nothing analysed yet).
    pub fn empty(slot: Slot) -> PaneView {
        PaneView {
            slot,
            prepared: None,
            picture: None,
            planes: 3,
            radial: Default::default(),
            curves: Default::default(),
            noise_line: -1.0,
            res_line: -1.0,
            axis_end: "100 %".into(),
            noise_text: String::new(),
            res_text: String::new(),
            hover: FreqHover::default(),
            hist_clip: (false, false),
        }
    }

    pub fn resize_curves(&mut self, w: f32, h: f32) {
        self.curves = self.radial.each_ref().map(|values| freq::curve_commands(values, w, h));
    }
}

/// Panes, readout line and the panel they were made for.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub panel: Panel,
    pub panes: Vec<PaneView>,
    pub readout: String,
    /// The same line as coloured pieces.
    pub spans: Vec<readout::ReadoutSpan>,
}

/// Frame without pictures (layout / kinds already right, data follows).
pub fn empty_frame(panel: &Panel) -> Frame {
    Frame { panel: panel.clone(), panes: panel.visible().iter().map(|s| PaneView::empty(*s)).collect(), readout: String::new(), spans: Vec::new() }
}

/// Clipping (only the shares when something clips) and mean saturation as coloured pieces:
/// `hi R<0.1 G0.0 B0.0 Y0.0 · lo R11.9 ... · sat 14 %`.
pub fn readout_spans(clipping: Option<ClipStats>, saturation: Option<f32>) -> Vec<readout::ReadoutSpan> {
    let mut out = Vec::new();
    if let Some(stats) = &clipping {
        let spans = readout::clip_spans(stats, true);
        if spans.is_empty() {
            out.push(readout::ReadoutSpan { text: "no clipping".into(), tone: readout::SpanTone::Label });
        } else {
            out.extend(spans);
        }
    }
    if let Some(sat) = saturation {
        out.extend(readout::saturation_spans(sat, !out.is_empty()));
    }
    out
}

/// Colour (0xRRGGBB) a readout piece is drawn in.
pub fn tone_rgb(tone: readout::SpanTone) -> u32 {
    use readout::SpanTone::*;
    match tone {
        Label => 0xb4b9c2,
        Zero => 0x8c9199,
        High => 0xf4f4f4,
        Low => 0xc4c4c4,
        Red => 0xff6b6b,
        Green => 0x6bdc7b,
        Blue => 0x6b9bff,
        Luma => 0xe0e0e0,
        Saturation => 0xf0c060,
    }
}

/// Clipping (only the shares when something clips) and mean saturation of the first pane that has them.
pub fn readout_text(clipping: Option<ClipStats>, saturation: Option<f32>) -> String {
    let mut parts = Vec::new();
    if let Some(stats) = &clipping {
        let spans = readout::clip_spans(stats, true);
        parts.push(if spans.is_empty() { "no clipping".to_owned() } else { format!("clip {}", readout::spans_text(&spans)) });
    }
    if let Some(sat) = saturation {
        parts.push(readout::spans_text(&readout::saturation_spans(sat, false)));
    }
    parts.join(" \u{b7} ")
}

fn mark_edges(raw: &mut Raw, traces: &[rawgraph_scope_prep::PreparedTrace]) {
    use rawgraph_scope_prep::render::{EDGE_HIGH, EDGE_LOW};
    let mut offset = 0;
    for trace in traces {
        for (x, flags) in trace.edges.iter().copied().enumerate().take(trace.width) {
            for (flag, y) in [(EDGE_HIGH, 0), (EDGE_LOW, raw.height - 1)] {
                if flags & flag != 0 {
                    let i = (y * raw.width + offset + x) * 4;
                    raw.rgba[i..i + 4].copy_from_slice(&[255, 64, 64, 255]);
                }
            }
        }
        offset += trace.width;
    }
}

fn pane_view(slot: &Slot, p: &PreparedScopes) -> PaneView {
    let mut v = PaneView::empty(*slot);
    match slot.kind {
        Kind::Waveform => {
            v.picture = p.waveform.as_ref().and_then(Raw::from_trace);
            if slot.glow {
                if let Some(raw) = &mut v.picture { raw.glow(); }
            }
            // Monochrome single-trace waveform (Luma / R / G / B with Colorize off) uses the green-cast LUMA_TINT: draw it neutral.
            if !slot.colourise && slot.waveform_mode != rawgraph_scope_prep::WaveformMode::Rgb {
                if let Some(raw) = &mut v.picture { raw.neutralise(); }
            }
            if slot.clip_markers {
                if let (Some(raw), Some(trace)) = (&mut v.picture, &p.waveform) {
                    mark_edges(raw, std::slice::from_ref(trace));
                }
            }
        }
        Kind::Parade => {
            let traces = p.parade_traces();
            v.planes = traces.map_or(3, |t| t.len() as i32);
            v.picture = traces.and_then(|traces| {
                if !slot.glow { return hconcat(traces); }
                let glowing: Vec<_> = traces.iter().map(|trace| {
                    let mut trace = trace.clone();
                    if let Some(mut raw) = Raw::from_trace(&trace) {
                        raw.glow();
                        trace.rgba = raw.rgba;
                    }
                    trace
                }).collect();
                hconcat(&glowing)
            });
            // Colorize off draws every plane with LUMA_TINT (green cast): make it neutral.
            if !slot.colourise {
                if let Some(raw) = &mut v.picture { raw.neutralise(); }
            }
            if slot.clip_markers {
                if let (Some(raw), Some(traces)) = (&mut v.picture, traces) {
                    mark_edges(raw, traces);
                }
            }
        }
        Kind::Vectorscope => {
            v.picture = p.vectorscope.as_ref().and_then(Raw::from_trace).map(|mut raw| {
                if !slot.colourise { raw.neutralise(); }
                let zoom = [1, 2, 4].get(slot.vector_zoom as usize).copied().unwrap_or(1);
                if zoom == 1 { return raw; }
                let mut out = raw.clone();
                for y in 0..raw.height {
                    for x in 0..raw.width {
                        let sx = raw.width / 2 - raw.width / (2 * zoom) + x / zoom;
                        let sy = raw.height / 2 - raw.height / (2 * zoom) + y / zoom;
                        let src = (sy * raw.width + sx) * 4;
                        let dst = (y * raw.width + x) * 4;
                        out.rgba[dst..dst + 4].copy_from_slice(&raw.rgba[src..src + 4]);
                    }
                }
                out
            });
        }
        Kind::Histogram => {
            v.picture = p.histogram.as_ref().map(|h| histogram_raw(h, slot.hist_log, slot.hist_mode, slot.colourise, slot.gain));
            if let Some(h) = &p.histogram {
                v.hist_clip = match slot.hist_mode {
                    rawgraph_scope_prep::HistogramMode::Luma => clipped_ends(&[&h.luma]),
                    rawgraph_scope_prep::HistogramMode::Stacked => {
                        [&h.r, &h.g, &h.b, &h.luma].iter().map(|c| clipped_ends(&[c.as_slice()])).fold((false, false), |a, b| (a.0 || b.0, a.1 || b.1))
                    }
                    rawgraph_scope_prep::HistogramMode::Overlay => clipped_ends(&[&h.r, &h.g, &h.b, &h.luma]),
                };
            }
        }
        Kind::Frequency => {
            if let Some(f) = &p.frequency {
                let a = &f.analysis;
                v.radial = a.radial.clone();
                v.resize_curves(1000.0, 1000.0);
                v.noise_line = a.noise[0].filter(|n| *n > 0.0).map_or(-1.0, |n| 1.0 - freq::amp_to_t(n));
                v.res_line = a.resolution.unwrap_or(-1.0);
                v.noise_text = freq::noise_text(a.noise);
                v.res_text = freq::resolution_text(a.resolution, a.width, a.height);
                v.hover = FreqHover { luma: a.radial[0].clone(), width: a.width, height: a.height };
                v.picture = f.spectrum.as_ref().and_then(Raw::from_trace);
            }
        }
    }
    v
}

pub fn rerender(slot: &Slot, prepared: &std::sync::Arc<PreparedScopes>) -> PaneView {
    let mut v = if let Some(analysis) = &prepared.analysis {
        let mut settings = prepared.settings.clone();
        settings.gain = slot.gain;
        settings.colourise = slot.colourise;
        let mut pixels = rawgraph_scope_prep::prepare(analysis, &settings);
        pixels.frequency = prepared.frequency.clone();
        pane_view(slot, &pixels)
    } else {
        pane_view(slot, prepared)
    };
    v.prepared = Some(prepared.clone());
    v
}

/// Frame of an analysis made with `panel.prepare_settings(..)`.
pub fn frame_from(panel: &Panel, prepared: &PreparedScopes) -> Frame {
    let panes = panel.visible().iter().zip(&prepared.panes).map(|(s, p)| {
        rerender(s, p)
    }).collect();
    let clipping = prepared.clipping.or_else(|| prepared.panes.iter().find_map(|p| p.clipping));
    let saturation = prepared.mean_saturation.or_else(|| prepared.panes.iter().find_map(|p| p.mean_saturation));
    Frame { panel: panel.clone(), panes, readout: readout_text(clipping, saturation), spans: readout_spans(clipping, saturation) }
}

/// Centres of the six 75 % vectorscope targets as fractions (x, y) of the scope picture.
pub fn target_positions(level: f32) -> Vec<(f32, f32)> {
    let size = VECTORSCOPE_SIZE;
    vectorscope_targets()
        .iter()
        .map(|&(_, cb, cr)| {
            let (x, y) = vectorscope_bin(cb * level, cr * level, size);
            ((x as f32 + 0.5) / size as f32, (y as f32 + 0.5) / size as f32)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::layout::Layout;
    use super::*;
    use rawgraph_scope_prep::{analyze_panes, ParadeMode};
    use rawgraph_scopes::patterns;

    fn frame(panel: &Panel, w: u32) -> Frame {
        let img = patterns::color_bars(w, 64, 0.75);
        frame_from(panel, &analyze_panes(&img, &panel.prepare_settings(panel.sample_step(2)), false))
    }

    #[test]
    fn targets_are_inside_the_picture() {
        let t = target_positions(0.75);
        assert_eq!(t.len(), 6);
        assert!(t.iter().all(|&(x, y)| (0.0..1.0).contains(&x) && (0.0..1.0).contains(&y)));
        assert!(t[0].1 < 0.5);
    }

    #[test]
    fn zoomed_target_matches_zoomed_trace_pixel() {
        let slot = Slot { vector_zoom: 1, ..Slot::new(Kind::Vectorscope) };
        let (u, v) = target_positions(0.25)[0];
        let x = (u * VECTORSCOPE_SIZE as f32) as usize;
        let y = (v * VECTORSCOPE_SIZE as f32) as usize;
        let mut rgba = vec![0; VECTORSCOPE_SIZE * VECTORSCOPE_SIZE * 4];
        rgba[(y * VECTORSCOPE_SIZE + x) * 4 + 3] = 255;
        let trace = rawgraph_scope_prep::PreparedTrace { width: VECTORSCOPE_SIZE, height: VECTORSCOPE_SIZE, rgba, edges: vec![] };
        let mut prepared = rawgraph_scope_prep::prepare(&rawgraph_scopes::ScopeSet::default(), &Default::default());
        prepared.vectorscope = Some(trace);
        let picture = pane_view(&slot, &prepared).picture.unwrap();
        let dx = ((u - 0.5) * 2.0 + 0.5) * VECTORSCOPE_SIZE as f32;
        let dy = ((v - 0.5) * 2.0 + 0.5) * VECTORSCOPE_SIZE as f32;
        assert!(dx >= 0.0 && dx < VECTORSCOPE_SIZE as f32 && dy >= 0.0 && dy < VECTORSCOPE_SIZE as f32);
        assert_eq!(picture.rgba[((dy as usize * VECTORSCOPE_SIZE + dx as usize) * 4) + 3], 255);
    }

    #[test]
    fn cached_analysis_rerenders_gain_and_colour() {
        for kind in [Kind::Waveform, Kind::Parade, Kind::Vectorscope, Kind::Histogram] {
            let mut panel = Panel { layout: Layout::Single, ..Panel::default() };
            panel.slots[0] = Slot::new(kind);
            let original = frame(&panel, 128);
            let cached = original.panes[0].prepared.as_ref().unwrap();
            let slot = Slot { gain: 0.25, ..panel.slots[0] };
            let rendered = rerender(&slot, cached);
            assert_ne!(original.panes[0].picture, rendered.picture, "{kind:?}");
            if kind != Kind::Waveform {
                let slot = Slot { colourise: false, ..panel.slots[0] };
                assert_ne!(original.panes[0].picture, rerender(&slot, cached).picture, "{kind:?}");
            }
        }
    }

    #[test]
    fn default_panel_gives_four_pictures_and_a_readout() {
        let f = frame(&Panel::default(), 256);
        assert_eq!(f.panes.len(), 4);
        assert!(f.panes.iter().all(|p| p.picture.is_some()));
        assert_eq!(f.panes[1].planes, 3);
        assert_eq!(f.panes[1].picture.as_ref().unwrap().width, 3 * rawgraph_scope_prep::PARADE_COLUMNS);
        assert!(f.readout.contains("sat"), "{}", f.readout);
    }

    #[test]
    fn yrgb_parade_has_four_planes_and_duplicates_differ() {
        let mut p = Panel { layout: Layout::SideBySide, ..Panel::default() };
        p.slots[0] = Slot { parade_mode: ParadeMode::Yrgb, ..Slot::new(Kind::Parade) };
        p.slots[1] = Slot::new(Kind::Parade);
        let f = frame(&p, 128);
        assert_eq!((f.panes[0].planes, f.panes[1].planes), (4, 3));
    }

    #[test]
    fn frequency_pane_has_curves_texts_and_optional_spectrum() {
        let mut p = Panel { layout: Layout::SideBySide, ..Panel::default() };
        p.slots[0] = Slot::new(Kind::Frequency);
        p.slots[1] = Slot { freq_2d: true, ..Slot::new(Kind::Frequency) };
        let f = frame(&p, 256);
        let (curve, two_d) = (&f.panes[0], &f.panes[1]);
        assert!(curve.curves[0].starts_with("M ") && curve.picture.is_none());
        assert!(curve.noise_text.starts_with("Noise Y "), "{}", curve.noise_text);
        assert!(curve.res_text.contains("measured at 256×64"), "{}", curve.res_text);
        assert_eq!(curve.axis_end, "100 %");
        assert!(!curve.hover.luma.is_empty());
        let s = two_d.picture.as_ref().expect("2D spectrum");
        assert_eq!(s.width, s.height);
    }

    #[test]
    fn resizing_one_pane_regenerates_only_its_curves() {
        let mut panes = [PaneView::empty(Slot::new(Kind::Frequency)), PaneView::empty(Slot::new(Kind::Frequency))];
        panes[0].radial[0] = vec![1000.0, 0.1];
        panes[1].radial[0] = vec![1000.0, 0.1];
        panes[0].resize_curves(600.0, 188.0);
        panes[1].resize_curves(200.0, 50.0);
        panes[0].resize_curves(300.0, 100.0);
        assert_eq!(panes[0].curves[0], "M 0.0 0.0 L 300.0 99.0");
        assert_eq!(panes[1].curves[0], "M 0.0 0.0 L 200.0 49.0");
    }

    #[test]
    fn empty_frame_follows_the_panel() {
        let f = empty_frame(&Panel { layout: Layout::Single, ..Panel::default() });
        assert_eq!(f.panes.len(), 1);
        assert!(f.panes[0].picture.is_none() && f.panes[0].noise_line < 0.0);
        assert_eq!(readout_text(None, None), "");
        assert!(readout_spans(None, None).is_empty());
    }

    #[test]
    fn readout_pieces_join_to_the_plain_line() {
        let stats = ClipStats { high: [1, 0, 0, 0], samples: 1000, ..Default::default() };
        let spans = readout_spans(Some(stats), Some(14.0));
        let text: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert!(text.contains("hi") && text.ends_with("sat 14 %"), "{text}");
        assert!(spans.iter().any(|s| s.tone == readout::SpanTone::Red));
        assert_eq!(readout_spans(None, Some(5.0)).iter().map(|s| s.text.as_str()).collect::<String>(), "sat 5 %");
    }
}
