//! Slint-free state of the scopes panel: layout, per-slot scope choice and settings, and the
//! per-pane `PrepareSettings` sent to the scope thread. Mirrors egui's `ScopePanel` (see
//! `rawgraph-scope-views/src/panel.rs`, `prepare_settings`).

use rawgraph_scope_prep::{HistogramMode, ParadeMode, PrepareSettings, ScaleKind, WaveformMode};

/// Most slots any layout shows.
pub const MAX_SLOTS: usize = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Waveform,
    Parade,
    Vectorscope,
    Histogram,
    Frequency,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Waveform, Kind::Parade, Kind::Vectorscope, Kind::Histogram, Kind::Frequency];
    /// What the first four slots show by default (as egui).
    pub const CLASSIC: [Kind; 4] = [Kind::Waveform, Kind::Parade, Kind::Vectorscope, Kind::Histogram];

    pub fn index(self) -> i32 {
        self as i32
    }

    pub fn from_index(i: i32) -> Option<Kind> {
        usize::try_from(i).ok().and_then(|i| Self::ALL.get(i).copied())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Single,
    SideBySide,
    Grid2x2,
    FourStacked,
    Grid3x3,
    Row4,
    Auto,
}

impl Layout {
    pub const ALL: [Layout; 7] = [Layout::Single, Layout::SideBySide, Layout::Grid2x2, Layout::FourStacked, Layout::Grid3x3, Layout::Row4, Layout::Auto];

    pub fn index(self) -> i32 {
        self as i32
    }

    pub fn from_index(i: i32) -> Option<Layout> {
        usize::try_from(i).ok().and_then(|i| Self::ALL.get(i).copied())
    }

    /// Columns and rows of the grid; slot `i` sits at column `i % cols`, row `i / cols`.
    pub fn grid(self) -> (usize, usize) {
        match self {
            Layout::Single => (1, 1),
            Layout::SideBySide => (2, 1),
            Layout::Grid2x2 => (2, 2),
            Layout::FourStacked => (1, 4),
            Layout::Grid3x3 => (3, 3),
            Layout::Row4 => (4, 1),
            Layout::Auto => (1, 1),
        }
    }

    /// Number of visible slots.
    #[cfg(test)]
    pub fn count(self) -> usize {
        let (c, r) = self.grid();
        c * r
    }
}

/// Working resolution of the scopes (Resolve-like): every pixel, every 2nd or every 4th in x and y.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Resolution {
    Full,
    #[default]
    Half,
    Quarter,
}

impl Resolution {
    pub const ALL: [Resolution; 3] = [Resolution::Full, Resolution::Half, Resolution::Quarter];

    pub fn index(self) -> i32 {
        self as i32
    }

    pub fn from_index(i: i32) -> Option<Resolution> {
        usize::try_from(i).ok().and_then(|i| Self::ALL.get(i).copied())
    }

    /// Pixel step the scopes analyse with.
    pub fn step(self) -> usize {
        match self {
            Resolution::Full => 1,
            Resolution::Half => 2,
            Resolution::Quarter => 4,
        }
    }
}

/// Egui's Auto thresholds, evaluated against the available grid area in logical pixels.
pub fn auto_grid(w: f32, h: f32) -> (usize, usize) {
    if w >= 640.0 && h >= 440.0 { (2, 2) }
    else if w >= 800.0 && h >= 140.0 && w / h >= 2.5 { (4, 1) }
    else if h >= 600.0 && w >= 200.0 && h / w >= 2.2 { (1, 4) }
    else if w >= 400.0 && h >= 150.0 && w >= h { (2, 1) }
    else if h >= 330.0 && w >= 200.0 { (1, 2) }
    else if w >= 400.0 && h >= 150.0 { (2, 1) }
    else { (1, 1) }
}

