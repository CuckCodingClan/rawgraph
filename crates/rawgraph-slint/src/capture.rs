//! Live Capture in the Slint app: the Controls section of a selected Live Capture node (Start /
//! Stop, source and device pickers, measured fps) and the glue between the capture threads and the
//! render worker. The runtime (backends, threads, publishing) is `rawgraph-capture`; the frames go
//! to [`Provider`] under the node's generated image id, so the ordinary evaluator shows them.
//!
//! Nothing starts by itself: only the Start button opens a device. Stop keeps the last frame as a
//! still. A UI timer (not the capture threads) notices new frames through the provider's live
//! revision and asks the render worker for the newest picture, so a slow render only ever drops
//! frames (latest wins) and no `Rc` crosses a thread.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use rawgraph_capture::{norm_point, rates_line, LiveCaptures, Mode, Notify, RateCounter, Region, Status};
use rawgraph_core::graph::Catalog;
use rawgraph_core::{Graph, ImageId, NodeId, NodeKind};
use rawgraph_engine::Evaluator;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::provider::Provider;
use crate::{CaptureState, Ctx, MainWindow};

/// Runtime state of every Live Capture node of the open project (never saved).
#[derive(Default)]
pub struct Capture {
    pub live: LiveCaptures,
    /// Live revision of the provider at the last render request.
    seen_rev: u64,
    tick: u32,
    /// Nodes (and source kind) whose devices were already searched automatically.
    auto_tried: HashSet<(NodeId, bool)>,
    /// The device id each node last started, to be re-selected after a reload.
    last_device: HashMap<NodeId, String>,
    /// Anchor (preview pixels) of the region drag in progress.
    drag_anchor: Option<[f32; 2]>,
    /// Node and thumbnail generation currently uploaded to the preview image.
    preview_key: Option<(NodeId, u64)>,
}

/// Pictures shown / scope readings applied per second, measured where they reach the UI.
fn rates() -> &'static (Mutex<RateCounter>, Mutex<RateCounter>) {
    static R: OnceLock<(Mutex<RateCounter>, Mutex<RateCounter>)> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Whether any stream runs (the rate counters only tick then).
static ANY_RUNNING: AtomicBool = AtomicBool::new(false);

/// A new picture reached the viewer (called on the UI thread by the render result handler).
pub fn note_view() {
    if ANY_RUNNING.load(Ordering::Relaxed) {
        if let Ok(mut r) = rates().0.lock() {
            r.tick(Instant::now());
        }
    }
}

/// A new scope reading reached the scope panel (called on the UI thread).
pub fn note_scopes() {
    if ANY_RUNNING.load(Ordering::Relaxed) {
        if let Ok(mut r) = rates().1.lock() {
            r.tick(Instant::now());
        }
    }
}

fn rate_pair() -> (f32, f32) {
    let now = Instant::now();
    let read = |m: &Mutex<RateCounter>| m.lock().map_or(0.0, |r| r.rate(now));
    (read(&rates().0), read(&rates().1))
}

/// Capture threads need no wake-up: the UI timer polls the provider and the node state.
fn notify() -> Notify {
    Arc::new(|| {})
}

/// The image the viewer renders for `node`: the selected photo while the node's collection
/// carries it, else the first member (for Live Capture the stable generated image). Same rule as
/// the egui app's `image_for_target`.
pub fn view_image(graph: &Graph, node: NodeId, selected: Option<ImageId>, provider: &Provider) -> Option<ImageId> {
    if let Some(image) = selected {
        if Evaluator::new().contains_output(graph, node, 0, image, provider) {
            return Some(image);
        }
    }
    let standalone = Catalog { images: &[], capture: &|_| None, memo: None };
    graph.members(node, 0, &standalone).first().copied().or(selected)
}

/// Status line of a node (what the egui section shows under the buttons).
pub fn status_text(status: &Status, bypassed: bool) -> String {
    match status {
        Status::Idle => "Stopped. Nothing is captured.".to_owned(),
        Status::Opening => "Opening device...".to_owned(),
        Status::Running if bypassed => "Bypassed: paused, no frames are read.".to_owned(),
        Status::Running => "Live".to_owned(),
        Status::Failed(e) => e.clone(),
    }
}

