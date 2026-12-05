//! Window layout state: which panels are shown and how the splitters divide the window.
//!
//! All sizes are fractions (of the window width, or of the body height between the top and the status bar), so the
//! layout scales with the window. Slint only displays the values (`MainWindow` properties) and reports toggles and
//! splitter drags; every rule lives here. The state is saved as `layout.json` in the data dir.

/// The panels that can be hidden from the top bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Gallery,
    Scopes,
    Metadata,
    Controls,
}

impl Panel {
    /// Index used by the `toggle-panel` callback of the window (same order as the top bar buttons).
    pub fn from_index(i: i32) -> Option<Panel> {
        match i {
            0 => Some(Panel::Gallery),
            1 => Some(Panel::Scopes),
            2 => Some(Panel::Metadata),
            3 => Some(Panel::Controls),
            _ => None,
        }
    }
}

/// The splitters. The `drag-split` callback of the window uses these indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    /// Right edge of the Gallery column (fraction of window width).
    Gallery,
    /// Left edge of the right column (fraction of window width).
    Right,
    /// Top edge of the node graph (fraction of body height).
    Graph,
    /// Top edge of Scopes: sets the max height of the panel above it (Metadata, else Controls).
    Scopes,
    /// Top edge of Metadata: sets the max height of Controls.
    Metadata,
}

impl Split {
    pub fn from_index(i: i32) -> Option<Split> {
        match i {
            0 => Some(Split::Gallery),
            1 => Some(Split::Right),
            2 => Some(Split::Graph),
            3 => Some(Split::Scopes),
            4 => Some(Split::Metadata),
            _ => None,
        }
    }
}

/// Gallery column: about 170..420 px on a 1400 px wide window.
pub const GALLERY_RANGE: (f32, f32) = (0.12, 0.30);
/// Right column (Controls, Metadata, Scopes).
pub const RIGHT_RANGE: (f32, f32) = (0.15, 0.35);
/// Node graph height as a fraction of the centre column.
pub const GRAPH_RANGE: (f32, f32) = (0.15, 0.60);
/// Range of a user-set max height of Controls / Metadata (fraction of the right column height).
pub const PANEL_MAX_RANGE: (f32, f32) = (0.10, 0.75);
/// Default cap of Controls (no splitter dragged yet): it scrolls beyond this.
pub const CONTROLS_CAP: f32 = 0.45;
/// Default cap of Metadata.
pub const METADATA_CAP: f32 = 0.30;
/// Scopes never get less than this (px) while the other panels can still shrink.
pub const SCOPES_MIN_PX: f32 = 140.0;
/// Controls / Metadata are not squeezed below this (px) to make room for Scopes.
pub const PANEL_MIN_PX: f32 = 48.0;

/// Heights (px) of the right column's panels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RightHeights {
    pub controls: f32,
    pub meta: f32,
    pub scopes: f32,
}

