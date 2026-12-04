//! Slint-free state of the scopes panel: layout, per-slot scope choice and settings, and the
//! per-pane `PrepareSettings` sent to the scope thread. Mirrors egui's `ScopePanel` (see
//! `rawgraph-scope-views/src/panel.rs`, `prepare_settings`).

use rawgraph_scope_prep::{ParadeMode, PrepareSettings, WaveformMode};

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
}

impl Layout {
    pub const ALL: [Layout; 5] = [Layout::Single, Layout::SideBySide, Layout::Grid2x2, Layout::FourStacked, Layout::Grid3x3];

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
        }
    }

    /// Number of visible slots.
    pub fn count(self) -> usize {
        let (c, r) = self.grid();
        c * r
    }
}

/// Settings of one slot; kept when the slot is hidden by a smaller layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub kind: Kind,
    pub waveform_mode: WaveformMode,
    pub parade_mode: ParadeMode,
    pub hist_log: bool,
    pub hist_stacked: bool,
    pub freq_2d: bool,
}

impl Slot {
    pub fn new(kind: Kind) -> Slot {
        Slot { kind, waveform_mode: WaveformMode::Luma, parade_mode: ParadeMode::Rgb, hist_log: false, hist_stacked: false, freq_2d: false }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub layout: Layout,
    pub slots: [Slot; MAX_SLOTS],
}

impl Default for Panel {
    fn default() -> Self {
        Panel { layout: Layout::Grid2x2, slots: std::array::from_fn(|i| Slot::new(Kind::CLASSIC[i % 4])) }
    }
}

impl Panel {
    pub fn visible(&self) -> &[Slot] {
        &self.slots[..self.layout.count()]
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
            ..Default::default()
        };
        if k == Kind::Waveform {
            s.waveform_mode = slot.waveform_mode;
            s.rgb_overlay = slot.waveform_mode == WaveformMode::Rgb;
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

    /// Pixel step the sampled picture must be made with: 1 while a frequency pane is visible.
    pub fn sample_step(&self, fast: usize) -> usize {
        self.prepare_settings(fast).effective_step()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_map_to_grids_and_counts() {
        let got: Vec<_> = Layout::ALL.iter().map(|l| (l.grid(), l.count())).collect();
        assert_eq!(got, [((1, 1), 1), ((2, 1), 2), ((2, 2), 4), ((1, 4), 4), ((3, 3), 9)]);
        assert_eq!(Layout::from_index(4), Some(Layout::Grid3x3));
        assert_eq!(Layout::from_index(5), None);
        assert_eq!(Kind::from_index(-1), None);
        assert_eq!(Kind::from_index(4), Some(Kind::Frequency));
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
        assert_eq!(p.sample_step(2), 2);
        p.slots[1].kind = Kind::Frequency;
        assert_eq!(p.sample_step(2), 1);
        // Hidden frequency slot does not.
        p.layout = Layout::Single;
        assert_eq!(p.sample_step(2), 2);
        // Only the 2D flag of a frequency slot counts; mode flags of other kinds are ignored.
        let s = Panel::pane_settings(&Slot { freq_2d: true, ..Slot::new(Kind::Waveform) }, 1, false);
        assert!(!s.frequency_2d && !s.frequency);
    }

    #[test]
    fn modes_reach_the_pane_settings() {
        let s = Panel::pane_settings(&Slot { parade_mode: ParadeMode::Yrgb, ..Slot::new(Kind::Parade) }, 3, true);
        assert!(s.parade && !s.waveform && s.parade_mode == ParadeMode::Yrgb && s.step == 3 && s.clipping);
        let f = Panel::pane_settings(&Slot { freq_2d: true, ..Slot::new(Kind::Frequency) }, 1, false);
        assert!(f.frequency && f.frequency_2d && !f.waveform);
    }
}