/// Settings of one slot; kept when the slot is hidden by a smaller layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub kind: Kind,
    pub waveform_mode: WaveformMode,
    pub parade_mode: ParadeMode,
    pub hist_log: bool,
    pub hist_mode: HistogramMode,
    pub scale: ScaleKind,
    pub freq_2d: bool,
    pub vector_band: i32,
    pub vector_zoom: i32,
    pub vector_targets: bool,
    pub vector_skin: bool,
    pub colourise: bool,
    pub gain: f32,
    pub graticule: bool,
    pub hover: bool,
    pub frequency_chroma: bool,
    pub clip_markers: bool,
    pub glow: bool,
    pub lowpass: bool,
}

impl Slot {
    pub fn new(kind: Kind) -> Slot {
        Slot { kind, waveform_mode: WaveformMode::Luma, parade_mode: ParadeMode::Rgb, hist_log: false, hist_mode: HistogramMode::Overlay, scale: ScaleKind::TenBit, freq_2d: false, vector_band: 0, vector_zoom: 0, vector_targets: false, vector_skin: true, colourise: true, gain: 1.0, graticule: true, hover: true, frequency_chroma: true, clip_markers: false, glow: true, lowpass: false }
    }
}

/// Whether the cached analysis lacks data needed by the changed settings.
pub fn needs_reanalysis(old: &Slot, new: &Slot) -> bool {
    let mut a = *old;
    let mut b = *new;
    a.gain = 1.0;
    b.gain = 1.0;
    // Luma waveform colour requires per-bin colour sums collected during analysis.
    if !(old.kind == Kind::Waveform && old.waveform_mode == WaveformMode::Luma)
        && !(new.kind == Kind::Waveform && new.waveform_mode == WaveformMode::Luma) {
        a.colourise = true;
        b.colourise = true;
    }
    a.graticule = true; b.graticule = true;
    a.hover = true; b.hover = true;
    a.vector_zoom = 0; b.vector_zoom = 0;
    a.vector_targets = false; b.vector_targets = false;
    a.vector_skin = false; b.vector_skin = false;
    a.hist_log = false; b.hist_log = false;
    a.hist_mode = HistogramMode::Overlay; b.hist_mode = HistogramMode::Overlay;
    a.scale = ScaleKind::TenBit; b.scale = ScaleKind::TenBit;
    a.frequency_chroma = false; b.frequency_chroma = false;
    a.clip_markers = false; b.clip_markers = false;
    a.glow = false; b.glow = false;
    a != b
}

#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub layout: Layout,
    pub focus: Kind,
    pub readout: bool,
    /// Working resolution of every pane (panel-wide).
    pub resolution: Resolution,
    /// Resolved Auto grid, transient and not persisted.
    pub auto_grid: (usize, usize),
    pub slots: [Slot; MAX_SLOTS],
}

impl Default for Panel {
    fn default() -> Self {
        Panel { layout: Layout::Grid2x2, focus: Kind::Waveform, readout: true, resolution: Resolution::Half, auto_grid: (1, 1), slots: std::array::from_fn(|i| Slot::new(Kind::CLASSIC[i % 4])) }
    }
}

impl Panel {
    pub fn to_json(&self) -> String {
        let slots: Vec<_> = self.slots.iter().map(|s| serde_json::json!({
            "kind": s.kind.index(), "waveform": WaveformMode::ALL.iter().position(|m| *m == s.waveform_mode).unwrap_or(0),
            "parade": ([ParadeMode::Rgb, ParadeMode::Yrgb, ParadeMode::YCbCr].iter().position(|m| *m == s.parade_mode).unwrap_or(0)),
            "hist_log": s.hist_log, "hist_mode": s.hist_mode, "scale": s.scale, "freq_2d": s.freq_2d,
            "band": s.vector_band, "zoom": s.vector_zoom, "targets": s.vector_targets,
            "skin": s.vector_skin, "colourise": s.colourise, "pane_gain": s.gain,
            "graticule": s.graticule, "hover": s.hover, "frequency_chroma": s.frequency_chroma,
            "clip_markers": s.clip_markers, "glow": s.glow, "lowpass": s.lowpass
        })).collect();
        serde_json::json!({"layout": self.layout.index(), "focus": self.focus.index(), "readout": self.readout, "resolution": self.resolution.index(), "slots": slots}).to_string()
    }