/// The selected node when it is a Live Capture node.
fn selected_live(c: &Ctx) -> Option<NodeId> {
    let (g, id) = (c.app.graph()?, c.app.node?);
    g.node(id).filter(|n| n.kind == NodeKind::LiveCapture).map(|n| n.id)
}

/// Fills the Live Capture section of the Controls panel (hidden for other nodes).
pub fn refresh_panel(ui: &MainWindow, c: &mut Ctx) {
    let state = ui.global::<CaptureState>();
    let Some(id) = selected_live(c) else {
        state.set_shown(false);
        return;
    };
    let bypassed = c.app.graph().and_then(|g| g.node(id)).is_some_and(|n| n.is_bypassed());
    let (view_fps, scope_fps) = rate_pair();
    let node = c.capture.live.node_mut(id);
    let was_listing = node.is_listing();
    node.poll_listing();
    if was_listing && !node.is_listing() {
        // Back on the device used before the search (else the first one the search selected).
        let prev = c.capture.last_device.get(&id);
        if let Some(i) = prev.and_then(|p| node.devices.iter().position(|d| &d.id == p)) {
            node.selected = Some(i);
        }
    }
    // Devices are detected by themselves: once per node and source kind, when none are known.
    let running_now = node.is_running() || matches!(node.status(), Status::Opening);
    if !running_now && !node.is_listing() && node.devices.is_empty() && c.capture.auto_tried.insert((id, node.mode == Mode::Monitor)) {
        node.find_devices(notify());
    }
    let status = node.status();
    let running = node.is_running() || matches!(status, Status::Opening);
    state.set_shown(true);
    state.set_mode(if node.mode == Mode::Monitor { 1 } else { 0 });
    state.set_devices(ModelRc::new(VecModel::from(node.devices.iter().map(|d| SharedString::from(d.label.as_str())).collect::<Vec<_>>())));
    state.set_device(node.selected.map_or(-1, |i| i as i32));
    state.set_running(running);
    state.set_searching(node.is_listing());
    state.set_can_start(node.device().is_some());
    state.set_status(status_text(&status, bypassed).into());
    let live = matches!(status, Status::Running) && !bypassed;
    state.set_rates(if live { rates_line(node.capture_fps(), view_fps, scope_fps).into() } else { SharedString::new() });
    state.set_error(node.error.clone().unwrap_or_default().into());

    // Region preview: the newest uncropped frame (the capture thread makes one every ~200 ms and
    // only in monitor mode); uploaded only when it is a new one.
    let thumb = if node.mode == Mode::Monitor { node.thumb() } else { None };
    match &thumb {
        Some(t) if t.width > 0 && t.height > 0 => {
            if c.capture.preview_key != Some((id, t.generation)) {
                c.capture.preview_key = Some((id, t.generation));
                let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&t.rgba, t.width, t.height);
                state.set_preview(Image::from_rgba8(buf));
            }
            state.set_preview_aspect(preview_aspect(t.width, t.height));
            state.set_has_preview(true);
        }
        _ => {
            c.capture.preview_key = None;
            state.set_has_preview(false);
        }
    }
    let region = node.region();
    state.set_has_region(region.is_some());
    let [x, y, w, h] = region.map_or([0.0; 4], |r| region_fractions(&r));
    state.set_region_x(x);
    state.set_region_y(y);
    state.set_region_w(w);
    state.set_region_h(h);
    state.set_region_text(region_text(region.as_ref()).into());
}

/// Height / width of the preview (the preview is fitted to the panel width, aspect kept).
pub fn preview_aspect(width: u32, height: u32) -> f32 {
    height as f32 / width.max(1) as f32
}

/// The crop being dragged: from the press point `anchor` to the pointer `pos`, both in pixels of
/// the preview rectangle of size `size`. `None` without a press or when the box is a mere click.
pub fn drag_region(anchor: Option<[f32; 2]>, pos: [f32; 2], size: [f32; 2]) -> Option<Region> {
    Region::from_drag(anchor?, norm_point(pos, [0.0, 0.0], size))
}

/// A region as (x, y, width, height) fractions of the preview rectangle (multiply by its size).
pub fn region_fractions(r: &Region) -> [f32; 4] {
    [r.x0, r.y0, r.x1 - r.x0, r.y1 - r.y0]
}