/// Distributes the right column height `body`. Controls and Metadata take their content height, capped at the
/// user max (`*_max_frac` > 0, set by dragging a splitter) or the default cap; Scopes get all the rest, but
/// keep at least `SCOPES_MIN_PX` (the other panels shrink for it). Without Scopes the leftover goes to
/// Controls (or Metadata when Controls are hidden), so the column has no gap.
#[allow(clippy::too_many_arguments)]
pub fn distribute(
    body: f32,
    show_scopes: bool,
    show_meta: bool,
    show_controls: bool,
    controls_content: f32,
    meta_content: f32,
    controls_max_frac: f32,
    meta_max_frac: f32,
) -> RightHeights {
    let body = if body.is_finite() { body.max(0.0) } else { 0.0 };
    let cap = |frac: f32, default: f32| {
        let f = if frac.is_finite() && frac > 0.0 { frac.clamp(PANEL_MAX_RANGE.0, PANEL_MAX_RANGE.1) } else { default };
        (body * f).round()
    };
    let content = |v: f32| if v.is_finite() { v.max(0.0).ceil() } else { 0.0 };
    let mut ctl = if show_controls { content(controls_content).min(cap(controls_max_frac, CONTROLS_CAP)) } else { 0.0 };
    let mut meta = if show_meta { content(meta_content).min(cap(meta_max_frac, METADATA_CAP)) } else { 0.0 };
    if show_scopes {
        // Make room for Scopes: shrink Controls first, then Metadata, down to PANEL_MIN_PX.
        let avail = (body - SCOPES_MIN_PX.min(body)).max(0.0);
        let mut excess = ctl + meta - avail;
        if excess > 0.0 {
            let give = (ctl - PANEL_MIN_PX).max(0.0).min(excess);
            ctl -= give;
            excess -= give;
            let give = (meta - PANEL_MIN_PX).max(0.0).min(excess);
            meta -= give;
            excess -= give;
            // Still too much (tiny window): squeeze below the minimum rather than overflow.
            if excess > 0.0 {
                let give = ctl.min(excess);
                ctl -= give;
                excess -= give;
                meta = (meta - excess).max(0.0);
            }
        }
        RightHeights { controls: ctl, meta, scopes: (body - ctl - meta).max(0.0) }
    } else {
        if show_controls {
            ctl = (body - meta).max(0.0);
        } else if show_meta {
            meta = body;
        }
        RightHeights { controls: ctl, meta, scopes: 0.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutState {
    pub gallery: bool,
    pub scopes: bool,
    pub metadata: bool,
    pub controls: bool,
    pub gallery_frac: f32,
    pub right_frac: f32,
    pub graph_frac: f32,
    /// User max height of Controls as a fraction of the right column; 0 = automatic (content, default cap).
    pub controls_max_frac: f32,
    /// Same for Metadata.
    pub meta_max_frac: f32,
}

impl Default for LayoutState {
    fn default() -> Self {
        LayoutState {
            gallery: true,
            scopes: true,
            metadata: true,
            controls: true,
            gallery_frac: 0.17,
            right_frac: 0.22,
            graph_frac: 0.30,
            // Right column: Controls and Metadata take their content, Scopes the rest.
            controls_max_frac: 0.0,
            meta_max_frac: 0.0,
        }
    }
}

fn clamp(v: f32, (lo, hi): (f32, f32)) -> f32 {
    if v.is_nan() {
        lo
    } else {
        v.clamp(lo, hi.max(lo))
    }
}

impl LayoutState {
    #[cfg(test)]
    pub fn is_visible(&self, panel: Panel) -> bool {
        match panel {
            Panel::Gallery => self.gallery,
            Panel::Scopes => self.scopes,
            Panel::Metadata => self.metadata,
            Panel::Controls => self.controls,
        }
    }

    /// Shows or hides `panel`. Returns the new visibility.
    pub fn toggle(&mut self, panel: Panel) -> bool {
        let flag = match panel {
            Panel::Gallery => &mut self.gallery,
            Panel::Scopes => &mut self.scopes,
            Panel::Metadata => &mut self.metadata,
            Panel::Controls => &mut self.controls,
        };
        *flag = !*flag;
        let shown = *flag;
        self.clamp_all();
        shown
    }

    /// True when the right column has at least one panel (otherwise it takes no width).
    #[cfg(test)]
    pub fn right_visible(&self) -> bool {
        self.scopes || self.metadata || self.controls
    }

    /// Brings every fraction back into its allowed range (a panel max <= 0 or NaN means automatic).
    pub fn clamp_all(&mut self) {
        self.gallery_frac = clamp(self.gallery_frac, GALLERY_RANGE);
        self.right_frac = clamp(self.right_frac, RIGHT_RANGE);
        self.graph_frac = clamp(self.graph_frac, GRAPH_RANGE);
        let max = |v: f32| if v.is_finite() && v > 0.0 { v.clamp(PANEL_MAX_RANGE.0, PANEL_MAX_RANGE.1) } else { 0.0 };
        self.controls_max_frac = max(self.controls_max_frac);
        self.meta_max_frac = max(self.meta_max_frac);
    }

    /// A dragged splitter between stacked panels: the panel above it gets an explicit max height `frac` (of the
    /// right column). `Scopes` targets Metadata when shown, else Controls; `Metadata` targets Controls.
    pub fn set_panel_max(&mut self, split: Split, frac: f32) {
        if !frac.is_finite() {
            return;
        }
        match split {
            Split::Metadata => self.controls_max_frac = frac,
            Split::Scopes if self.metadata => self.meta_max_frac = frac,
            Split::Scopes => self.controls_max_frac = frac,
            _ => {}
        }
        self.clamp_all();
    }

    /// Flat JSON object (no serde in this crate): booleans and fractions by field name.
    pub fn to_json(self) -> String {
        format!(
            "{{\"gallery\":{},\"scopes\":{},\"metadata\":{},\"controls\":{},\"gallery_frac\":{},\"right_frac\":{},\"graph_frac\":{},\"controls_max_frac\":{},\"meta_max_frac\":{}}}\n",
            self.gallery, self.scopes, self.metadata, self.controls, self.gallery_frac, self.right_frac, self.graph_frac, self.controls_max_frac, self.meta_max_frac
        )
    }

    /// Reads what `to_json` wrote; unknown or missing fields keep their defaults, values are clamped.
    pub fn from_json(text: &str) -> LayoutState {
        let mut s = LayoutState::default();
        let body = text.trim().trim_start_matches('{').trim_end_matches('}');
        for pair in body.split(',') {
            let Some((k, v)) = pair.split_once(':') else { continue };
            let (k, v) = (k.trim().trim_matches('"'), v.trim());
            let b = v.parse::<bool>().ok();
            let f = v.parse::<f32>().ok();
            match k {
                "gallery" => s.gallery = b.unwrap_or(s.gallery),
                "scopes" => s.scopes = b.unwrap_or(s.scopes),
                "metadata" => s.metadata = b.unwrap_or(s.metadata),
                "controls" => s.controls = b.unwrap_or(s.controls),
                "gallery_frac" => s.gallery_frac = f.unwrap_or(s.gallery_frac),
                "right_frac" => s.right_frac = f.unwrap_or(s.right_frac),
                "graph_frac" => s.graph_frac = f.unwrap_or(s.graph_frac),
                "controls_max_frac" => s.controls_max_frac = f.unwrap_or(s.controls_max_frac),
                "meta_max_frac" => s.meta_max_frac = f.unwrap_or(s.meta_max_frac),
                _ => {}
            }
        }
        s.clamp_all();
        s
    }

    pub fn load(path: &std::path::Path) -> LayoutState {
        std::fs::read_to_string(path).map(|t| LayoutState::from_json(&t)).unwrap_or_default()
    }

    pub fn save(&self, path: &std::path::Path) {
        if let Err(e) = std::fs::write(path, self.to_json()) {
            eprintln!("layout not saved ({}): {e}", path.display());
        }
    }

    /// Moves a splitter by `delta`, already expressed as a fraction in the direction that grows the panel
    /// (the window does the sign and the division). The result is clamped.
    pub fn drag(&mut self, split: Split, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        match split {
            Split::Gallery => self.gallery_frac = clamp(self.gallery_frac + delta, GALLERY_RANGE),
            Split::Right => self.right_frac = clamp(self.right_frac + delta, RIGHT_RANGE),
            Split::Graph => self.graph_frac = clamp(self.graph_frac + delta, GRAPH_RANGE),
            // The stacked splitters set absolute maxes through `set_panel_max`.
            Split::Scopes | Split::Metadata => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_inside_all_ranges() {
        let mut s = LayoutState::default();
        let before = s;
        s.clamp_all();
        assert_eq!(s, before);
        assert!(s.is_visible(Panel::Gallery) && s.is_visible(Panel::Controls));
    }

    #[test]
    fn toggle_flips_and_reports() {
        let mut s = LayoutState::default();
        assert!(!s.toggle(Panel::Scopes));
        assert!(!s.scopes && s.metadata);
        assert!(s.toggle(Panel::Scopes));
        assert!(s.scopes);
    }

    #[test]
    fn right_column_vanishes_with_its_last_panel() {
        let mut s = LayoutState::default();
        s.toggle(Panel::Scopes);
        s.toggle(Panel::Metadata);
        assert!(s.right_visible());
        s.toggle(Panel::Controls);
        assert!(!s.right_visible());
        // The Gallery is independent.
        assert!(s.gallery);
    }

    #[test]
    fn drag_clamps_to_range() {
        let mut s = LayoutState::default();
        s.drag(Split::Gallery, 5.0);
        assert_eq!(s.gallery_frac, GALLERY_RANGE.1);
        s.drag(Split::Gallery, -5.0);
        assert_eq!(s.gallery_frac, GALLERY_RANGE.0);
        s.drag(Split::Right, -5.0);
        assert_eq!(s.right_frac, RIGHT_RANGE.0);
        s.drag(Split::Graph, 5.0);
        assert_eq!(s.graph_frac, GRAPH_RANGE.1);
    }

    #[test]
    fn drag_ignores_non_finite() {
        let mut s = LayoutState::default();
        let before = s;
        s.drag(Split::Graph, f32::NAN);
        s.drag(Split::Graph, f32::INFINITY);
        assert_eq!(s, before);
    }

    #[test]
    fn panel_max_targets_the_panel_above_the_splitter() {
        let mut s = LayoutState::default();
        s.set_panel_max(Split::Metadata, 0.5);
        assert_eq!((s.controls_max_frac, s.meta_max_frac), (0.5, 0.0));
        s.set_panel_max(Split::Scopes, 0.2);
        assert_eq!((s.controls_max_frac, s.meta_max_frac), (0.5, 0.2));
        // Without Metadata the Scopes splitter limits Controls.
        s.toggle(Panel::Metadata);
        s.set_panel_max(Split::Scopes, 0.3);
        assert_eq!(s.controls_max_frac, 0.3);
        // Clamped, non-finite ignored.
        s.set_panel_max(Split::Metadata, 9.0);
        assert_eq!(s.controls_max_frac, PANEL_MAX_RANGE.1);
        s.set_panel_max(Split::Metadata, f32::NAN);
        assert_eq!(s.controls_max_frac, PANEL_MAX_RANGE.1);
        s.set_panel_max(Split::Metadata, 0.0);
        assert_eq!(s.controls_max_frac, 0.0);
    }

    const BODY: f32 = 800.0;

    #[test]
    fn short_content_takes_content_height_and_scopes_get_the_rest() {
        let h = distribute(BODY, true, true, true, 200.0, 120.0, 0.0, 0.0);
        assert_eq!((h.controls, h.meta), (200.0, 120.0));
        assert_eq!(h.scopes, BODY - 320.0);
    }

    #[test]
    fn default_caps_limit_tall_content() {
        let h = distribute(BODY, true, true, true, 5000.0, 5000.0, 0.0, 0.0);
        assert_eq!(h.controls, (BODY * CONTROLS_CAP).round());
        assert_eq!(h.meta, (BODY * METADATA_CAP).round());
        assert_eq!(h.scopes, BODY - h.controls - h.meta);
        assert!(h.scopes >= SCOPES_MIN_PX);
    }

    #[test]
    fn user_max_replaces_the_default_cap_but_content_still_wins() {
        let h = distribute(BODY, true, true, true, 5000.0, 5000.0, 0.2, 0.1);
        assert_eq!((h.controls, h.meta), (160.0, 80.0));
        // Content below the user max stays at content height.
        let h = distribute(BODY, true, true, true, 100.0, 50.0, 0.6, 0.5);
        assert_eq!((h.controls, h.meta), (100.0, 50.0));
    }

    #[test]
    fn scopes_keep_a_minimum_by_shrinking_controls_first() {
        let h = distribute(400.0, true, true, true, 5000.0, 5000.0, 0.75, 0.75);
        assert_eq!(h.scopes, SCOPES_MIN_PX);
        assert_eq!(h.controls + h.meta + h.scopes, 400.0);
        assert!(h.controls >= PANEL_MIN_PX && h.meta >= PANEL_MIN_PX);
        // Controls gave way before Metadata.
        assert_eq!(h.controls, PANEL_MIN_PX);
        assert_eq!(h.meta, 400.0 - SCOPES_MIN_PX - PANEL_MIN_PX);
    }

    #[test]
    fn hidden_panels_take_nothing() {
        let h = distribute(BODY, true, false, true, 200.0, 120.0, 0.0, 0.0);
        assert_eq!((h.controls, h.meta, h.scopes), (200.0, 0.0, BODY - 200.0));
        let h = distribute(BODY, true, false, false, 200.0, 120.0, 0.0, 0.0);
        assert_eq!((h.controls, h.meta, h.scopes), (0.0, 0.0, BODY));
    }

    #[test]
    fn without_scopes_the_leftover_goes_to_controls_then_metadata() {
        let h = distribute(BODY, false, true, true, 200.0, 120.0, 0.0, 0.0);
        assert_eq!((h.controls, h.meta, h.scopes), (BODY - 120.0, 120.0, 0.0));
        let h = distribute(BODY, false, true, false, 200.0, 120.0, 0.0, 0.0);
        assert_eq!((h.controls, h.meta, h.scopes), (0.0, BODY, 0.0));
    }

    #[test]
    fn distribute_survives_garbage() {
        let h = distribute(f32::NAN, true, true, true, f32::NAN, -5.0, f32::NAN, 0.0);
        assert_eq!(h, RightHeights { controls: 0.0, meta: 0.0, scopes: 0.0 });
    }

    #[test]
    fn json_round_trip() {
        let mut s = LayoutState::default();
        s.toggle(Panel::Scopes);
        s.drag(Split::Graph, 0.1);
        s.drag(Split::Gallery, -0.02);
        assert_eq!(LayoutState::from_json(&s.to_json()), s);
        assert_eq!(LayoutState::from_json("garbage"), LayoutState::default());
        assert_eq!(LayoutState::from_json("{\"graph_frac\":9}").graph_frac, GRAPH_RANGE.1);
    }

    #[test]
    fn file_round_trip() {
        let dir = std::env::temp_dir().join(format!("rawgraph-layout-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("layout.json");
        let mut s = LayoutState::default();
        s.toggle(Panel::Metadata);
        s.save(&path);
        assert_eq!(LayoutState::load(&path), s);
        assert_eq!(LayoutState::load(&dir.join("missing.json")), LayoutState::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_mapping() {
        assert_eq!(Panel::from_index(0), Some(Panel::Gallery));
        assert_eq!(Panel::from_index(3), Some(Panel::Controls));
        assert_eq!(Panel::from_index(4), None);
        assert_eq!(Split::from_index(4), Some(Split::Metadata));
        assert_eq!(Split::from_index(-1), None);
    }
}
