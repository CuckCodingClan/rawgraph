//! Live Capture node runtime: an explicitly started webcam or monitor stream whose newest frame
//! is published to the [`FileProvider`] under the node's generated image id, so the ordinary
//! evaluator, viewer and graph show it like any other image.
//!
//! Nothing starts by itself: the user picks a device and presses Start. Frames, device ids and
//! the region live in memory only (no project field, no disk, no network). Stop ends the stream and
//! keeps its last frame as a still; project switch, node removal and app exit drop it. A bypassed
//! node is muted and its stream
//! is paused (no hardware reads).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use rawgraph_core::graph::generated_image;
use rawgraph_core::{Graph, ImageBuf, ImageId, NodeId, NodeKind};

use crate::capture_backend::{devices, Device, Frame, Mode, Stream};
use crate::provider::FileProvider;

/// Longest edge of the uncropped preview used to draw the region (never saved).
const THUMB_EDGE: u32 = 640;
/// Upper bound of published frames per second (keeps the UI and renderer from backing up).
const MAX_FPS: f32 = 15.0;
/// Smallest selectable region edge, relative to the frame.
pub const MIN_REGION: f32 = 0.01;

/// Normalised crop of the captured frame; (0,0) is the top-left, (1,1) the bottom-right.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Region {
    /// Region spanned by two normalised drag points; each is clamped to the frame. `None` when
    /// the result would be thinner than [`MIN_REGION`] (a click is not a region).
    pub fn from_drag(a: [f32; 2], b: [f32; 2]) -> Option<Self> {
        let c = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        let (ax, ay, bx, by) = (c(a[0]), c(a[1]), c(b[0]), c(b[1]));
        let r = Self { x0: ax.min(bx), y0: ay.min(by), x1: ax.max(bx), y1: ay.max(by) };
        (r.x1 - r.x0 >= MIN_REGION && r.y1 - r.y0 >= MIN_REGION).then_some(r)
    }

    /// Pixel rectangle (x, y, w, h) of this region in a `w`x`h` frame; at least 1x1, inside the frame.
    pub fn pixel_rect(&self, w: u32, h: u32) -> (u32, u32, u32, u32) {
        let edge = |lo: f32, hi: f32, n: u32| {
            let a = ((lo.clamp(0.0, 1.0) * n as f32).floor() as u32).min(n.saturating_sub(1));
            let b = ((hi.clamp(0.0, 1.0) * n as f32).ceil() as u32).clamp(a + 1, n.max(1));
            (a, b - a)
        };
        let (x, cw) = edge(self.x0, self.x1, w);
        let (y, ch) = edge(self.y0, self.y1, h);
        (x, y, cw, ch)
    }
}

/// Normalises a pointer position inside the rectangle `min`/`size` (clamped to 0..1).
pub fn norm_point(pos: [f32; 2], min: [f32; 2], size: [f32; 2]) -> [f32; 2] {
    let f = |p: f32, m: f32, s: f32| if s > 0.0 { ((p - m) / s).clamp(0.0, 1.0) } else { 0.0 };
    [f(pos[0], min[0], size[0]), f(pos[1], min[1], size[1])]
}

/// The part of `frame` inside `region` (`None`: the whole frame, no copy).
pub fn crop_frame(frame: Frame, region: Option<Region>) -> Frame {
    let Some(region) = region else { return frame };
    let (x, y, w, h) = region.pixel_rect(frame.width, frame.height);
    if (x, y, w, h) == (0, 0, frame.width, frame.height) || frame.rgba.len() != frame.width as usize * frame.height as usize * 4 {
        return frame;
    }
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    for row in y..y + h {
        let start = (row as usize * frame.width as usize + x as usize) * 4;
        rgba.extend_from_slice(&frame.rgba[start..start + w as usize * 4]);
    }
    Frame { width: w, height: h, rgba }
}

