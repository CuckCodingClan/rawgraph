//! Window layout state: which panels are shown and how the splitters divide the window.
//!
//! All sizes are fractions (of the window width, or of the body height between the top and the status bar), so the
//! layout scales with the window. Slint only displays the values (`MainWindow` properties) and reports toggles and
//! splitter drags; every rule lives here. Persistence to a file is not done yet (the state lives in memory).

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
    /// Top edge of Scopes (fraction of body height).
    Scopes,
    /// Top edge of Metadata (fraction of body height).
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
pub const SCOPES_RANGE: (f32, f32) = (0.15, 0.60);
pub const METADATA_RANGE: (f32, f32) = (0.10, 0.50);
/// Scopes + Metadata together may take at most this much of the right column; Controls keeps the rest.
pub const STACK_MAX: f32 = 0.80;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutState {
    pub gallery: bool,
    pub scopes: bool,
    pub metadata: bool,
    pub controls: bool,
    pub gallery_frac: f32,
    pub right_frac: f32,
    pub graph_frac: f32,
    pub scopes_frac: f32,
    pub metadata_frac: f32,
}

impl Default for LayoutState {
    fn default() -> Self {
        LayoutState {
            gallery: true,
            scopes: true,
            metadata: true,
            controls: true,
            gallery_frac: 0.15,
            right_frac: 0.22,
            graph_frac: 0.30,
            scopes_frac: 0.34,
            metadata_frac: 0.22,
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

    /// Largest Scopes fraction right now (Metadata and the Controls minimum are respected).
    fn scopes_max(&self) -> f32 {
        let other = if self.metadata && self.controls { self.metadata_frac } else { 0.0 };
        (STACK_MAX - other).clamp(SCOPES_RANGE.0, SCOPES_RANGE.1)
    }

    fn metadata_max(&self) -> f32 {
        let other = if self.scopes && self.controls { self.scopes_frac } else { 0.0 };
        (STACK_MAX - other).clamp(METADATA_RANGE.0, METADATA_RANGE.1)
    }

    /// Brings every fraction back into its allowed range.
    pub fn clamp_all(&mut self) {
        self.gallery_frac = clamp(self.gallery_frac, GALLERY_RANGE);
        self.right_frac = clamp(self.right_frac, RIGHT_RANGE);
        self.graph_frac = clamp(self.graph_frac, GRAPH_RANGE);
        self.scopes_frac = clamp(self.scopes_frac, (SCOPES_RANGE.0, self.scopes_max()));
        self.metadata_frac = clamp(self.metadata_frac, (METADATA_RANGE.0, self.metadata_max()));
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
            Split::Scopes => self.scopes_frac = clamp(self.scopes_frac + delta, (SCOPES_RANGE.0, self.scopes_max())),
            Split::Metadata => self.metadata_frac = clamp(self.metadata_frac + delta, (METADATA_RANGE.0, self.metadata_max())),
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
    fn scopes_and_metadata_leave_room_for_controls() {
        let mut s = LayoutState::default();
        s.drag(Split::Scopes, 5.0);
        s.drag(Split::Metadata, 5.0);
        assert!(s.scopes_frac + s.metadata_frac <= STACK_MAX + 1e-6);
        assert!(s.metadata_frac >= METADATA_RANGE.0);
        s.drag(Split::Scopes, 5.0);
        assert!(s.scopes_frac + s.metadata_frac <= STACK_MAX + 1e-6);
    }

    #[test]
    fn without_controls_the_stack_limit_is_gone() {
        let mut s = LayoutState::default();
        s.toggle(Panel::Controls);
        s.drag(Split::Scopes, 5.0);
        assert_eq!(s.scopes_frac, SCOPES_RANGE.1);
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