    pub fn from_json(text: &str) -> Self {
        let mut panel = Self::default();
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else { return panel };
        if let Some(layout) = value["layout"].as_i64().and_then(|i| Layout::from_index(i as i32)) { panel.layout = layout; }
        if let Some(focus) = value["focus"].as_i64().and_then(|i| Kind::from_index(i as i32)) { panel.focus = focus; }
        panel.readout = value["readout"].as_bool().unwrap_or(true);
        panel.resolution = value["resolution"].as_i64().and_then(|i| Resolution::from_index(i as i32)).unwrap_or_default();
        if let Some(slots) = value["slots"].as_array() {
            for (s, v) in panel.slots.iter_mut().zip(slots) {
                if let Some(kind) = v["kind"].as_i64().and_then(|i| Kind::from_index(i as i32)) { s.kind = kind; }
                if let Some(i) = v["waveform"].as_u64() { s.waveform_mode = WaveformMode::ALL.get(i as usize).copied().unwrap_or_default(); }
                if let Some(i) = v["parade"].as_u64() { s.parade_mode = [ParadeMode::Rgb, ParadeMode::Yrgb, ParadeMode::YCbCr].get(i as usize).copied().unwrap_or_default(); }
                s.hist_log = v["hist_log"].as_bool().unwrap_or(s.hist_log);
                s.hist_mode = serde_json::from_value(v["hist_mode"].clone()).unwrap_or_else(|_| {
                    if v["hist_stacked"].as_bool().or_else(|| v["stacked"].as_bool()).unwrap_or(false) { HistogramMode::Stacked } else { HistogramMode::Overlay }
                });
                s.scale = serde_json::from_value(v["scale"].clone()).unwrap_or_default();
                s.freq_2d = v["freq_2d"].as_bool().unwrap_or(s.freq_2d);
                s.vector_band = v["band"].as_i64().unwrap_or(0).clamp(0, 3) as i32;
                s.vector_zoom = v["zoom"].as_i64().unwrap_or(0).clamp(0, 2) as i32;
                s.vector_targets = v["targets"].as_bool().unwrap_or(s.vector_targets);
                s.vector_skin = v["skin"].as_bool().unwrap_or(s.vector_skin);
                s.colourise = v["colourise"].as_bool().or_else(|| v["vector_colour"].as_bool()).or_else(|| v["colour"].as_bool()).unwrap_or(true);
                s.gain = v["pane_gain"].as_f64().map(|g| (g as f32).clamp(0.25, 4.0)).unwrap_or_else(|| {
                    v["vector_gain"].as_u64().or_else(|| v["gain"].as_u64()).and_then(|i| [0.5, 1.0, 2.0, 4.0].get(i as usize).copied()).unwrap_or(1.0)
                });
                s.graticule = v["graticule"].as_bool().unwrap_or(true);
                s.hover = v["hover"].as_bool().unwrap_or(true);
                s.frequency_chroma = v["frequency_chroma"].as_bool().unwrap_or(true);
                s.clip_markers = v["clip_markers"].as_bool().unwrap_or(false);
                s.glow = v["glow"].as_bool().unwrap_or(true);
                s.lowpass = v["lowpass"].as_bool().unwrap_or(false);
            }
        }
        panel
    }

    pub fn grid(&self) -> (usize, usize) {
        if self.layout == Layout::Auto { self.auto_grid } else { self.layout.grid() }
    }

    pub fn visible(&self) -> Vec<Slot> {
        let (cols, rows) = self.grid();
        let count = cols * rows;
        // Auto only chooses the grid from the panel shape; every tile shows the kind picked for
        // its slot, like in the fixed layouts (a forced kind made the tile selector do nothing).
        self.slots[..count].to_vec()
    }