/// The line under the preview.
pub fn region_text(r: Option<&Region>) -> String {
    match r {
        Some(r) => format!("{:.0}% x {:.0}% of the screen", (r.x1 - r.x0) * 100.0, (r.y1 - r.y0) * 100.0),
        None => "Whole screen. Drag on the preview to crop.".to_owned(),
    }
}

/// An action on the selected Live Capture node.
type NodeAction = Box<dyn Fn(&mut Ctx, NodeId)>;

/// Wires the section's callbacks and the frame/housekeeping timer. The returned timer must live
/// as long as the window.
pub fn install(ui: &MainWindow, ctx: &crate::Shared) -> Rc<slint::Timer> {
    let state = ui.global::<CaptureState>();
    // Runs `f` on the selected Live Capture node, then redraws the section.
    let on_node = |ctx: &crate::Shared, weak: slint::Weak<MainWindow>, f: NodeAction| {
        let ctx = ctx.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            if let Some(id) = selected_live(&c) {
                f(&mut c, id);
            }
            refresh_panel(&ui, &mut c);
        }
    };
    {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        state.on_mode_picked(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            if let Some(id) = selected_live(&c) {
                c.capture.live.node_mut(id).set_mode(if i == 1 { Mode::Monitor } else { Mode::Webcam });
            }
            refresh_panel(&ui, &mut c);
        });
    }
    {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        state.on_device_picked(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            if let Some(id) = selected_live(&c) {
                let node = c.capture.live.node_mut(id);
                if i >= 0 && (i as usize) < node.devices.len() {
                    node.selected = Some(i as usize);
                    let device_id = node.devices[i as usize].id.clone();
                    c.capture.last_device.insert(id, device_id);
                }
            }
            refresh_panel(&ui, &mut c);
        });
    }
    state.on_find(on_node(ctx, ui.as_weak(), Box::new(|c, id| {
        let node = c.capture.live.node_mut(id);
        if !node.is_running() && !node.is_listing() {
            node.find_devices(notify());
        }
    })));
    // Start only ever runs from this explicit click.
    state.on_toggle(on_node(ctx, ui.as_weak(), Box::new(|c, id| {
        let provider: Arc<Provider> = c.provider.clone();
        let node = c.capture.live.node_mut(id);
        if node.is_running() || matches!(node.status(), Status::Opening) {
            c.capture.live.stop(id, &*provider);
        } else if let Some(device) = node.device() {
            c.capture.last_device.insert(id, device.id.clone());
            c.capture.live.start(id, device, notify(), provider);
        }
    })));
    state.on_clear_region(on_node(ctx, ui.as_weak(), Box::new(|c, id| {
        c.capture.live.node_mut(id).set_region(None);
    })));
    {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        // Phases: 0 press, 1 move, 2 release. Positions are inside the preview of size (w, h).
        state.on_region_drag(move |phase, x, y, w, h| {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            if let Some(id) = selected_live(&c) {
                let (size, pos) = ([w, h], [x, y]);
                if phase == 0 {
                    c.capture.drag_anchor = Some(norm_point(pos, [0.0, 0.0], size));
                } else if let Some(r) = drag_region(c.capture.drag_anchor, pos, size) {
                    c.capture.live.node_mut(id).set_region(Some(r));
                }
                if phase == 2 {
                    c.capture.drag_anchor = None;
                }
            }
            refresh_panel(&ui, &mut c);
        });
    }

    let timer = Rc::new(slint::Timer::default());
    let (ctx, weak, own) = (ctx.clone(), ui.as_weak(), Rc::downgrade(&timer));
    let mut fast = false;
    timer.start(slint::TimerMode::Repeated, tick_interval(false), move || {
        let Some(ui) = weak.upgrade() else { return };
        // A callback that holds the context (a drag, a render request) wins: skip this tick.
        let Ok(mut c) = ctx.try_borrow_mut() else { return };
        let running = step(&ui, &mut c, fast);
        if running != fast {
            fast = running;
            if let Some(timer) = own.upgrade() { timer.set_interval(tick_interval(fast)); }
        }
    });
    timer
}

/// Timer period: 8 ms (125 Hz, frames reach the viewer quickly) only while a stream runs; the
/// housekeeping of an idle app (device search result, selection changes) needs no more than 4 Hz.
fn tick_interval(running: bool) -> std::time::Duration {
    std::time::Duration::from_millis(if running { 8 } else { 250 })
}

