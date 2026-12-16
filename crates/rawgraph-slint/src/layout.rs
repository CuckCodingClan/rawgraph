//! Window layout state: which panels are shown and how the splitters divide the window.
//!
//! All sizes are fractions (of the window width, or of the body height between the top and the status bar), so the
//! layout scales with the window. Slint only displays the values (`MainWindow` properties) and reports toggles and
//! splitter drags; every rule lives here. The state is saved as `layout.json` in the data dir.

use crate::main_window::MainWindowState;
use crate::ui_prefs::UiPrefs;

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
    /// Right edge of the left column (Metadata above Gallery; fraction of window width).
    Gallery,
    /// Left edge of the right column (fraction of window width).
    Right,
    /// Top edge of the node graph (fraction of body height).
    Graph,
    /// Top edge of Scopes: sets the height of Scopes.
    Scopes,
    /// Bottom edge of Metadata (Metadata|Gallery splitter in the left column): sets the max height of Metadata.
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
/// Right column (Controls, Scopes).
pub const RIGHT_RANGE: (f32, f32) = (0.15, 0.35);
/// Node graph height as a fraction of the centre column.
pub const GRAPH_RANGE: (f32, f32) = (0.15, 0.60);
/// Timeline strip height as a fraction of the body height.
pub const TIMELINE_RANGE: (f32, f32) = (0.12, 0.50);
/// Range of a user-set max height of Metadata (fraction of the left column height).
pub const PANEL_MAX_RANGE: (f32, f32) = (0.10, 0.75);
/// Range of the user-set Scopes height (fraction of the right column height; the px minimum applies on top).
pub const SCOPES_FRAC_RANGE: (f32, f32) = (0.10, 0.85);
/// Default Scopes height (fraction of the column) until the splitter above it is dragged.
pub const SCOPES_DEFAULT: f32 = 0.38;
/// Default cap of Metadata (it hugs its content up to this and scrolls beyond).
pub const METADATA_CAP: f32 = 0.25;
/// Scopes never get less than this (px): a 2x2 grid of tiny scopes or one scope.
pub const SCOPES_MIN_PX: f32 = 96.0;
/// Controls (when Scopes grow) and the Gallery (when Metadata grows) keep at least this (px).
pub const PANEL_MIN_PX: f32 = 48.0;

/// Heights (px) of the right column's panels (Controls on top, Scopes docked at the bottom).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RightHeights {
    pub controls: f32,
    pub scopes: f32,
}

/// Distributes the right column height `body` between Controls and Scopes.
/// * Scopes get `scopes_frac` of the column (> 0, set by dragging the splitter above them) or `SCOPES_DEFAULT`,
///   never less than `SCOPES_MIN_PX` and leaving `PANEL_MIN_PX` for Controls when both are visible.
/// * Controls take everything left (they scroll).
/// * Without Controls the Scopes take the whole column; without Scopes Controls do, so there is never a gap.
pub fn distribute(body: f32, show_scopes: bool, show_controls: bool, scopes_frac: f32) -> RightHeights {
    let body = if body.is_finite() { body.max(0.0) } else { 0.0 };
    let user_scopes = scopes_frac.is_finite() && scopes_frac > 0.0;
    let scopes = if !show_scopes {
        0.0
    } else if !show_controls {
        body
    } else {
        let want = if user_scopes { body * scopes_frac.clamp(SCOPES_FRAC_RANGE.0, SCOPES_FRAC_RANGE.1) } else { body * SCOPES_DEFAULT };
        want.round().min(body - PANEL_MIN_PX).max(SCOPES_MIN_PX).min(body)
    };
    let controls = if show_controls { body - scopes } else { 0.0 };
    RightHeights { controls, scopes }
}

/// Heights (px) of the left column's panels (Metadata on top, Gallery below).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LeftHeights {
    pub meta: f32,
    pub gallery: f32,
}