/// Box-reduces an 8-bit RGBA frame by the smallest integer factor so its long edge is at most `max_edge`.
fn reduce(frame: &Frame, max_edge: u32) -> Frame {
    let f = frame.width.max(frame.height).div_ceil(max_edge.max(1)).max(1);
    if f == 1 {
        return frame.clone();
    }
    let (w, h) = ((frame.width / f).max(1), (frame.height / f).max(1));
    let mut rgba = vec![0u8; w as usize * h as usize * 4];
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0u32; 4];
            let mut n = 0;
            for sy in y * f..((y + 1) * f).min(frame.height) {
                for sx in x * f..((x + 1) * f).min(frame.width) {
                    let i = (sy as usize * frame.width as usize + sx as usize) * 4;
                    for c in 0..4 { acc[c] += u32::from(frame.rgba[i + c]); }
                    n += 1;
                }
            }
            let o = (y as usize * w as usize + x as usize) * 4;
            for c in 0..4 { rgba[o + c] = (acc[c] / n.max(1)) as u8; }
        }
    }
    Frame { width: w, height: h, rgba }
}

/// 8-bit sRGB RGBA frame to scene-linear ACEScg (what every source image is).
pub fn frame_to_image(frame: &Frame) -> Option<ImageBuf> {
    if frame.rgba.len() != frame.width as usize * frame.height as usize * 4 {
        return None;
    }
    let lut: Vec<f32> = (0..256).map(|v| rawgraph_core::color::srgb_eotf(v as f32 / 255.0)).collect();
    let m = rawgraph_core::color::to_f32(&rawgraph_core::color::rec709_to_acescg());
    let mut data = Vec::with_capacity(frame.rgba.len());
    for px in frame.rgba.as_chunks::<4>().0 {
        let (r, g, b) = (lut[px[0] as usize], lut[px[1] as usize], lut[px[2] as usize]);
        data.push(m[0][0] * r + m[0][1] * g + m[0][2] * b);
        data.push(m[1][0] * r + m[1][1] * g + m[1][2] * b);
        data.push(m[2][0] * r + m[2][1] * g + m[2][2] * b);
        data.push(1.0);
    }
    ImageBuf::from_rgba(frame.width, frame.height, data)
}

/// What the worker tells the UI.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Idle,
    Opening,
    Running,
    Failed(String),
}

struct Thumb {
    generation: u64,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// State shared between the UI and the capture thread of one node.
struct Shared {
    stop: AtomicBool,
    paused: AtomicBool,
    /// Held while publishing and while stopping, so no frame appears after Stop returned.
    gate: Mutex<()>,
    status: Mutex<Status>,
    region: Mutex<Option<Region>>,
    thumb: Mutex<Option<Arc<Thumb>>>,
    frames: std::sync::atomic::AtomicU64,
}

impl Shared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            gate: Mutex::new(()),
            status: Mutex::new(Status::Idle),
            region: Mutex::new(None),
            thumb: Mutex::new(None),
            frames: std::sync::atomic::AtomicU64::new(0),
        })
    }

    fn set_status(&self, s: Status) {
        if let Ok(mut g) = self.status.lock() { *g = s; }
    }
}

/// Turns one grabbed frame into the published picture and the region-selection thumbnail.
fn publish(shared: &Shared, provider: &FileProvider, image: ImageId, frame: Frame) {
    let region = shared.region.lock().ok().and_then(|r| *r);
    let generation = shared.frames.fetch_add(1, Ordering::Relaxed) + 1;
    let thumb = reduce(&frame, THUMB_EDGE);
    let cropped = crop_frame(frame, region);
    let cropped = reduce(&cropped, provider.preview_size());
    let Some(img) = frame_to_image(&cropped) else { return };
    let Ok(_gate) = shared.gate.lock() else { return };
    if shared.stop.load(Ordering::Acquire) {
        return;
    }
    if let Ok(mut t) = shared.thumb.lock() {
        *t = Some(Arc::new(Thumb { generation, width: thumb.width, height: thumb.height, rgba: thumb.rgba }));
    }
    provider.set_live(image, Arc::new(img));
}