/// One timer tick: new frames -> render request; the section is redrawn about every 160 ms (every
/// tick while idle). Returns whether a stream runs (the caller picks the timer period).
fn step(ui: &MainWindow, c: &mut Ctx, fast: bool) -> bool {
    if let Some(g) = c.app.graph() {
        c.capture.live.sync(g, &*c.provider);
    }
    let running = c.capture.live.any_running();
    ANY_RUNNING.store(running, Ordering::Relaxed);
    let rev = c.provider.live_revision();
    if rev != c.capture.seen_rev {
        c.capture.seen_rev = rev;
        // A new frame (or a cleared one): the render worker keeps only the newest request.
        crate::request_render(c);
    }
    c.capture.tick = c.capture.tick.wrapping_add(1);
    if !fast || c.capture.tick.is_multiple_of(20) {
        refresh_panel(ui, c);
    }
    running
}

/// Project switch / new graph: ends every stream and forgets frames, devices and regions.
pub fn stop_all(c: &mut Ctx) {
    c.capture.live.stop_all(&*c.provider);
    c.capture.seen_rev = c.provider.live_revision();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_capture::mode_label;
    use rawgraph_core::graph::generated_image;

    #[test]
    fn live_node_views_its_generated_image_when_no_photo_carries_it() {
        let mut g = Graph::new();
        let live = g.add_node(NodeKind::LiveCapture, [0.0; 2]);
        let exp = g.add_node(NodeKind::Exposure, [1.0; 2]);
        g.connect(live, exp, 0).unwrap();
        let provider = Provider::default();
        assert_eq!(view_image(&g, exp, Some(ImageId(1)), &provider), Some(generated_image(live)));
        assert_eq!(view_image(&g, exp, None, &provider), Some(generated_image(live)));
        // A plain photo node keeps showing the selected photo.
        let src = g.add_node(NodeKind::Source, [2.0; 2]);
        assert_eq!(view_image(&g, src, Some(ImageId(1)), &provider), Some(ImageId(1)));
    }

    #[test]
    fn the_timer_runs_fast_only_while_a_stream_runs() {
        assert_eq!(tick_interval(true).as_millis(), 8);
        assert_eq!(tick_interval(false).as_millis(), 250);
    }

    #[test]
    fn drag_makes_a_normalised_region() {
        let size = [200.0, 100.0];
        let r = drag_region(Some([0.5, 0.5]), [150.0, 90.0], size);
        // The anchor was already normalised by the caller (0.5, 0.5); the pointer is at (0.75, 0.9).
        assert_eq!(r, Some(Region { x0: 0.5, y0: 0.5, x1: 0.75, y1: 0.9 }));
        // Dragging up-left and past the edge clamps to the frame.
        let r = drag_region(Some([0.5, 0.5]), [-20.0, -5.0], size).unwrap();
        assert_eq!((r.x0, r.y0, r.x1, r.y1), (0.0, 0.0, 0.5, 0.5));
        // A click (no movement) and a missing press give no region.
        assert_eq!(drag_region(Some([0.5, 0.5]), [100.0, 50.0], size), None);
        assert_eq!(drag_region(None, [10.0, 10.0], size), None);
    }

    #[test]
    fn region_maps_to_preview_fractions_and_text() {
        let r = Region { x0: 0.25, y0: 0.5, x1: 0.75, y1: 1.0 };
        assert_eq!(region_fractions(&r), [0.25, 0.5, 0.5, 0.5]);
        assert_eq!(region_text(Some(&r)), "50% x 50% of the screen");
        assert_eq!(region_text(None), "Whole screen. Drag on the preview to crop.");
        assert_eq!(preview_aspect(1920, 1080), 0.5625);
        assert_eq!(preview_aspect(0, 10), 10.0);
    }

    #[test]
    fn status_lines_match_the_egui_section() {
        assert_eq!(status_text(&Status::Idle, false), "Stopped. Nothing is captured.");
        assert_eq!(status_text(&Status::Running, true), "Bypassed: paused, no frames are read.");
        assert_eq!(status_text(&Status::Running, false), "Live");
        assert_eq!(status_text(&Status::Failed("busy".into()), false), "busy");
        assert_eq!(mode_label(Mode::Monitor), "Monitor");
    }
}
