//! Compare view: a reference picture next to the current one, as a split with a draggable
//! divider or side by side, sharing the viewer's zoom and pan (`ui/viewer.slint` draws both from one rectangle).
//!
//! The reference pane is rendered live: every viewer request (`Renderer::request` calls [`follow`]) also asks a
//! small worker of its own for the reference picture, so it follows edits, the display exposure and the view tone.
//! Each pane pins its image and its node independently ("Pin image" / "Pin node"); an unpinned dimension follows
//! the selection. "Set as reference" pins the reference image. The Current pane's pins are the viewer's pin
//! (`App::pin`). The worker renders on the CPU at the proxy size; the still the viewer showed when "Set as
//! reference" ran stays on screen until the first live frame arrives.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};

use rawgraph_core::color::DisplayProfile;
use rawgraph_core::{Graph, ImageId, NodeId};
use rawgraph_engine::{CancelToken, Evaluator};
use rawgraph_scopes::{DisplayTransform, ToneMap};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::provider::Provider;
use crate::viewer::Pin;
use crate::{Ctx, MainWindow, ViewerState};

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

/// Pure state: the mode, the reference image pin (with its file name) and the reference node pin.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub mode: Mode,
    pub reference: Option<(ImageId, String)>,
    pub ref_node: Option<NodeId>,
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
    /// The reference pane's pins.
    pub fn pin(&self) -> Pin {
        Pin { node: self.ref_node, image: self.reference.as_ref().map(|r| r.0) }
    }
    /// "Pin image" of the reference pane: pins the selected image (`label` its file name) or follows again.
    pub fn toggle_image(&mut self, selected: Option<(ImageId, String)>) {
        self.reference = if self.reference.is_some() { None } else { selected };
    }
    /// "Pin node" of the reference pane.
    pub fn toggle_node(&mut self, selected: Option<NodeId>) {
        self.ref_node = if self.ref_node.is_some() { None } else { selected };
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

/// Pushes the state to the window and renders the reference again (it may now be wanted, or another one).
fn show(ui: &MainWindow) {
    let (mode, label, pin) = with(|s| (s.mode, s.reference.as_ref().map_or_else(|| "follows the selection".to_owned(), |r| r.1.clone()), s.pin()));
    ui.set_compare_mode(mode.code());
    ui.set_ref_label(label.into());
    let vs = ui.global::<ViewerState>();
    vs.set_ref_pin_image(pin.image.is_some());
    vs.set_ref_pin_node(pin.node.is_some());
    if mode == Mode::Off {
        vs.set_ref_note(slint::SharedString::default());
    }
    crate::workspaces::mirror_viewer_now();
    crate::render::rerender();
}

/// "Pin image" / "Pin node" of the reference pane.
pub fn toggle_reference_pin(ui: &MainWindow, c: &Ctx, node: bool) {
    if node {
        with(|s| s.toggle_node(c.app.node));
    } else {
        let selected = c.app.image.map(|id| (id, file_label(c, id)));
        with(|s| s.toggle_image(selected));
    }
    show(ui);
}

fn file_label(c: &Ctx, id: ImageId) -> String {
    c.app.project.as_ref().and_then(|p| p.image(id)).map_or_else(|| "image".to_owned(), |e| e.file_name().to_string())
}

// ---- Live reference render ----

/// Everything the reference picture depends on: an equal key is not rendered again.
#[derive(Clone, PartialEq)]
struct RefKey {
    graph: Graph,
    node: NodeId,
    image: ImageId,
    exposure: f32,
    tone: ToneMap,
    profile: DisplayProfile,
    lut: u64,
    revision: u64,
}

struct RefJob {
    generation: u64,
    key: RefKey,
}

struct RefWorker {
    tx: mpsc::Sender<RefJob>,
    latest: Arc<AtomicU64>,
    last: Option<RefKey>,
}

thread_local! {
    static WORKER: RefCell<Option<RefWorker>> = const { RefCell::new(None) };
}

/// The reference target for the selection `node` / `image` (pins applied; a deleted pinned node follows again).
pub fn reference_target(state: &State, graph: &Graph, node: NodeId, image: ImageId) -> (NodeId, ImageId) {
    state.pin().target(node, image, |n| graph.node(n).is_some())
}

/// Called with every viewer request: while comparing, renders the reference pane for the same selection.
pub fn follow(provider: &Arc<Provider>, ui: &slint::Weak<MainWindow>, graph: &Graph, node: NodeId, image: ImageId) {
    let state = with(|s| s.clone());
    if !state.active() {
        return;
    }
    let (node, image) = reference_target(&state, graph, node, image);
    let key = RefKey {
        graph: graph.clone(),
        node,
        image,
        exposure: crate::render::display_exposure(),
        tone: crate::render::tone(),
        profile: crate::render::current_profile(),
        lut: rawgraph_core::lut::generation(),
        revision: rawgraph_engine::ImageProvider::revision(provider.as_ref(), image),
    };
    WORKER.with(|w| {
        let mut w = w.borrow_mut();
        let worker = w.get_or_insert_with(|| spawn(provider.clone(), ui.clone()));
        if worker.last.as_ref() == Some(&key) {
            return;
        }
        let other = worker.last.as_ref().is_none_or(|k| k.node != node || k.image != image);
        worker.last = Some(key.clone());
        let generation = worker.latest.fetch_add(1, Ordering::SeqCst) + 1;
        if other {
            if let Some(ui) = ui.upgrade() {
                ui.global::<ViewerState>().set_ref_note(crate::viewer::BADGE_RENDERING.into());
            }
        }
        let _ = worker.tx.send(RefJob { generation, key });
    });
}

/// Forget the last reference request (a new project; the next request renders again).
fn reset_worker() {
    WORKER.with(|w| {
        if let Some(w) = w.borrow_mut().as_mut() {
            w.last = None;
            w.latest.fetch_add(1, Ordering::SeqCst);
        }
    });
}

fn spawn(provider: Arc<Provider>, ui: slint::Weak<MainWindow>) -> RefWorker {
    let (tx, rx) = mpsc::channel::<RefJob>();
    let latest = Arc::new(AtomicU64::new(0));
    let wanted = latest.clone();
    let spawned = std::thread::Builder::new().name("rawgraph-compare".into()).spawn(move || {
        let mut eval = Evaluator::new();
        while let Ok(mut job) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                job = newer;
            }
            if wanted.load(Ordering::SeqCst) != job.generation {
                continue;
            }
            let k = &job.key;
            let result = eval.eval_image(&k.graph, k.node, k.image, provider.as_ref(), &CancelToken::new()).map_err(|e| e.to_string()).map(|img| {
                let (_, mut rgba) = DisplayTransform { exposure_ev: k.exposure, tone_map: k.tone }.apply_with_rgba8(&img);
                k.profile.convert_srgb8(&mut rgba);
                (img.width(), img.height(), rgba)
            });
            let viewed = k.graph.node(k.node).map_or("this", |n| n.kind.label()).to_owned();
            let (generation, gate) = (job.generation, wanted.clone());
            let _ = ui.upgrade_in_event_loop(move |ui| {
                if gate.load(Ordering::SeqCst) != generation || !with(|s| s.active()) {
                    return;
                }
                let vs = ui.global::<ViewerState>();
                match result {
                    Ok((w, h, rgba)) => {
                        ui.set_ref_photo(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h)));
                        vs.set_ref_note(slint::SharedString::default());
                    }
                    Err(e) => {
                        ui.set_ref_photo(Image::default());
                        vs.set_ref_note(crate::render::render_error_text(e, &viewed).into());
                    }
                }
                crate::workspaces::mirror_viewer_now();
            });
        }
    });
    if let Err(e) = spawned {
        eprintln!("compare: the reference render thread could not start: {e}");
    }
    RefWorker { tx, latest, last: None }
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
    reset_worker();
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
    let label = file_label(c, id);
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
    fn reference_pins_follow_the_selection_per_dimension() {
        let mut g = Graph::default();
        let a = g.add_node(rawgraph_core::NodeKind::Exposure, [0.0, 0.0]);
        let b = g.add_node(rawgraph_core::NodeKind::Contrast, [0.0, 0.0]);
        let mut s = State::default();
        assert_eq!(reference_target(&s, &g, a, ImageId(1)), (a, ImageId(1)), "unpinned: follows");
        s.set_reference(ImageId(7), "a.cr3".into());
        assert_eq!(reference_target(&s, &g, b, ImageId(2)), (b, ImageId(7)), "image pinned, node follows");
        s.toggle_node(Some(a));
        assert_eq!(reference_target(&s, &g, b, ImageId(2)), (a, ImageId(7)));
        s.toggle_image(Some((ImageId(3), "b.cr3".into())));
        assert_eq!(s.reference, None, "Pin image again unpins");
        assert_eq!(reference_target(&s, &g, b, ImageId(2)), (a, ImageId(2)));
        g.remove_node(a);
        assert_eq!(reference_target(&s, &g, b, ImageId(2)), (b, ImageId(2)), "a deleted pinned node follows again");
        s.toggle_node(Some(b));
        assert_eq!(s.ref_node, None);
        s.toggle_image(None);
        assert_eq!(s.reference, None, "no selection pins nothing");
    }

    #[test]
    fn mode_codes_match_the_viewer() {
        assert_eq!((Mode::Off.code(), Mode::Split.code(), Mode::Side.code()), (0, 1, 2));
    }
}