/// Splits the left column height `body` between Metadata (top) and the Gallery.
/// * Metadata has a fixed height: the splitter position (`meta_max_frac` > 0, set by dragging the splitter under
///   it) or `METADATA_CAP`. It does not follow its content, so stepping through images with more or fewer fields
///   never moves the Gallery (#99); a longer list scrolls inside the panel. The Gallery keeps at least `PANEL_MIN_PX`.
/// * `meta_content` is kept for the caller's signature but no longer sizes the panel.
/// * The Gallery takes everything left. A panel that is alone takes the whole column.
pub fn split_left(body: f32, show_gallery: bool, show_meta: bool, _meta_content: f32, meta_max_frac: f32) -> LeftHeights {
    let body = if body.is_finite() { body.max(0.0) } else { 0.0 };
    if !show_meta {
        return LeftHeights { meta: 0.0, gallery: if show_gallery { body } else { 0.0 } };
    }
    if !show_gallery {
        return LeftHeights { meta: body, gallery: 0.0 };
    }
    let height = if meta_max_frac.is_finite() && meta_max_frac > 0.0 {
        (body * meta_max_frac.clamp(PANEL_MAX_RANGE.0, PANEL_MAX_RANGE.1)).round()
    } else {
        (body * METADATA_CAP).round()
    };
    let meta = height.min((body - PANEL_MIN_PX).max(0.0));
    LeftHeights { meta, gallery: body - meta }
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
    /// User max height of Metadata as a fraction of the LEFT column (it used to be the right column; old saved
    /// values are simply reinterpreted, the JSON field name is unchanged); 0 = automatic (content, default cap).
    pub meta_max_frac: f32,
    /// User height of Scopes as a fraction of the right column; 0 = automatic (`SCOPES_DEFAULT`).
    pub scopes_frac: f32,
    pub timeline: bool,
    pub timeline_frac: f32,
    /// How the main window was left (state, display, normal rectangle); `None` until it was saved once, which
    /// is also what a `layout.json` from before this field holds (src/main_window.rs).
    pub main_window: Option<MainWindowState>,
    /// Timeline, gallery and Metadata panel options (src/ui_prefs.rs, #147): global, the same in every project.
    /// A file from before the entry loads the defaults.
    pub view_prefs: UiPrefs,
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
            // Right column: Scopes ~38 %, Controls the rest. Left column: Metadata hugs content, Gallery the rest.
            meta_max_frac: 0.0,
            scopes_frac: 0.0,
            timeline: false,
            timeline_frac: 0.25,
            main_window: None,
            view_prefs: UiPrefs::default(),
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
        self.scopes || self.controls
    }

    /// True when the left column has at least one panel (Gallery or Metadata; otherwise it takes no width).
    #[cfg(test)]
    pub fn left_visible(&self) -> bool {
        self.gallery || self.metadata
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

    /// A dragged stacked splitter sets an absolute height `frac`: `Scopes` is the height of the Scopes panel
    /// (fraction of the right column), `Metadata` the max height of Metadata (fraction of the left column, the
    /// Metadata|Gallery splitter).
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

    /// Flat JSON object (serde_json for the nested entries in this crate): booleans and fractions by field name.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"gallery\":{},\"scopes\":{},\"metadata\":{},\"controls\":{},\"cm_enabled\":{},\"zoom_percent\":{},\"click_zoom\":{},\"gallery_frac\":{},\"right_frac\":{},\"graph_frac\":{},\"meta_max_frac\":{},\"scopes_frac\":{},\"timeline\":{},\"timeline_frac\":{},\"clean_feed_monitor\":{},\"main_window\":{},\"view_prefs\":{}}}\n",
            self.gallery, self.scopes, self.metadata, self.controls, self.cm_enabled, self.zoom_percent, self.click_zoom, self.gallery_frac, self.right_frac, self.graph_frac, self.meta_max_frac, self.scopes_frac, self.timeline, self.timeline_frac,
            serde_json::to_string(&self.clean_feed_monitor).expect("serializing a monitor id"),
            serde_json::to_string(&self.main_window).expect("serializing the main window state"),
            serde_json::to_string(&self.view_prefs).expect("serializing the view options")
        )
    }

    /// Reads what `to_json` wrote; unknown or missing fields keep their defaults, values are clamped.
    pub fn from_json(text: &str) -> LayoutState {
        let value = serde_json::from_str::<serde_json::Value>(text).ok();
        let clean_feed_monitor = value.as_ref().and_then(|v| v.get("clean_feed_monitor").and_then(|id| id.as_str()).map(str::to_owned));
        // A missing, null or malformed entry is "never saved": the window opens maximized.
        let main_window = value.as_ref().and_then(|v| v.get("main_window")).and_then(|m| serde_json::from_value::<MainWindowState>(m.clone()).ok());
        // Missing (a file from before #147) or damaged: the defaults; each section is validated on its own.
        let view_prefs = value.as_ref().and_then(|v| v.get("view_prefs")).map(UiPrefs::from_value).unwrap_or_default();
        let mut s = LayoutState { clean_feed_monitor, main_window, view_prefs, ..LayoutState::default() };
        // The scalar fields: from the parsed JSON when it parses (any key order, nested entries are fine),
        // else the old flat scan of `key: value` pairs (cut before the nested main window entry).
        let pairs: Vec<(String, String)> = match value.as_ref().and_then(|v| v.as_object()) {
            Some(map) => map.iter().map(|(k, v)| (k.clone(), v.to_string())).collect(),
            None => {
                let flat = text.find("\"main_window\"").map_or(text, |at| &text[..at]);
                let body = flat.trim().trim_start_matches('{').trim_end_matches('}');
                body.split(',').filter_map(|pair| pair.split_once(':')).map(|(k, v)| (k.trim().trim_matches('"').to_owned(), v.trim().to_owned())).collect()
            }
        };
        for (k, v) in &pairs {
            let (k, v) = (k.as_str(), v.as_str());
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
    fn columns_vanish_with_their_last_panel() {
        let mut s = LayoutState::default();
        s.toggle(Panel::Scopes);
        assert!(s.right_visible());
        s.toggle(Panel::Controls);
        assert!(!s.right_visible());
        // Metadata lives in the left column: hiding it never touches the right column.
        s.toggle(Panel::Controls);
        s.toggle(Panel::Metadata);
        assert!(s.left_visible() && s.right_visible());
        s.toggle(Panel::Gallery);
        assert!(!s.left_visible());
        s.toggle(Panel::Metadata);
        assert!(s.left_visible());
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
    fn default_split_gives_scopes_38_percent_controls_get_the_rest() {
        let h = distribute(BODY, true, true, 0.0);
        assert_eq!(h.scopes, (BODY * SCOPES_DEFAULT).round());
        assert_eq!(h.controls, BODY - h.scopes);
    }

    #[test]
    fn user_scopes_height_is_applied() {
        let h = distribute(BODY, true, true, 0.5);
        assert_eq!((h.scopes, h.controls), (400.0, 400.0));
    }

    #[test]
    fn scopes_minimum_is_low_and_controls_keep_a_floor() {
        let h = distribute(200.0, true, true, 0.1);
        assert_eq!(h.scopes, SCOPES_MIN_PX);
        assert_eq!(h.controls + h.scopes, 200.0);
        // A huge user height leaves Controls their floor.
        let h = distribute(BODY, true, true, 0.85);
        assert_eq!(h.scopes, (BODY * 0.85).round());
        assert!(h.controls >= PANEL_MIN_PX);
        assert_eq!(h.controls + h.scopes, BODY);
        // Tiny column: nothing overflows.
        let h = distribute(100.0, true, true, 0.0);
        assert_eq!(h.controls + h.scopes, 100.0);
    }

    #[test]
    fn a_lone_right_panel_takes_the_whole_column() {
        assert_eq!(distribute(BODY, true, false, 0.0), RightHeights { controls: 0.0, scopes: BODY });
        assert_eq!(distribute(BODY, true, false, 0.5), RightHeights { controls: 0.0, scopes: BODY });
        assert_eq!(distribute(BODY, false, true, 0.5), RightHeights { controls: BODY, scopes: 0.0 });
        assert_eq!(distribute(BODY, false, false, 0.0), RightHeights { controls: 0.0, scopes: 0.0 });
    }

    #[test]
    fn distribute_survives_garbage() {
        let h = distribute(f32::NAN, true, true, f32::NAN);
        assert_eq!(h, RightHeights { controls: 0.0, scopes: 0.0 });
        let h = distribute(BODY, true, true, f32::NAN);
        assert_eq!(h.scopes, (BODY * SCOPES_DEFAULT).round());
        assert_eq!(h.controls + h.scopes, BODY);
    }

    #[test]
    fn left_metadata_has_a_fixed_height_whatever_its_content() {
        // 25 % by default and the splitter position once it was dragged, for short and long content alike (#99).
        for content in [0.0, 50.0, 120.0, 5000.0, f32::NAN] {
            let h = split_left(BODY, true, true, content, 0.0);
            assert_eq!(h.meta, (BODY * METADATA_CAP).round(), "content {content}");
            assert_eq!(h.meta + h.gallery, BODY);
            let h = split_left(BODY, true, true, content, 0.5);
            assert_eq!((h.meta, h.gallery), (400.0, 400.0), "content {content}");
        }
    }

    #[test]
    fn left_gallery_keeps_a_floor_and_a_lone_panel_takes_everything() {
        let h = split_left(100.0, true, true, 5000.0, 0.75);
        assert_eq!(h.gallery, PANEL_MIN_PX);
        assert_eq!(h.meta + h.gallery, 100.0);
        assert_eq!(split_left(BODY, true, false, 120.0, 0.0), LeftHeights { meta: 0.0, gallery: BODY });
        assert_eq!(split_left(BODY, false, true, 120.0, 0.0), LeftHeights { meta: BODY, gallery: 0.0 });
        assert_eq!(split_left(BODY, false, false, 120.0, 0.0), LeftHeights { meta: 0.0, gallery: 0.0 });
    }

    #[test]
    fn split_left_survives_garbage() {
        let h = split_left(f32::NAN, true, true, -5.0, f32::NAN);
        assert_eq!(h, LeftHeights { meta: 0.0, gallery: 0.0 });
        let h = split_left(BODY, true, true, f32::NAN, f32::NAN);
        assert_eq!((h.meta, h.gallery), ((BODY * METADATA_CAP).round(), BODY - (BODY * METADATA_CAP).round()));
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
    fn main_window_state_round_trips_and_old_files_load() {
        use crate::main_window::{MainWindowState, WindowMode};
        let window = MainWindowState { state: WindowMode::Maximized, display: Some("\\\\?\\DISPLAY#X:1,2#{guid}".into()), position: [-1200, 40], size: [1400, 860] };
        let mut s = LayoutState { main_window: Some(window), ..LayoutState::default() };
        s.drag(Split::Graph, 0.1);
        assert_eq!(LayoutState::from_json(&s.to_json()), s);
        // A file from before the field (and a null or damaged entry) has no saved window: it opens maximized.
        let old = "{\"gallery\":false,\"graph_frac\":0.4,\"clean_feed_monitor\":null}";
        let l = LayoutState::from_json(old);
        assert!(l.main_window.is_none() && !l.gallery && l.graph_frac == 0.4);
        assert!(LayoutState::from_json("{\"main_window\":null}").main_window.is_none());
        assert!(LayoutState::from_json("{\"main_window\":{\"state\":\"sideways\"}}").main_window.is_none());
        let partial = LayoutState::from_json("{\"main_window\":{\"state\":\"normal\",\"position\":[1,2],\"size\":[300,200]}}");
        assert_eq!(partial.main_window.map(|m| (m.state, m.display, m.position, m.size)), Some((WindowMode::Normal, None, [1, 2], [300, 200])));
    }

    #[test]
    fn view_prefs_round_trip_and_old_files_load_the_defaults() {
        use crate::ui_prefs::{GalleryPrefs, MetadataPrefs, TimelinePrefs, UiPrefs, ViewerPrefs};
        let prefs = UiPrefs {
            timeline: TimelinePrefs { compress: true, threshold_s: 600.0, x: "Aperture".into(), z: "Camera".into(), style: "Lanes".into(), bin: 3, y: "Ev".into(), ..TimelinePrefs::default() }.sanitized(),
            gallery: GalleryPrefs { sort: 2, descending: true, min_rating: 4, keywords: vec!["A|B".into()], best_of: true, ..GalleryPrefs::default() },
            metadata: MetadataPrefs { show_all: true, include_raw: false },
            viewer: ViewerPrefs { mask_overlay: true },
        };
        let mut s = LayoutState { view_prefs: prefs.clone(), ..LayoutState::default() };
        s.toggle(Panel::Timeline);
        let back = LayoutState::from_json(&s.to_json());
        assert_eq!(back, s);
        // The nested `timeline` section never touches the top-level Timeline panel switch.
        assert!(back.timeline && back.view_prefs.timeline.compress);
        // A layout.json from before #147 (no entry), a null and a damaged entry: the defaults (Compress gaps off).
        let old = "{\"gallery\":false,\"timeline\":true,\"graph_frac\":0.4,\"clean_feed_monitor\":null,\"main_window\":null}";
        let l = LayoutState::from_json(old);
        assert!(!l.gallery && l.timeline && l.view_prefs == UiPrefs::default() && !l.view_prefs.timeline.compress);
        assert_eq!(LayoutState::from_json("{\"view_prefs\":null}").view_prefs, UiPrefs::default());
        assert_eq!(LayoutState::from_json("{\"view_prefs\":[1,2]}").view_prefs, UiPrefs::default());
        // Applying a workspace keeps the view options.
        let mut w = s.clone();
        w.apply_panels(&PanelLayout::default());
        assert_eq!(w.view_prefs, prefs);
    }

    #[test]
    fn index_mapping() {
        assert_eq!(Panel::from_index(0), Some(Panel::Gallery));
        assert_eq!(Panel::from_index(3), Some(Panel::Controls));
        assert_eq!(Panel::from_index(4), Some(Panel::Timeline));
        assert_eq!(Panel::from_index(5), None);
        assert_eq!(Split::from_index(4), Some(Split::Metadata));
        assert_eq!(Split::from_index(5), Some(Split::Timeline));
        assert_eq!(Split::from_index(6), None);
        assert_eq!(Split::from_index(-1), None);
    }
}