fn capture_thread(shared: Arc<Shared>, provider: Arc<FileProvider>, image: ImageId, mode: Mode, device: String, ctx: egui::Context) {
    shared.set_status(Status::Opening);
    ctx.request_repaint();
    let mut stream = match Stream::open(mode, &device) {
        Ok(s) => s,
        Err(e) => {
            shared.set_status(Status::Failed(e));
            ctx.request_repaint();
            return;
        }
    };
    shared.set_status(Status::Running);
    let period = Duration::from_secs_f32(1.0 / MAX_FPS);
    while !shared.stop.load(Ordering::Acquire) {
        if shared.paused.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let started = Instant::now();
        match stream.next_frame() {
            Ok(frame) => {
                if shared.stop.load(Ordering::Acquire) { break; }
                publish(&shared, &provider, image, frame);
                ctx.request_repaint();
            }
            Err(e) => {
                if !shared.stop.load(Ordering::Acquire) {
                    // The last frame stays as a still; the node shows the failure.
                    shared.set_status(Status::Failed(e));
                    ctx.request_repaint();
                }
                break;
            }
        }
        if let Some(rest) = period.checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    // `stream` is dropped here: the device is released.
}

/// Per-node session state (never saved).
pub struct LiveNode {
    pub mode: Mode,
    pub devices: Vec<Device>,
    pub selected: Option<usize>,
    pub error: Option<String>,
    listing: Option<Receiver<Result<Vec<Device>, String>>>,
    shared: Arc<Shared>,
    running: bool,
    drag_anchor: Option<[f32; 2]>,
    tex: Option<(u64, egui::TextureHandle)>,
}

impl LiveNode {
    fn new() -> Self {
        Self { mode: Mode::Webcam, devices: Vec::new(), selected: None, error: None, listing: None, shared: Shared::new(), running: false, drag_anchor: None, tex: None }
    }

    pub fn status(&self) -> Status {
        if !self.running { return Status::Idle; }
        self.shared.status.lock().map(|s| s.clone()).unwrap_or(Status::Idle)
    }

    pub fn region(&self) -> Option<Region> {
        self.shared.region.lock().ok().and_then(|r| *r)
    }

    fn set_region(&self, r: Option<Region>) {
        if let Ok(mut g) = self.shared.region.lock() { *g = r; }
    }

    /// True while a stream thread is open or opening.
    pub fn is_running(&self) -> bool {
        self.running && !matches!(self.status(), Status::Failed(_))
    }
}

/// Every Live Capture node's runtime state of the open project.
#[derive(Default)]
pub struct LiveCaptures {
    nodes: HashMap<NodeId, LiveNode>,
}

impl LiveCaptures {
    pub fn any_running(&self) -> bool {
        self.nodes.values().any(LiveNode::is_running)
    }

    /// Starts `device` of `mode` for `node`. Only ever called from an explicit Start click.
    pub fn start(&mut self, node: NodeId, device: Device, ctx: &egui::Context, provider: &Arc<FileProvider>) {
        let entry = self.nodes.entry(node).or_insert_with(LiveNode::new);
        Self::stop_node(entry, node, provider);
        // A fresh stream keeps the region the user chose.
        let region = entry.region();
        entry.shared = Shared::new();
        entry.set_region(region);
        entry.running = true;
        entry.error = None;
        let (shared, provider, mode, ctx) = (entry.shared.clone(), provider.clone(), entry.mode, ctx.clone());
        let spawned = std::thread::Builder::new()
            .name("rawgraph-live-capture".into())
            .spawn(move || capture_thread(shared, provider, generated_image(node), mode, device.id, ctx));
        if let Err(e) = spawned {
            entry.running = false;
            entry.error = Some(format!("could not start capture thread: {e}"));
        }
    }

    fn stop_node(n: &mut LiveNode, node: NodeId, provider: &FileProvider) {
        Self::halt(n);
        if let Ok(_gate) = n.shared.gate.lock() { provider.clear_live(generated_image(node)); }
        n.tex = None;
        if let Ok(mut t) = n.shared.thumb.lock() { *t = None; }
    }

    /// Ends the stream; no frame is published after this returns.
    fn halt(n: &mut LiveNode) {
        if let Ok(_gate) = n.shared.gate.lock() { n.shared.stop.store(true, Ordering::Release); }
        n.running = false;
        n.drag_anchor = None;
    }

    /// Stop: the stream ends and its last frame stays as a still (memory only) until the next
    /// Start, project switch or node removal.
    pub fn stop(&mut self, node: NodeId, _provider: &FileProvider) {
        if let Some(n) = self.nodes.get_mut(&node) { Self::halt(n); }
    }

    /// Project switch / new graph: stops everything and forgets all devices and regions.
    pub fn stop_all(&mut self, provider: &FileProvider) {
        for (id, n) in &mut self.nodes { Self::stop_node(n, *id, provider); }
        self.nodes.clear();
    }

    /// Once per frame: stops streams of removed nodes and pauses muted (bypassed) ones.
    pub fn sync(&mut self, graph: &Graph, provider: &FileProvider) {
        let gone: Vec<NodeId> = self.nodes.keys().copied().filter(|id| graph.node(*id).is_none_or(|n| n.kind != NodeKind::LiveCapture)).collect();
        for id in gone {
            if let Some(mut n) = self.nodes.remove(&id) { Self::stop_node(&mut n, id, provider); }
        }
        for (id, n) in &self.nodes {
            let muted = graph.node(*id).is_some_and(|node| node.is_bypassed());
            n.shared.paused.store(muted, Ordering::Relaxed);
        }
    }
}

fn mode_label(mode: Mode) -> &'static str {
    match mode { Mode::Webcam => "Webcam", Mode::Monitor => "Monitor" }
}

