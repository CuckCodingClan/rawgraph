//! Window layout state: which panels are shown and how the splitters divide the window.
//!
//! All sizes are fractions (of the window width, or of the body height between the top and the status bar), so the
//! layout scales with the window. Slint only displays the values (`MainWindow` properties) and reports toggles and
//! splitter drags; every rule lives here. The state is saved as `layout.json` in the data dir.

/// Writes `text` to a temporary file next to `path` and puts it in place in one step: a crash never leaves a
/// half-written file behind.
pub fn write_atomic(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!("{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// The panels that can be hidden from the top bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Gallery,
    Scopes,
    Metadata,
    Controls,
    /// The Timeline strip under the viewer and graph.
    Timeline,
}

impl Panel {
    /// Index used by the `toggle-panel` callback of the window (same order as the top bar buttons).
    pub fn from_index(i: i32) -> Option<Panel> {
        match i {
            0 => Some(Panel::Gallery),
            1 => Some(Panel::Scopes),
            2 => Some(Panel::Metadata),
            3 => Some(Panel::Controls),
            4 => Some(Panel::Timeline),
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
    /// Top edge of Scopes: sets the height of Scopes.
    Scopes,
    /// Top edge of Metadata (Controls|Metadata splitter): sets the max height of Metadata.
    Metadata,
    /// Top edge of the Timeline strip (fraction of body height).
    Timeline,
}

impl Split {
    pub fn from_index(i: i32) -> Option<Split> {
        match i {
            0 => Some(Split::Gallery),
            1 => Some(Split::Right),
            2 => Some(Split::Graph),
            3 => Some(Split::Scopes),
            4 => Some(Split::Metadata),
            5 => Some(Split::Timeline),
            _ => None,
        }
    }
}

/// The panel part of a layout (visibility and splitter fractions) as a workspace stores it: no window
/// settings (zoom, colour management) and no clean-feed monitor, so applying a workspace never touches those.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PanelLayout {
    pub gallery: bool,
    /// The docked Scopes panel (a Scopes window has its own entry in the workspace).
    pub scopes: bool,
    pub metadata: bool,
    pub controls: bool,
    pub gallery_frac: f32,
    pub right_frac: f32,
    pub graph_frac: f32,
    pub meta_max_frac: f32,
    pub scopes_frac: f32,
    /// The Timeline strip (default off) and its height as a fraction of the body.
    pub timeline: bool,
    pub timeline_frac: f32,
}

impl Default for PanelLayout {
    fn default() -> Self {
        LayoutState::default().panels()
    }
}

impl PanelLayout {
    /// Every fraction inside its range (a file may come from an older or edited build).
    pub fn sanitized(self) -> PanelLayout {
        let mut s = LayoutState::default();
        s.apply_panels(&self);
        s.panels()
    }
}

/// Gallery column: about 170..420 px on a 1400 px wide window.
pub const GALLERY_RANGE: (f32, f32) = (0.12, 0.30);
/// Right column (Controls, Metadata, Scopes).
pub const RIGHT_RANGE: (f32, f32) = (0.15, 0.35);
/// Node graph height as a fraction of the centre column.
pub const GRAPH_RANGE: (f32, f32) = (0.15, 0.60);
/// Timeline strip height as a fraction of the body height.
pub const TIMELINE_RANGE: (f32, f32) = (0.12, 0.50);
/// Range of a user-set max height of Metadata (fraction of the right column height).
pub const PANEL_MAX_RANGE: (f32, f32) = (0.10, 0.75);
/// Range of the user-set Scopes height (fraction of the right column height; the px minimum applies on top).
pub const SCOPES_FRAC_RANGE: (f32, f32) = (0.10, 0.85);
/// Default Scopes height (fraction of the column) until the splitter above it is dragged.
pub const SCOPES_DEFAULT: f32 = 0.38;
/// Default cap of Metadata (it hugs its content up to this and scrolls beyond).
pub const METADATA_CAP: f32 = 0.25;
/// Scopes never get less than this (px): a 2x2 grid of tiny scopes or one scope.
pub const SCOPES_MIN_PX: f32 = 96.0;
/// Controls / Metadata keep at least this (px) when Scopes grow.
pub const PANEL_MIN_PX: f32 = 48.0;

/// Heights (px) of the right column's panels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RightHeights {
    pub controls: f32,
    pub meta: f32,
    pub scopes: f32,
}

/// Distributes the right column height `body`.
/// * Scopes get `scopes_frac` of the column (> 0, set by dragging the splitter above them) or `SCOPES_DEFAULT`,
///   never less than `SCOPES_MIN_PX` and leaving `PANEL_MIN_PX` for every other visible panel.
/// * Metadata hugs its content, capped at the user max (`meta_max_frac` > 0) or `METADATA_CAP`.
/// * Controls take everything left (they scroll).
/// * Without Controls the Scopes absorb the leftover (or Metadata fills it when the Scopes height is user-set);
///   without Scopes the leftover goes to Controls (or Metadata), so the column never has a gap.
pub fn distribute(
    body: f32,
    show_scopes: bool,
    show_meta: bool,
    show_controls: bool,
    meta_content: f32,
    meta_max_frac: f32,
    scopes_frac: f32,
) -> RightHeights {
    let body = if body.is_finite() { body.max(0.0) } else { 0.0 };
    let content = |v: f32| if v.is_finite() { v.max(0.0).ceil() } else { 0.0 };
    let user_scopes = scopes_frac.is_finite() && scopes_frac > 0.0;
    let meta_cap = if meta_max_frac.is_finite() && meta_max_frac > 0.0 {
        (body * meta_max_frac.clamp(PANEL_MAX_RANGE.0, PANEL_MAX_RANGE.1)).round()
    } else {
        (body * METADATA_CAP).round()
    };
    let mut meta = if show_meta { content(meta_content).min(meta_cap) } else { 0.0 };

    let scopes_h = if show_scopes {
        let want = if user_scopes { body * scopes_frac.clamp(SCOPES_FRAC_RANGE.0, SCOPES_FRAC_RANGE.1) } else { body * SCOPES_DEFAULT };
        let others = (show_meta as u8 + show_controls as u8) as f32 * PANEL_MIN_PX;
        want.round().min(body - others).max(SCOPES_MIN_PX).min(body)
    } else {
        0.0
    };
    let remaining = body - scopes_h;
    let ctl;
    if show_controls {
        // Controls keep a minimum; Metadata gives way for it.
        meta = meta.min((remaining - PANEL_MIN_PX).max(0.0));
        ctl = remaining - meta;
    } else {
        ctl = 0.0;
        if show_meta && (!show_scopes || user_scopes) {
            meta = remaining;
        } else {
            meta = meta.min(remaining);
        }
    }
    let scopes = if show_scopes { (body - ctl - meta).max(0.0) } else { 0.0 };
    RightHeights { controls: ctl, meta, scopes }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutState {
    /// A present monitor ID means the clean feed should reopen at startup.
    pub clean_feed_monitor: Option<String>,
    pub gallery: bool,
    pub scopes: bool,
    pub metadata: bool,
    pub controls: bool,
    pub cm_enabled: bool,
    pub zoom_percent: bool,
    pub click_zoom: f32,
    pub gallery_frac: f32,
    pub right_frac: f32,
    pub graph_frac: f32,
    /// User max height of Metadata as a fraction of the right column; 0 = automatic (content, default cap).
    pub meta_max_frac: f32,
    /// User height of Scopes as a fraction of the right column; 0 = automatic (`SCOPES_DEFAULT`).
    pub scopes_frac: f32,
    pub timeline: bool,
    pub timeline_frac: f32,
}

impl Default for LayoutState {
    fn default() -> Self {
        LayoutState {
            clean_feed_monitor: None,
            gallery: true,
            scopes: true,
            metadata: true,
            controls: true,
            cm_enabled: true,
            zoom_percent: false,
            click_zoom: 2.0,
            gallery_frac: 0.17,
            right_frac: 0.22,
            graph_frac: 0.30,
            // Right column: automatic (Scopes ~38 %, Metadata hugs content, Controls the rest).
            meta_max_frac: 0.0,
            scopes_frac: 0.0,
            timeline: false,
            timeline_frac: 0.25,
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
            Panel::Timeline => self.timeline,
        }
    }

    /// The panel part of this layout.
    pub fn panels(&self) -> PanelLayout {
        PanelLayout {
            gallery: self.gallery,
            scopes: self.scopes,
            metadata: self.metadata,
            controls: self.controls,
            gallery_frac: self.gallery_frac,
            right_frac: self.right_frac,
            graph_frac: self.graph_frac,
            meta_max_frac: self.meta_max_frac,
            scopes_frac: self.scopes_frac,
            timeline: self.timeline,
            timeline_frac: self.timeline_frac,
        }
    }

    /// Takes over the panels of a workspace (clamped); zoom, colour management and clean feed stay as they are.
    pub fn apply_panels(&mut self, p: &PanelLayout) {
        self.gallery = p.gallery;
        self.scopes = p.scopes;
        self.metadata = p.metadata;
        self.controls = p.controls;
        self.gallery_frac = p.gallery_frac;
        self.right_frac = p.right_frac;
        self.graph_frac = p.graph_frac;
        self.meta_max_frac = p.meta_max_frac;
        self.scopes_frac = p.scopes_frac;
        self.timeline = p.timeline;
        self.timeline_frac = p.timeline_frac;
        self.clamp_all();
    }

    /// Shows or hides `panel`. Returns the new visibility.
    pub fn toggle(&mut self, panel: Panel) -> bool {
        let flag = match panel {
            Panel::Gallery => &mut self.gallery,
            Panel::Scopes => &mut self.scopes,
            Panel::Metadata => &mut self.metadata,
            Panel::Controls => &mut self.controls,
            Panel::Timeline => &mut self.timeline,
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
        if !matches!(self.click_zoom, 2.0 | 3.0 | 4.0) {
            self.click_zoom = 2.0;
        }
        self.gallery_frac = clamp(self.gallery_frac, GALLERY_RANGE);
        self.right_frac = clamp(self.right_frac, RIGHT_RANGE);
        self.graph_frac = clamp(self.graph_frac, GRAPH_RANGE);
        self.timeline_frac = clamp(self.timeline_frac, TIMELINE_RANGE);
        let m = self.meta_max_frac;
        self.meta_max_frac = if m.is_finite() && m > 0.0 { m.clamp(PANEL_MAX_RANGE.0, PANEL_MAX_RANGE.1) } else { 0.0 };
        self.scopes_frac = if self.scopes_frac.is_finite() && self.scopes_frac > 0.0 {
            self.scopes_frac.clamp(SCOPES_FRAC_RANGE.0, SCOPES_FRAC_RANGE.1)
        } else {
            0.0
        };
    }

    /// A dragged stacked splitter sets an absolute height `frac` (of the right column): `Scopes` is the height
    /// of the Scopes panel, `Metadata` the max height of Metadata (the Controls|Metadata splitter).
    pub fn set_panel_max(&mut self, split: Split, frac: f32) {
        if !frac.is_finite() {
            return;
        }
        match split {
            Split::Metadata => self.meta_max_frac = frac,
            Split::Scopes => self.scopes_frac = frac,
            _ => {}
        }
        self.clamp_all();
    }

    /// Flat JSON object (no serde in this crate): booleans and fractions by field name.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"gallery\":{},\"scopes\":{},\"metadata\":{},\"controls\":{},\"cm_enabled\":{},\"zoom_percent\":{},\"click_zoom\":{},\"gallery_frac\":{},\"right_frac\":{},\"graph_frac\":{},\"meta_max_frac\":{},\"scopes_frac\":{},\"timeline\":{},\"timeline_frac\":{},\"clean_feed_monitor\":{}}}\n",
            self.gallery, self.scopes, self.metadata, self.controls, self.cm_enabled, self.zoom_percent, self.click_zoom, self.gallery_frac, self.right_frac, self.graph_frac, self.meta_max_frac, self.scopes_frac, self.timeline, self.timeline_frac,
            serde_json::to_string(&self.clean_feed_monitor).expect("serializing a monitor id")
        )
    }

    /// Reads what `to_json` wrote; unknown or missing fields keep their defaults, values are clamped.
    pub fn from_json(text: &str) -> LayoutState {
        let clean_feed_monitor = serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .and_then(|v| v.get("clean_feed_monitor").and_then(|id| id.as_str()).map(str::to_owned));
        let mut s = LayoutState { clean_feed_monitor, ..LayoutState::default() };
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
                "cm_enabled" => s.cm_enabled = b.unwrap_or(s.cm_enabled),
                "zoom_percent" => s.zoom_percent = b.unwrap_or(s.zoom_percent),
                "click_zoom" => s.click_zoom = f.unwrap_or(s.click_zoom),
                "gallery_frac" => s.gallery_frac = f.unwrap_or(s.gallery_frac),
                "right_frac" => s.right_frac = f.unwrap_or(s.right_frac),
                "graph_frac" => s.graph_frac = f.unwrap_or(s.graph_frac),
                "meta_max_frac" => s.meta_max_frac = f.unwrap_or(s.meta_max_frac),
                "scopes_frac" => s.scopes_frac = f.unwrap_or(s.scopes_frac),
                "timeline" => s.timeline = b.unwrap_or(s.timeline),
                "timeline_frac" => s.timeline_frac = f.unwrap_or(s.timeline_frac),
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
        if let Err(e) = write_atomic(path, &self.to_json()) {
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
            Split::Timeline => self.timeline_frac = clamp(self.timeline_frac + delta, TIMELINE_RANGE),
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
        let before = s.clone();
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
        let before = s.clone();
        s.drag(Split::Graph, f32::NAN);
        s.drag(Split::Graph, f32::INFINITY);
        assert_eq!(s, before);
    }

    #[test]
    fn stacked_splitters_set_scopes_height_and_metadata_max() {
        let mut s = LayoutState::default();
        s.set_panel_max(Split::Metadata, 0.5);
        assert_eq!((s.meta_max_frac, s.scopes_frac), (0.5, 0.0));
        s.set_panel_max(Split::Scopes, 0.4);
        assert_eq!((s.meta_max_frac, s.scopes_frac), (0.5, 0.4));
        // Clamped, non-finite ignored, 0 = automatic again.
        s.set_panel_max(Split::Metadata, 9.0);
        assert_eq!(s.meta_max_frac, PANEL_MAX_RANGE.1);
        s.set_panel_max(Split::Scopes, 9.0);
        assert_eq!(s.scopes_frac, SCOPES_FRAC_RANGE.1);
        s.set_panel_max(Split::Scopes, f32::NAN);
        assert_eq!(s.scopes_frac, SCOPES_FRAC_RANGE.1);
        s.set_panel_max(Split::Scopes, 0.0);
        assert_eq!(s.scopes_frac, 0.0);
    }

    #[test]
    fn scopes_frac_is_restored_from_json() {
        let mut s = LayoutState::default();
        s.set_panel_max(Split::Scopes, 0.5);
        assert_eq!(LayoutState::from_json(&s.to_json()).scopes_frac, 0.5);
        assert_eq!(LayoutState::from_json("{\"scopes_frac\":NaN}").scopes_frac, 0.0);
    }

    const BODY: f32 = 800.0;

    #[test]
    fn default_split_gives_scopes_38_percent_metadata_hugs_controls_get_the_rest() {
        let h = distribute(BODY, true, true, true, 120.0, 0.0, 0.0);
        assert_eq!(h.scopes, (BODY * SCOPES_DEFAULT).round());
        assert_eq!(h.meta, 120.0);
        assert_eq!(h.controls, BODY - h.scopes - h.meta);
        // Tall Metadata content is capped at 25 %.
        let h = distribute(BODY, true, true, true, 5000.0, 0.0, 0.0);
        assert_eq!(h.meta, (BODY * METADATA_CAP).round());
        assert_eq!(h.scopes, (BODY * SCOPES_DEFAULT).round());
        assert_eq!(h.controls + h.meta + h.scopes, BODY);
    }

    #[test]
    fn user_scopes_height_and_metadata_max_are_applied() {
        let h = distribute(BODY, true, true, true, 5000.0, 0.1, 0.5);
        assert_eq!((h.scopes, h.meta, h.controls), (400.0, 80.0, 320.0));
        // Content below the user max stays at content height.
        let h = distribute(BODY, true, true, true, 50.0, 0.5, 0.5);
        assert_eq!((h.scopes, h.meta, h.controls), (400.0, 50.0, 350.0));
    }

    #[test]
    fn scopes_minimum_is_low_and_others_keep_a_floor() {
        let h = distribute(200.0, true, true, true, 5000.0, 0.0, 0.1);
        assert_eq!(h.scopes, SCOPES_MIN_PX);
        assert_eq!(h.controls + h.meta + h.scopes, 200.0);
        assert!(h.controls >= PANEL_MIN_PX);
        // A huge user height leaves the other panels their floor.
        let h = distribute(BODY, true, true, true, 5000.0, 0.0, 0.85);
        assert_eq!(h.scopes, (BODY * 0.85).round());
        assert!(h.controls >= PANEL_MIN_PX && h.meta >= 0.0);
        assert_eq!(h.controls + h.meta + h.scopes, BODY);
        // Tiny column: Scopes never exceed it, nothing overflows.
        let h = distribute(100.0, true, true, true, 5000.0, 0.0, 0.0);
        assert_eq!(h.controls + h.meta + h.scopes, 100.0);
    }

    #[test]
    fn hidden_panels_take_nothing() {
        let h = distribute(BODY, true, false, true, 120.0, 0.0, 0.0);
        assert_eq!((h.controls, h.meta, h.scopes), (BODY - 304.0, 0.0, 304.0));
        // No Controls: Scopes absorb the leftover by default, Metadata fills it when the Scopes height is user-set.
        let h = distribute(BODY, true, true, false, 120.0, 0.0, 0.0);
        assert_eq!((h.controls, h.meta, h.scopes), (0.0, 120.0, BODY - 120.0));
        let h = distribute(BODY, true, true, false, 120.0, 0.0, 0.5);
        assert_eq!((h.controls, h.meta, h.scopes), (0.0, 400.0, 400.0));
        let h = distribute(BODY, true, false, false, 120.0, 0.0, 0.0);
        assert_eq!((h.controls, h.meta, h.scopes), (0.0, 0.0, BODY));
    }

    #[test]
    fn without_scopes_the_leftover_goes_to_controls_then_metadata() {
        let h = distribute(BODY, false, true, true, 120.0, 0.0, 0.0);
        assert_eq!((h.controls, h.meta, h.scopes), (BODY - 120.0, 120.0, 0.0));
        let h = distribute(BODY, false, true, false, 120.0, 0.0, 0.0);
        assert_eq!((h.controls, h.meta, h.scopes), (0.0, BODY, 0.0));
    }

    #[test]
    fn distribute_survives_garbage() {
        let h = distribute(f32::NAN, true, true, true, -5.0, f32::NAN, f32::NAN);
        assert_eq!(h, RightHeights { controls: 0.0, meta: 0.0, scopes: 0.0 });
        let h = distribute(BODY, true, true, true, f32::NAN, f32::NAN, f32::NAN);
        assert_eq!(h.scopes, (BODY * SCOPES_DEFAULT).round());
        assert_eq!(h.meta, 0.0);
        assert_eq!(h.controls + h.meta + h.scopes, BODY);
    }

    #[test]
    fn json_round_trip() {
        let mut s = LayoutState::default();
        s.toggle(Panel::Scopes);
        s.zoom_percent = true;
        s.click_zoom = 4.0;
        s.cm_enabled = false;
        s.clean_feed_monitor = Some("monitor, \\\"one\\\"".to_owned());
        s.drag(Split::Graph, 0.1);
        s.drag(Split::Gallery, -0.02);
        assert_eq!(LayoutState::from_json(&s.to_json()), s);
        assert_eq!(LayoutState::from_json("garbage"), LayoutState::default());
        assert_eq!(LayoutState::from_json("{\"graph_frac\":9}").graph_frac, GRAPH_RANGE.1);
        assert_eq!(LayoutState::from_json("{\"click_zoom\":3}").click_zoom, 3.0);
        for value in ["1", "2.5", "99", "NaN", "null"] {
            assert_eq!(LayoutState::from_json(&format!("{{\"click_zoom\":{value}}}")).click_zoom, 2.0);
        }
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
    fn panels_round_trip_and_leave_the_other_settings_alone() {
        let mut s = LayoutState::default();
        s.toggle(Panel::Metadata);
        s.drag(Split::Graph, 0.1);
        s.zoom_percent = true;
        s.click_zoom = 3.0;
        s.clean_feed_monitor = Some("m".into());
        let panels = s.panels();
        let mut other = LayoutState { cm_enabled: false, ..LayoutState::default() };
        other.apply_panels(&panels);
        assert_eq!(other.panels(), panels);
        assert!(!other.cm_enabled && !other.zoom_percent && other.clean_feed_monitor.is_none());
        assert_eq!(PanelLayout::default(), LayoutState::default().panels());
    }

    #[test]
    fn panel_layout_is_sanitized_and_reads_old_layout_files() {
        let wild = PanelLayout { graph_frac: 9.0, gallery_frac: f32::NAN, scopes_frac: -1.0, ..PanelLayout::default() }.sanitized();
        assert_eq!(wild.graph_frac, GRAPH_RANGE.1);
        assert_eq!(wild.gallery_frac, GALLERY_RANGE.0);
        assert_eq!(wild.scopes_frac, 0.0);
        // A layout.json written before workspaces existed still loads, and its panels can be stored in a workspace.
        let old = "{\"gallery\":false,\"scopes\":true,\"metadata\":true,\"controls\":true,\"graph_frac\":0.4}";
        let l = LayoutState::from_json(old);
        assert!(!l.gallery && l.panels().graph_frac == 0.4);
        assert_eq!(serde_json::from_str::<PanelLayout>("{\"gallery\":false}").unwrap(), PanelLayout { gallery: false, ..PanelLayout::default() });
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
