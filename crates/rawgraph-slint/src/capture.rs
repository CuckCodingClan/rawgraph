//! Live Capture in the Slint app: the Controls section of a selected Live Capture node (Start /
//! Stop, source and device pickers, measured fps) and the glue between the capture threads and the
//! render worker. The runtime (backends, threads, publishing) is `rawgraph-capture`; the frames go
//! to [`Provider`] under the node's generated image id, so the ordinary evaluator shows them.
//!
//! Nothing starts by itself: only the Start button opens a device. Stop keeps the last frame as a
//! still. A UI timer (not the capture threads) notices new frames through the provider's live
//! revision and asks the render worker for the newest picture, so a slow render only ever drops
//! frames (latest wins) and no `Rc` crosses a thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use rawgraph_capture::{rates_line, LiveCaptures, Mode, Notify, RateCounter, Status};
use rawgraph_core::graph::Catalog;
use rawgraph_core::{Graph, ImageId, NodeId, NodeKind};
use rawgraph_engine::Evaluator;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::provider::Provider;
use crate::{CaptureState, Ctx, MainWindow};

/// Runtime state of every Live Capture node of the open project (never saved).
#[derive(Default)]
pub struct Capture {
    pub live: LiveCaptures,
    /// Live revision of the provider at the last render request.
    seen_rev: u64,
    tick: u32,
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
    node.poll_listing();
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
}

/// An action on the selected Live Capture node.
type NodeAction = Box<dyn Fn(&mut Ctx, NodeId)>;

/// Wires the section's callbacks and the frame/housekeeping timer. The returned timer must live
/// as long as the window.
pub fn install(ui: &MainWindow, ctx: &crate::Shared) -> slint::Timer {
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
            c.capture.live.start(id, device, notify(), provider);
        }
    })));

    let timer = slint::Timer::default();
    let (ctx, weak) = (ctx.clone(), ui.as_weak());
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(8), move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut c = ctx.borrow_mut();
        step(&ui, &mut c);
    });
    timer
}

/// One timer tick: new frames -> render request; every ~10th tick the section is redrawn.
fn step(ui: &MainWindow, c: &mut Ctx) {
    if let Some(g) = c.app.graph() {
        c.capture.live.sync(g, &*c.provider);
    }
    ANY_RUNNING.store(c.capture.live.any_running(), Ordering::Relaxed);
    let rev = c.provider.live_revision();
    if rev != c.capture.seen_rev {
        c.capture.seen_rev = rev;
        // A new frame (or a cleared one): the render worker keeps only the newest request.
        crate::request_render(c);
    }
    c.capture.tick = c.capture.tick.wrapping_add(1);
    if c.capture.tick.is_multiple_of(20) {
        refresh_panel(ui, c);
    }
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
    fn status_lines_match_the_egui_section() {
        assert_eq!(status_text(&Status::Idle, false), "Stopped. Nothing is captured.");
        assert_eq!(status_text(&Status::Running, true), "Bypassed: paused, no frames are read.");
        assert_eq!(status_text(&Status::Running, false), "Live");
        assert_eq!(status_text(&Status::Failed("busy".into()), false), "busy");
        assert_eq!(mode_label(Mode::Monitor), "Monitor");
    }
}