    /// Settings of one pane (the same fields egui's `prepare_settings` sets per pane).
    pub fn pane_settings(slot: &Slot, step: usize, clipping: bool) -> PrepareSettings {
        let k = slot.kind;
        let mut s = PrepareSettings {
            waveform: k == Kind::Waveform,
            parade: k == Kind::Parade,
            vectorscope: k == Kind::Vectorscope,
            histogram: k == Kind::Histogram,
            frequency: k == Kind::Frequency,
            frequency_2d: k == Kind::Frequency && slot.freq_2d,
            step: step.max(1),
            clipping,
            colourise: slot.colourise,
            gain: slot.gain,
            // Glow is applied to the cached trace by the view, not by analysis.
            glow: false,
            lowpass: matches!(k, Kind::Waveform | Kind::Parade) && slot.lowpass,
            ..Default::default()
        };
        if k == Kind::Waveform {
            s.waveform_mode = slot.waveform_mode;
            s.rgb_overlay = slot.waveform_mode == WaveformMode::Rgb;
        }
        if k == Kind::Vectorscope {
            s.vectorscope_band = [rawgraph_scopes::LumaBand::Full, rawgraph_scopes::LumaBand::Low, rawgraph_scopes::LumaBand::Mid, rawgraph_scopes::LumaBand::High].get(slot.vector_band as usize).copied().unwrap_or_default();
        }
        if k == Kind::Parade {
            s.parade_mode = slot.parade_mode;
        }
        s
    }

    /// Request for the scope thread: one pane per visible slot. Every pane asks for the clipping
    /// statistics (equal requests are shared by `analyze_panes`; the readout takes the first).
    pub fn prepare_settings(&self, step: usize) -> PrepareSettings {
        let panes: Vec<PrepareSettings> = self.visible().iter().map(|s| Self::pane_settings(s, step, true)).collect();
        PrepareSettings {
            frequency: panes.iter().any(|p| p.frequency),
            frequency_2d: panes.iter().any(|p| p.frequency_2d),
            step: step.max(1),
            panes,
            ..Default::default()
        }
    }

    /// Working resolution step: what the non-frequency panes analyse with, at rest and while
    /// dragging.
    pub fn step(&self) -> usize {
        self.resolution.step()
    }

    /// A visible slot shows the frequency scope.
    pub fn frequency_visible(&self) -> bool {
        self.visible().iter().any(|s| s.kind == Kind::Frequency)
    }