/// Inspector section of a Live Capture node.
pub fn section(ui: &mut egui::Ui, session: &mut crate::session::Session, id: NodeId) {
    let provider = session.provider.clone();
    let bypassed = session.project.graph.node(id).is_some_and(|n| n.is_bypassed());
    let live = &mut session.live;
    let node = live.nodes.entry(id).or_insert_with(LiveNode::new);
    ui.add_space(4.0);
    ui.label(RichText::new("Captures only the device you choose, only after you press Start. Frames stay in memory: nothing is saved or sent.").weak());
    ui.add_space(4.0);
    let running = node.is_running() || matches!(node.status(), Status::Opening);

    // Poll the background device listing.
    if let Some(rx) = &node.listing {
        match rx.try_recv() {
            Ok(Ok(list)) => {
                node.selected = if list.is_empty() { None } else { Some(0) };
                node.error = list.is_empty().then(|| "No devices found".to_owned());
                node.devices = list;
                node.listing = None;
            }
            Ok(Err(e)) => {
                node.devices.clear();
                node.selected = None;
                node.error = Some(e);
                node.listing = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => ui.ctx().request_repaint_after(Duration::from_millis(100)),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => node.listing = None,
        }
    }

    ui.horizontal(|ui| {
        ui.label("Source");
        ui.add_enabled_ui(!running, |ui| {
            for mode in [Mode::Webcam, Mode::Monitor] {
                if ui.selectable_label(node.mode == mode, mode_label(mode)).clicked() && node.mode != mode {
                    node.mode = mode;
                    node.listing = None;
                    node.devices.clear();
                    node.selected = None;
                    node.error = None;
                    node.set_region(None);
                }
            }
        });
    });
    ui.horizontal(|ui| {
        let busy = node.listing.is_some();
        if ui.add_enabled(!running && !busy, egui::Button::new(if node.devices.is_empty() { "Find devices" } else { "Refresh devices" })).clicked() {
            let (tx, rx) = channel();
            let mode = node.mode;
            node.listing = Some(rx);
            node.error = None;
            let _ = std::thread::Builder::new().name("rawgraph-capture-list".into()).spawn(move || { let _ = tx.send(devices(mode)); });
        }
        if busy { ui.label(RichText::new("Searching...").weak()); }
    });
    if !node.devices.is_empty() {
        let current = node.selected.and_then(|i| node.devices.get(i)).map_or("Choose a device", |d| d.label.as_str()).to_owned();
        ui.add_enabled_ui(!running, |ui| {
            egui::ComboBox::from_id_salt(("live-device", id.0)).width(ui.available_width() - 8.0).selected_text(current).show_ui(ui, |ui| {
                for (i, d) in node.devices.iter().enumerate() {
                    ui.selectable_value(&mut node.selected, Some(i), &d.label);
                }
            });
        });
    }
    ui.add_space(4.0);
    let device = node.selected.and_then(|i| node.devices.get(i)).cloned();
    ui.horizontal(|ui| {
        if running {
            if ui.button("Stop").clicked() {
                live.stop(id, &provider);
            }
        } else if ui.add_enabled(device.is_some(), egui::Button::new("Start")).on_hover_text("Open the selected device and show its newest frame").clicked() {
            if let Some(device) = device {
                live.start(id, device, ui.ctx(), &provider);
            }
        }
    });
    let Some(node) = live.nodes.get_mut(&id) else { return };
    match node.status() {
        Status::Idle => { ui.label(RichText::new("Stopped. Nothing is captured.").weak()); }
        Status::Opening => { ui.label("Opening device..."); }
        Status::Running if bypassed => { ui.label(RichText::new("Bypassed: paused, no frames are read.").color(Color32::from_rgb(255, 196, 120))); }
        Status::Running => { ui.label(RichText::new("Live").color(Color32::from_rgb(120, 220, 140))); }
        Status::Failed(e) => { ui.label(RichText::new(e).color(Color32::from_rgb(255, 120, 110))); }
    }
    if let Some(e) = &node.error {
        ui.label(RichText::new(e).color(Color32::from_rgb(255, 120, 110)));
    }
    if node.mode == Mode::Monitor {
        region_ui(ui, node);
    }
}

/// Drag a region over the fitted (uncropped) monitor preview; Clear crop removes it.
fn region_ui(ui: &mut egui::Ui, node: &mut LiveNode) {
    ui.add_space(6.0);
    ui.label(RichText::new("Region").strong());
    let thumb = node.shared.thumb.lock().ok().and_then(|t| t.clone());
    let Some(thumb) = thumb else {
        ui.label(RichText::new("Start the monitor to drag a region over its preview.").weak());
        return;
    };
    if node.tex.as_ref().is_none_or(|(g, _)| *g != thumb.generation) {
        let image = egui::ColorImage::from_rgba_unmultiplied([thumb.width as usize, thumb.height as usize], &thumb.rgba);
        node.tex = Some((thumb.generation, ui.ctx().load_texture("live capture region preview", image, egui::TextureOptions::LINEAR)));
    }
    let avail = (ui.available_width() - 8.0).max(32.0);
    let aspect = thumb.height as f32 / thumb.width.max(1) as f32;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(avail, avail * aspect), egui::Sense::click_and_drag());
    if let Some((_, tex)) = &node.tex {
        ui.painter().image(tex.id(), rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
    }
    let norm = |p: egui::Pos2| norm_point([p.x, p.y], [rect.min.x, rect.min.y], [rect.width(), rect.height()]);
    if resp.drag_started() {
        node.drag_anchor = ui.input(|i| i.pointer.press_origin()).or_else(|| resp.interact_pointer_pos()).map(norm);
    }
    if let Some(anchor) = node.drag_anchor.filter(|_| resp.dragged() || resp.drag_stopped()) {
        if let Some(pos) = resp.interact_pointer_pos() {
            if let Some(r) = Region::from_drag(anchor, norm(pos)) {
                node.set_region(Some(r));
            }
        }
    }
    if resp.drag_stopped() {
        node.drag_anchor = None;
    }
    if let Some(r) = node.region() {
        let sel = egui::Rect::from_min_max(
            egui::pos2(rect.min.x + r.x0 * rect.width(), rect.min.y + r.y0 * rect.height()),
            egui::pos2(rect.min.x + r.x1 * rect.width(), rect.min.y + r.y1 * rect.height()),
        );
        ui.painter().rect_stroke(sel, 0.0, egui::Stroke::new(2.0, Color32::from_rgb(255, 210, 90)), egui::StrokeKind::Inside);
        ui.label(RichText::new(format!("{:.0}% x {:.0}% of the screen", (r.x1 - r.x0) * 100.0, (r.y1 - r.y0) * 100.0)).weak());
    } else {
        ui.label(RichText::new("Whole screen. Drag on the preview to crop.").weak());
    }
    if ui.add_enabled(node.region().is_some(), egui::Button::new("Clear crop")).clicked() {
        node.set_region(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_engine::{CancelToken, Evaluator};

    fn frame(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> Frame {
        let mut rgba = Vec::new();
        for y in 0..h { for x in 0..w { let p = f(x, y); rgba.extend_from_slice(&[p[0], p[1], p[2], 255]); } }
        Frame { width: w, height: h, rgba }
    }

    fn graph() -> (Graph, NodeId, NodeId) {
        let mut g = Graph::new();
        let live = g.add_node(NodeKind::LiveCapture, [0.0; 2]);
        let exp = g.add_node(NodeKind::Exposure, [1.0; 2]);
        g.connect(live, exp, 0).unwrap();
        (g, live, exp)
    }

    fn render(g: &Graph, node: NodeId, provider: &FileProvider) -> Result<Arc<ImageBuf>, rawgraph_engine::EvalError> {
        let image = generated_image(g.nodes().find(|n| n.kind == NodeKind::LiveCapture).unwrap().id);
        Evaluator::new().eval_image(g, node, image, provider, &CancelToken::new())
    }

    #[test]
    fn synthetic_frame_reaches_the_viewer_graph_with_a_new_revision() {
        let provider = FileProvider::new(1 << 26);
        let (g, live, exp) = graph();
        let image = generated_image(live);
        assert!(render(&g, exp, &provider).is_err(), "no frame before Start publishes one");
        let rev0 = rawgraph_engine::ImageProvider::revision(&provider, image);
        provider.set_live(image, Arc::new(frame_to_image(&frame(4, 2, |_, _| [255, 255, 255])).unwrap()));
        let rev1 = rawgraph_engine::ImageProvider::revision(&provider, image);
        assert_ne!(rev0, rev1);
        let out = render(&g, exp, &provider).unwrap();
        assert_eq!((out.width(), out.height()), (4, 2));
        let shown = rawgraph_scopes::DisplayTransform { exposure_ev: 0.0, tone_map: rawgraph_scopes::ToneMap::AcesFit }.apply(&out);
        assert!(shown.rgb.iter().all(|v| (v - 1.0).abs() < 2e-3), "captured white is shown as white through Exposure 0");
        // The members of the graph are exactly the stable generated image.
        let members = g.members(exp, 0, &rawgraph_core::graph::Catalog { images: &[], capture: &|_| None, memo: None });
        assert_eq!(members, vec![image]);
        // A newer frame changes the picture and the revision; the image id stays the same.
        provider.set_live(image, Arc::new(frame_to_image(&frame(4, 2, |_, _| [0, 0, 0])).unwrap()));
        assert_ne!(rawgraph_engine::ImageProvider::revision(&provider, image), rev1);
        let black = rawgraph_scopes::DisplayTransform { exposure_ev: 0.0, tone_map: rawgraph_scopes::ToneMap::AcesFit }.apply(&render(&g, exp, &provider).unwrap());
        assert!(black.rgb.iter().all(|v| *v < 2e-3), "captured black is shown as black");
        provider.clear_live(image);
        assert!(render(&g, exp, &provider).is_err(), "cleared on Stop");
    }

    #[test]
    fn bypassed_live_capture_is_muted() {
        let provider = FileProvider::new(1 << 26);
        let (mut g, live, exp) = graph();
        provider.set_live(generated_image(live), Arc::new(frame_to_image(&frame(2, 2, |_, _| [9, 9, 9])).unwrap()));
        g.node_mut(live).unwrap().bypassed = true;
        assert!(render(&g, exp, &provider).is_err());
        assert_eq!(g.bypass_input(live), None);
    }

    #[test]
    fn stop_keeps_the_last_frame_as_a_still() {
        let provider = Arc::new(FileProvider::new(1 << 26));
        let (g, live, exp) = graph();
        let image = generated_image(live);
        let mut caps = LiveCaptures::default();
        let mut node = LiveNode::new();
        node.running = true;
        caps.nodes.insert(live, node);
        provider.set_live(image, Arc::new(frame_to_image(&frame(2, 2, |_, _| [255, 255, 255])).unwrap()));
        let rev = rawgraph_engine::ImageProvider::revision(provider.as_ref(), image);
        caps.stop(live, &provider);
        assert!(!caps.nodes[&live].running && caps.nodes[&live].shared.stop.load(Ordering::Acquire));
        assert!(render(&g, exp, &provider).is_ok(), "the viewer keeps the captured picture");
        assert_eq!(rawgraph_engine::ImageProvider::revision(provider.as_ref(), image), rev, "a still does not re-render");
        caps.stop_all(&provider);
        assert!(provider.live_frame(image).is_none());
    }

    #[test]
    fn stop_all_and_removed_nodes_clear_frames() {
        let provider = Arc::new(FileProvider::new(1 << 26));
        let (mut g, live, _) = graph();
        let image = generated_image(live);
        let mut caps = LiveCaptures::default();
        caps.nodes.insert(live, LiveNode::new());
        provider.set_live(image, Arc::new(ImageBuf::new(1, 1)));
        caps.sync(&g, &provider);
        assert!(provider.live_frame(image).is_some());
        g.remove_node(live);
        caps.sync(&g, &provider);
        assert!(provider.live_frame(image).is_none() && caps.nodes.is_empty());
        provider.set_live(image, Arc::new(ImageBuf::new(1, 1)));
        caps.nodes.insert(live, LiveNode::new());
        caps.stop_all(&provider);
        assert!(provider.live_frame(image).is_none());
    }

    #[test]
    fn region_is_normalised_clamped_and_crops_pixels() {
        assert_eq!(Region::from_drag([0.8, 0.9], [0.2, 0.1]), Some(Region { x0: 0.2, y0: 0.1, x1: 0.8, y1: 0.9 }));
        let r = Region::from_drag([-3.0, 0.5], [2.0, 0.75]).unwrap();
        assert_eq!((r.x0, r.x1), (0.0, 1.0));
        assert_eq!(Region::from_drag([0.5, 0.5], [0.5, 0.9]), None, "a click or a line is no region");
        assert_eq!(norm_point([150.0, 5.0], [100.0, 10.0], [100.0, 50.0]), [0.5, 0.0]);
        let f = frame(10, 10, |x, y| [x as u8 * 10, y as u8 * 10, 0]);
        let c = crop_frame(f.clone(), Some(Region { x0: 0.2, y0: 0.5, x1: 0.6, y1: 1.0 }));
        assert_eq!((c.width, c.height), (4, 5));
        assert_eq!(&c.rgba[..3], &[20, 50, 0]);
        assert_eq!(&c.rgba[c.rgba.len() - 4..c.rgba.len() - 1], &[50, 90, 0]);
        assert_eq!(crop_frame(f.clone(), None).width, 10);
        // Crop reaches the graph: the published picture has the cropped size.
        let provider = FileProvider::new(1 << 26);
        let shared = Shared::new();
        *shared.region.lock().unwrap() = Region::from_drag([0.0, 0.0], [0.5, 0.5]);
        let (g, live, exp) = graph();
        publish(&shared, &provider, generated_image(live), f.clone());
        let out = render(&g, exp, &provider).unwrap();
        assert_eq!((out.width(), out.height()), (5, 5));
        assert_eq!((shared.thumb.lock().unwrap().as_ref().unwrap().width, 0), (10, 0), "preview stays uncropped");
        *shared.region.lock().unwrap() = None;
        publish(&shared, &provider, generated_image(live), f);
        assert_eq!(render(&g, exp, &provider).unwrap().width(), 10, "Clear crop restores the whole frame");
    }
}
