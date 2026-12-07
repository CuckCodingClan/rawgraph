//! Compare view (egui `compare.rs`): a reference picture next to the current one, as a split with a draggable
//! divider or side by side, sharing the viewer's zoom and pan (`ui/viewer.slint` draws both from one rectangle).
//!
//! The reference is a rendered still: the `slint::Image` the viewer showed when "Set as reference" ran (a CPU
//! frame or a GPU texture clone; no copy, no second render pipeline). A live second request key (reference
//! re-rendered at the viewer's size, following edits) can come later; `Renderer::request` is untouched here.

use std::cell::RefCell;

use rawgraph_core::ImageId;
use slint::{ComponentHandle, Image};

use crate::{Ctx, MainWindow};

/// How the two pictures are laid out. The numbers are what `Viewer.compare-mode` takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Off,
    Split,
    Side,
}

impl Mode {
    pub fn code(self) -> i32 {
        match self {
            Mode::Off => 0,
            Mode::Split => 1,
            Mode::Side => 2,
        }
    }
}

/// Pure state: the mode and which image is the reference.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub mode: Mode,
    pub reference: Option<(ImageId, String)>,
}

impl State {
    pub fn active(&self) -> bool {
        self.mode != Mode::Off
    }
    /// The C key / toolbar: Off -> Split -> Side by side -> Off.
    pub fn cycle(&mut self) {
        self.mode = match self.mode {
            Mode::Off => Mode::Split,
            Mode::Split => Mode::Side,
            Mode::Side => Mode::Off,
        };
    }
    /// A menu entry for one layout: choosing the active one again leaves compare.
    pub fn choose(&mut self, mode: Mode) {
        self.mode = if self.mode == mode { Mode::Off } else { mode };
    }
    /// Esc. Returns whether it was handled (compare was on).
    pub fn leave(&mut self) -> bool {
        let was = self.active();
        self.mode = Mode::Off;
        was
    }
    pub fn set_reference(&mut self, id: ImageId, label: String) {
        self.reference = Some((id, label));
    }
    /// A new project: no reference, compare off.
    pub fn forget(&mut self) {
        *self = Self::default();
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// Pushes the state to the window.
fn show(ui: &MainWindow) {
    let (mode, label) = with(|s| (s.mode, s.reference.as_ref().map(|r| r.1.clone()).unwrap_or_default()));
    ui.set_compare_mode(mode.code());
    ui.set_ref_label(label.into());
    crate::workspaces::mirror_viewer_now();
}

/// View > Compare (cycles the layouts, key C).
pub fn cycle(ui: &MainWindow) {
    with(State::cycle);
    show(ui);
}

/// View > Compare side by side / split.
pub fn choose(ui: &MainWindow, mode: Mode) {
    with(|s| s.choose(mode));
    show(ui);
}

/// Esc.
pub fn leave(ui: &MainWindow) {
    with(|s| {
        s.leave();
    });
    show(ui);
}

/// A project was opened or closed: its reference picture belongs to the old project.
pub fn forget(ui: &MainWindow) {
    with(State::forget);
    ui.set_ref_photo(Image::default());
    show(ui);
}

/// "Set as reference" for the viewed image: keeps the picture on screen now.
pub fn set_reference_viewed(ui: &MainWindow, c: &Ctx) {
    let Some(id) = c.app.image else {
        return ui.set_status("Select an image first".into());
    };
    let photo = ui.get_photo();
    if photo.size().width == 0 {
        return ui.set_status("The image is still loading: try again in a moment".into());
    }
    apply_reference(ui, c, id, photo);
}

/// "Set as reference" from a gallery tile: the viewed picture when the tile is the viewed image, else the tile's thumbnail
/// (the full picture is only rendered for the viewed image).
pub fn set_reference_tile(ui: &MainWindow, c: &Ctx, id: ImageId) {
    use slint::Model;
    if c.app.image == Some(id) {
        return set_reference_viewed(ui, c);
    }
    let thumb = c.rows.iter().position(|r| *r == id).and_then(|row| ui.get_gallery().row_data(row)).filter(|i| i.has_thumb).map(|i| i.thumb);
    match thumb {
        Some(photo) => apply_reference(ui, c, id, photo),
        None => ui.set_status("No picture for this image yet".into()),
    }
}

fn apply_reference(ui: &MainWindow, c: &Ctx, id: ImageId, photo: Image) {
    let label = c.app.project.as_ref().and_then(|p| p.image(id)).map_or_else(|| "image".to_owned(), |e| e.file_name().to_string());
    ui.set_ref_photo(photo);
    with(|s| s.set_reference(id, label.clone()));
    // Setting a reference is the point of comparing: show the split right away.
    with(|s| {
        if !s.active() {
            s.mode = Mode::Split;
        }
    });
    show(ui);
    ui.set_status(format!("Reference: {label}").into());
}

/// Wires the viewer's C / Esc and the compare state.
pub fn install(ui: &MainWindow) {
    ui.on_toggle_compare({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                cycle(&ui);
            }
        }
    });
    ui.on_leave_compare({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                leave(&ui);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_cycles_split_side_off() {
        let mut s = State::default();
        s.cycle();
        assert_eq!(s.mode, Mode::Split);
        s.cycle();
        assert_eq!(s.mode, Mode::Side);
        s.cycle();
        assert_eq!(s.mode, Mode::Off);
    }

    #[test]
    fn choosing_the_active_layout_leaves() {
        let mut s = State::default();
        s.choose(Mode::Side);
        assert_eq!(s.mode, Mode::Side);
        s.choose(Mode::Split);
        assert_eq!(s.mode, Mode::Split);
        s.choose(Mode::Split);
        assert_eq!(s.mode, Mode::Off);
    }

    #[test]
    fn escape_only_counts_while_comparing() {
        let mut s = State::default();
        assert!(!s.leave());
        s.cycle();
        assert!(s.leave());
        assert!(!s.active());
    }

    #[test]
    fn reference_survives_leaving_but_not_forget() {
        let mut s = State::default();
        s.set_reference(ImageId(7), "a.cr3".into());
        s.cycle();
        s.leave();
        assert_eq!(s.reference, Some((ImageId(7), "a.cr3".into())));
        s.forget();
        assert_eq!(s, State::default());
    }

    #[test]
    fn mode_codes_match_the_viewer() {
        assert_eq!((Mode::Off.code(), Mode::Split.code(), Mode::Side.code()), (0, 1, 2));
    }
}