    /// Pixel step the picture is read back with: 1 for Full or while a frequency pane is visible
    /// (it measures the real picture), else the working resolution. Other panes still analyse at
    /// [`Panel::step`] (see `rawgraph_scope_prep::analyze_panes_at`).
    pub fn sample_step(&self) -> usize {
        if self.frequency_visible() { 1 } else { self.step() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_vector_settings_migrate() {
        let panel = Panel::from_json(r#"{"slots":[{"vector_gain":2,"vector_colour":false}]}"#);
        assert_eq!(panel.slots[0].gain, 2.0);
        assert!(!panel.slots[0].colourise);
    }

    #[test]
    fn layouts_map_to_grids_and_counts() {
        let got: Vec<_> = Layout::ALL.iter().map(|l| (l.grid(), l.count())).collect();
        assert_eq!(got, [((1, 1), 1), ((2, 1), 2), ((2, 2), 4), ((1, 4), 4), ((3, 3), 9), ((4, 1), 4), ((1, 1), 1)]);
        assert_eq!(Layout::from_index(4), Some(Layout::Grid3x3));
        assert_eq!(Layout::from_index(5), Some(Layout::Row4));
        assert_eq!(Layout::from_index(6), Some(Layout::Auto));
        assert_eq!(Layout::from_index(7), None);
        assert_eq!(Kind::from_index(-1), None);
        assert_eq!(Kind::from_index(4), Some(Kind::Frequency));
    }

    #[test]
    fn auto_shapes_grid_and_keeps_chosen_kinds() {
        let cases = [((260.0, 200.0), (1, 1)), ((520.0, 380.0), (2, 1)),
            ((300.0, 400.0), (1, 2)), ((900.0, 300.0), (4, 1)),
            ((300.0, 900.0), (1, 4)), ((1200.0, 800.0), (2, 2))];
        let mut p = Panel { layout: Layout::Auto, readout: false, ..Panel::default() };
        assert_eq!(Panel::from_json(&p.to_json()), p);
        for ((w, h), grid) in cases {
            p.auto_grid = auto_grid(w, h);
            assert_eq!(p.grid(), grid);
            let kinds: Vec<_> = p.visible().iter().map(|s| s.kind).collect();
            assert_eq!(kinds, Kind::CLASSIC[..kinds.len()], "defaults: the classic four in order");
        }
        // The user picks a kind for a tile in Auto: the tile shows it.
        p.auto_grid = (2, 1);
        p.slots[1].kind = Kind::Frequency;
        p.slots[0].kind = Kind::Histogram;
        assert_eq!(p.visible().iter().map(|s| s.kind).collect::<Vec<_>>(), vec![Kind::Histogram, Kind::Frequency]);
        assert!(Panel::from_json("{}").readout);
    }

    #[test]
    fn layout_gives_one_pane_per_visible_slot() {
        let mut p = Panel::default();
        for (l, n) in [(Layout::Single, 1), (Layout::SideBySide, 2), (Layout::Grid2x2, 4), (Layout::Grid3x3, 9)] {
            p.layout = l;
            assert_eq!(p.prepare_settings(2).panes.len(), n);
        }
        // Default: the classic four, repeated in the 3x3 grid; one pane per kind.
        let panes = p.prepare_settings(2).panes;
        assert!(panes[0].waveform && panes[1].parade && panes[2].vectorscope && panes[3].histogram);
        assert!(panes[4].waveform && !panes[4].parade);
        assert!(panes.iter().all(|s| !s.frequency));
    }

    #[test]
    fn hidden_slots_keep_their_settings() {
        let mut p = Panel { layout: Layout::Grid3x3, ..Panel::default() };
        p.slots[7].kind = Kind::Frequency;
        p.slots[7].freq_2d = true;
        p.slots[5].parade_mode = ParadeMode::YCbCr;
        p.layout = Layout::Single;
        assert_eq!(p.prepare_settings(2).panes.len(), 1);
        assert!(!p.prepare_settings(2).wants_frequency());
        p.layout = Layout::Grid3x3;
        assert_eq!(p.slots[7].kind, Kind::Frequency);
        assert!(p.slots[7].freq_2d);
        assert_eq!(p.slots[5].parade_mode, ParadeMode::YCbCr);
        assert!(p.prepare_settings(2).panes[7].frequency_2d);
    }

    #[test]
    fn duplicate_kinds_have_independent_modes() {
        let mut p = Panel { layout: Layout::SideBySide, ..Panel::default() };
        p.slots[0] = Slot { waveform_mode: WaveformMode::Rgb, ..Slot::new(Kind::Waveform) };
        p.slots[1] = Slot { waveform_mode: WaveformMode::Red, ..Slot::new(Kind::Waveform) };
        let panes = p.prepare_settings(1).panes;
        assert!(panes[0].rgb_overlay && panes[0].waveform_mode == WaveformMode::Rgb);
        assert!(!panes[1].rgb_overlay && panes[1].waveform_mode == WaveformMode::Red);
    }

    #[test]
    fn frequency_forces_every_pixel() {
        let mut p = Panel::default();
        assert_eq!(p.resolution, Resolution::Half);
        assert_eq!(p.sample_step(), 2);
        p.slots[1].kind = Kind::Frequency;
        assert_eq!(p.sample_step(), 1, "Half + frequency");
        assert_eq!(p.step(), 2, "the working resolution does not change");
        p.resolution = Resolution::Quarter;
        assert_eq!((p.sample_step(), p.step()), (1, 4), "Quarter + frequency");
        // Hidden frequency slot does not.
        p.layout = Layout::Single;
        assert_eq!(p.sample_step(), 4);
        p.resolution = Resolution::Full;
        assert_eq!(p.sample_step(), 1, "Full");
        p.resolution = Resolution::Half;
        assert_eq!(p.sample_step(), 2);
        // Only the 2D flag of a frequency slot counts; mode flags of other kinds are ignored.
        let s = Panel::pane_settings(&Slot { freq_2d: true, ..Slot::new(Kind::Waveform) }, 1, false);
        assert!(!s.frequency_2d && !s.frequency);
    }

    #[test]
    fn resolution_round_trips_and_old_json_means_half() {
        for r in Resolution::ALL {
            let panel = Panel { resolution: r, ..Panel::default() };
            assert_eq!(Panel::from_json(&panel.to_json()).resolution, r);
        }
        assert_eq!(Panel::from_json(r#"{"layout":2,"readout":true,"slots":[]}"#).resolution, Resolution::Half);
        assert_eq!(Panel::from_json("{}").resolution, Resolution::Half);
        assert_eq!(Panel::from_json(r#"{"resolution":9}"#).resolution, Resolution::Half);
        assert_eq!([Resolution::Full.step(), Resolution::Half.step(), Resolution::Quarter.step()], [1, 2, 4]);
    }

    #[test]
    fn row_four_persists_and_exposes_four_slots() {
        let panel = Panel { layout: Layout::Row4, ..Panel::default() };
        let restored = Panel::from_json(&panel.to_json());
        assert_eq!(restored, panel);
        assert_eq!(restored.layout.grid(), (4, 1));
        assert_eq!(restored.prepare_settings(1).panes.len(), 4);
    }

    #[test]
    fn settings_round_trip_hidden_vectorscope_slot() {
        let mut panel = Panel::default();
        panel.slots[8] = Slot { vector_band: 3, vector_zoom: 2, vector_targets: true, vector_skin: false, colourise: false, gain: 2.75, ..Slot::new(Kind::Vectorscope) };
        assert_eq!(Panel::from_json(&panel.to_json()), panel);
        assert_eq!(Panel::pane_settings(&panel.slots[8], 1, true).vectorscope_band, rawgraph_scopes::LumaBand::High);
    }

    #[test]
    fn gain_never_requires_reanalysis() {
        for kind in Kind::ALL {
            let old = Slot::new(kind);
            let new = Slot { gain: 3.25, ..old };
            assert!(!needs_reanalysis(&old, &new));
        }
    }

    #[test]
    fn glow_and_lowpass_round_trip_and_reach_requests() {
        let mut panel = Panel::default();
        panel.slots[0].glow = false;
        panel.slots[0].lowpass = true;
        panel.slots[8] = Slot { glow: false, lowpass: true, ..Slot::new(Kind::Parade) };
        let restored = Panel::from_json(&panel.to_json());
        assert_eq!(restored, panel);
        for slot in [&restored.slots[0], &restored.slots[8]] {
            let settings = Panel::pane_settings(slot, 1, true);
            assert!(settings.lowpass && settings.request().lowpass);
            assert!(!settings.glow);
        }
        let old = Panel::from_json(r#"{"slots":[{}]}"#);
        assert!(old.slots[0].glow && !old.slots[0].lowpass);
    }

    #[test]
    fn settings_round_trip_scale_and_histogram_modes_and_migrate_stacked() {
        let mut panel = Panel::default();
        panel.slots[0].scale = ScaleKind::Percent;
        panel.slots[8].hist_mode = HistogramMode::Luma;
        panel.slots[8].scale = ScaleKind::Percent;
        assert_eq!(Panel::from_json(&panel.to_json()), panel);
        for key in ["hist_stacked", "stacked"] {
            let json = format!("{{\"slots\":[{{\"{key}\":true}}]}}");
            assert_eq!(Panel::from_json(&json).slots[0].hist_mode, HistogramMode::Stacked);
        }
        assert_eq!(Panel::from_json("{}").slots[0].scale, ScaleKind::TenBit);
    }

    #[test]
    fn modes_reach_the_pane_settings() {
        let s = Panel::pane_settings(&Slot { parade_mode: ParadeMode::Yrgb, ..Slot::new(Kind::Parade) }, 3, true);
        assert!(s.parade && !s.waveform && s.parade_mode == ParadeMode::Yrgb && s.step == 3 && s.clipping);
        let f = Panel::pane_settings(&Slot { freq_2d: true, ..Slot::new(Kind::Frequency) }, 1, false);
        assert!(f.frequency && f.frequency_2d && !f.waveform);
    }
}
