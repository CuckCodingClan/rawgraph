//! Live Capture node runtime: an explicitly started webcam or monitor stream whose newest frame
//! is published to the [`LiveSink`] under the node's generated image id, so the ordinary
//! evaluator, viewer and graph show it like any other image.
//!
//! Nothing starts by itself: the user picks a device and presses Start. Frames, device ids and
//! the region live in memory only (no project field, no disk, no network). Stop ends the stream and
//! keeps its last frame as a still; project switch, node removal and app exit drop it. A bypassed
//! node is muted and its stream
//! is paused (no hardware reads).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rayon::prelude::*;
use rawgraph_core::graph::generated_image;
use rawgraph_core::{Graph, ImageBuf, ImageId, NodeId, NodeKind};

use crate::backend::{devices, Device, Frame, Mode, Stream};
use crate::Notify;

/// Where a frontend keeps the live pictures: the image provider of its evaluator. Frames are
/// published under the node's generated image id.
pub trait LiveSink: Send + Sync {
    /// Publishes the newest frame of `image` (the provider bumps that image's revision).
    fn set_live(&self, image: ImageId, frame: Arc<ImageBuf>);
    /// Drops the frame of `image`.
    fn clear_live(&self, image: ImageId);
    /// Long edge frames are reduced to before publishing (the provider's preview size).
    fn preview_size(&self) -> u32;
}

impl<T: LiveSink + ?Sized> LiveSink for Arc<T> {
    fn set_live(&self, image: ImageId, frame: Arc<ImageBuf>) { (**self).set_live(image, frame) }
    fn clear_live(&self, image: ImageId) { (**self).clear_live(image) }
    fn preview_size(&self) -> u32 { (**self).preview_size() }
}

/// Longest edge of the uncropped preview used to draw the region (never saved).
const THUMB_EDGE: u32 = 640;
/// The region thumbnail is only for dragging a rectangle: it is refreshed at most this often.
const THUMB_EVERY: Duration = Duration::from_millis(200);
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

/// Box-reduces the pixel rectangle `rect` = (x, y, w, h) of an 8-bit RGBA frame by the smallest
/// integer factor so its long edge is at most `max_edge`. Cropping and reducing happen in one
/// pass over only the pixels that are needed; rows run in parallel. The rectangle must lie inside
/// the frame and the frame must be tightly packed (`None` otherwise).
pub fn reduce_rect(frame: &Frame, rect: (u32, u32, u32, u32), max_edge: u32) -> Option<Frame> {
    let (rx, ry, rw, rh) = rect;
    let fits = rw > 0 && rh > 0 && rx.checked_add(rw)? <= frame.width && ry.checked_add(rh)? <= frame.height;
    if !fits || frame.rgba.len() != frame.width as usize * frame.height as usize * 4 {
        return None;
    }
    let f = rw.max(rh).div_ceil(max_edge.max(1)).max(1);
    let (w, h) = ((rw / f).max(1), (rh / f).max(1));
    let stride = frame.width as usize * 4;
    let mut rgba = vec![0u8; w as usize * h as usize * 4];
    rgba.par_chunks_exact_mut(w as usize * 4).enumerate().for_each(|(y, out)| {
        let y = y as u32;
        let (y0, y1) = (ry + y * f, (ry + (y + 1) * f).min(ry + rh));
        for x in 0..w {
            let (x0, x1) = (rx + x * f, (rx + (x + 1) * f).min(rx + rw));
            let mut acc = [0u32; 4];
            for sy in y0..y1 {
                let row = &frame.rgba[sy as usize * stride + x0 as usize * 4..sy as usize * stride + x1 as usize * 4];
                for px in row.as_chunks::<4>().0 {
                    for c in 0..4 {
                        acc[c] += u32::from(px[c]);
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)).max(1);
            let o = x as usize * 4;
            for c in 0..4 {
                out[o + c] = (acc[c] / n) as u8;
            }
        }
    });
    Some(Frame { width: w, height: h, rgba })
}

/// sRGB code value to scene-linear, for all 256 values.
fn srgb_lut() -> &'static [f32; 256] {
    static LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| std::array::from_fn(|v| rawgraph_core::color::srgb_eotf(v as f32 / 255.0)))
}

/// 8-bit sRGB RGBA frame to scene-linear ACEScg (what every source image is). Rows run in parallel.
pub fn frame_to_image(frame: &Frame) -> Option<ImageBuf> {
    if frame.rgba.len() != frame.width as usize * frame.height as usize * 4 {
        return None;
    }
    let lut = srgb_lut();
    let m = rawgraph_core::color::to_f32(&rawgraph_core::color::rec709_to_acescg());
    let row = frame.width as usize * 4;
    let mut data = vec![0.0f32; frame.rgba.len()];
    if row > 0 {
        data.par_chunks_exact_mut(row).zip(frame.rgba.par_chunks_exact(row)).for_each(|(out, src)| {
            for (o, px) in out.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                let (r, g, b) = (lut[px[0] as usize], lut[px[1] as usize], lut[px[2] as usize]);
                *o = [
                    m[0][0] * r + m[0][1] * g + m[0][2] * b,
                    m[1][0] * r + m[1][1] * g + m[1][2] * b,
                    m[2][0] * r + m[2][1] * g + m[2][2] * b,
                    1.0,
                ];
            }
        });
    }
    ImageBuf::from_rgba(frame.width, frame.height, data)
}

/// Events per second over one-second windows (cheap enough to tick every frame).
#[derive(Debug, Default)]
pub struct RateCounter {
    window_start: Option<Instant>,
    count: u32,
    rate: f32,
}

impl RateCounter {
    pub fn tick(&mut self, now: Instant) {
        let start = *self.window_start.get_or_insert(now);
        self.count += 1;
        let elapsed = now.saturating_duration_since(start);
        if elapsed >= Duration::from_secs(1) {
            self.rate = self.count as f32 / elapsed.as_secs_f32();
            self.count = 0;
            self.window_start = Some(now);
        }
    }

    /// The last full window's rate; 0 once nothing was counted for two windows.
    pub fn rate(&self, now: Instant) -> f32 {
        match self.window_start {
            Some(t) if now.saturating_duration_since(t) < Duration::from_secs(2) => self.rate,
            _ => 0.0,
        }
    }
}

/// What the worker tells the UI.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Idle,
    Opening,
    Running,
    Failed(String),
}

/// Uncropped preview of a monitor stream (to drag a region over). Never saved.
pub struct Thumb {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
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
    frames: AtomicU64,
    /// Whether the uncropped region thumbnail is needed (monitor mode).
    thumb_wanted: AtomicBool,
    thumb_at: Mutex<Option<Instant>>,
    /// Minimum time between two thumbnails, in ms (a field so tests are independent of load).
    thumb_every_ms: AtomicU64,
    /// Frames per second the capture loop delivers, times ten.
    capture_rate_x10: AtomicU32,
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
            frames: AtomicU64::new(0),
            thumb_wanted: AtomicBool::new(true),
            thumb_at: Mutex::new(None),
            thumb_every_ms: AtomicU64::new(THUMB_EVERY.as_millis() as u64),
            capture_rate_x10: AtomicU32::new(0),
        })
    }

    fn set_status(&self, s: Status) {
        if let Ok(mut g) = self.status.lock() { *g = s; }
    }
}

/// Turns one grabbed frame into the published picture (and, now and then, the region thumbnail).
fn publish(shared: &Shared, provider: &dyn LiveSink, image: ImageId, frame: Frame) {
    let region = shared.region.lock().ok().and_then(|r| *r);
    let generation = shared.frames.fetch_add(1, Ordering::Relaxed) + 1;
    let now = Instant::now();
    let every = Duration::from_millis(shared.thumb_every_ms.load(Ordering::Relaxed));
    let thumb = shared.thumb_wanted.load(Ordering::Relaxed)
        && shared.thumb_at.lock().ok().is_none_or(|t| (*t).is_none_or(|t| now.saturating_duration_since(t) >= every));
    let thumb = if thumb {
        reduce_rect(&frame, (0, 0, frame.width, frame.height), THUMB_EDGE).inspect(|_| {
            if let Ok(mut at) = shared.thumb_at.lock() { *at = Some(now); }
        })
    } else {
        None
    };
    let rect = region.map_or((0, 0, frame.width, frame.height), |r| r.pixel_rect(frame.width, frame.height));
    let Some(reduced) = reduce_rect(&frame, rect, provider.preview_size()) else { return };
    drop(frame);
    let Some(img) = frame_to_image(&reduced) else { return };
    let Ok(_gate) = shared.gate.lock() else { return };
    if shared.stop.load(Ordering::Acquire) {
        return;
    }
    if let Some(thumb) = thumb {
        if let Ok(mut t) = shared.thumb.lock() {
            *t = Some(Arc::new(Thumb { generation, width: thumb.width, height: thumb.height, rgba: thumb.rgba }));
        }
    }
    provider.set_live(image, Arc::new(img));
}

fn capture_thread(shared: Arc<Shared>, provider: Arc<dyn LiveSink>, image: ImageId, mode: Mode, device: String, notify: Notify) {
    shared.set_status(Status::Opening);
    notify();
    let mut stream = match Stream::open(mode, &device) {
        Ok(s) => s,
        Err(e) => {
            shared.set_status(Status::Failed(e));
            notify();
            return;
        }
    };
    shared.thumb_wanted.store(mode == Mode::Monitor, Ordering::Relaxed);
    shared.set_status(Status::Running);
    let mut rate = RateCounter::default();
    while !shared.stop.load(Ordering::Acquire) {
        let paused = shared.paused.load(Ordering::Relaxed);
        stream.set_paused(paused);
        if paused {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        // The device thread grabs on its own (newest frame wins); this thread only processes.
        match stream.next_frame() {
            Ok(frame) => {
                if shared.stop.load(Ordering::Acquire) { break; }
                let now = Instant::now();
                rate.tick(now);
                shared.capture_rate_x10.store((rate.rate(now) * 10.0).round() as u32, Ordering::Relaxed);
                publish(&shared, &*provider, image, frame);
                notify();
            }
            Err(e) => {
                if !shared.stop.load(Ordering::Acquire) {
                    // The last frame stays as a still; the node shows the failure.
                    shared.set_status(Status::Failed(e));
                    notify();
                }
                break;
            }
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
    /// Frontend scratch for the region drag (normalised anchor).
    pub drag_anchor: Option<[f32; 2]>,
    /// Frontend cache of the uploaded region preview, keyed by `Thumb::generation`.
    pub tex: Option<(u64, Box<dyn std::any::Any + Send + Sync>)>,
}

impl Default for LiveNode {
    fn default() -> Self { Self::new() }
}

impl LiveNode {
    pub fn new() -> Self {
        Self { mode: Mode::Webcam, devices: Vec::new(), selected: None, error: None, listing: None, shared: Shared::new(), running: false, drag_anchor: None, tex: None }
    }

    pub fn status(&self) -> Status {
        if !self.running { return Status::Idle; }
        self.shared.status.lock().map(|s| s.clone()).unwrap_or(Status::Idle)
    }

    pub fn region(&self) -> Option<Region> {
        self.shared.region.lock().ok().and_then(|r| *r)
    }

    pub fn set_region(&self, r: Option<Region>) {
        if let Ok(mut g) = self.shared.region.lock() { *g = r; }
    }

    /// Changes the source kind; forgets devices, selection, error and region. Ignored while a stream
    /// runs or opens: the mode would no longer match the open device (stop it first).
    pub fn set_mode(&mut self, mode: Mode) {
        if self.mode == mode || self.is_running() { return; }
        if self.running {
            // A failed stream: end it, so its error does not show under the new mode.
            if let Ok(_gate) = self.shared.gate.lock() { self.shared.stop.store(true, Ordering::Release); }
            self.running = false;
            self.drag_anchor = None;
        }
        self.mode = mode;
        self.listing = None;
        self.devices.clear();
        self.selected = None;
        self.error = None;
        self.set_region(None);
    }

    /// True while a device search runs.
    pub fn is_listing(&self) -> bool {
        self.listing.is_some()
    }

    /// Lists the devices of the current mode on a background thread (never opens a stream).
    pub fn find_devices(&mut self, notify: Notify) {
        let (tx, rx) = channel();
        let mode = self.mode;
        self.listing = Some(rx);
        self.error = None;
        let _ = std::thread::Builder::new().name("rawgraph-capture-list".into()).spawn(move || {
            let _ = tx.send(devices(mode));
            notify();
        });
    }

    /// Applies a finished device search. Returns true while it is still running.
    pub fn poll_listing(&mut self) -> bool {
        let Some(rx) = &self.listing else { return false };
        match rx.try_recv() {
            Ok(Ok(list)) => {
                self.selected = if list.is_empty() { None } else { Some(0) };
                self.error = list.is_empty().then(|| "No devices found".to_owned());
                self.devices = list;
                self.listing = None;
                false
            }
            Ok(Err(e)) => {
                self.devices.clear();
                self.selected = None;
                self.error = Some(e);
                self.listing = None;
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.listing = None;
                false
            }
        }
    }

    /// The selected device, if any.
    pub fn device(&self) -> Option<Device> {
        self.selected.and_then(|i| self.devices.get(i)).cloned()
    }

    /// Frames per second the capture loop delivers.
    pub fn capture_fps(&self) -> f32 {
        self.shared.capture_rate_x10.load(Ordering::Relaxed) as f32 / 10.0
    }

    /// Newest uncropped preview (monitor mode only).
    pub fn thumb(&self) -> Option<Arc<Thumb>> {
        self.shared.thumb.lock().ok().and_then(|t| t.clone())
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
    /// Pictures shown and scope readings applied per second (measured in the UI).
    view_rate: RateCounter,
    scope_rate: RateCounter,
}

impl LiveCaptures {
    /// The runtime state of `node` (created on first use).
    pub fn node_mut(&mut self, node: NodeId) -> &mut LiveNode {
        self.nodes.entry(node).or_default()
    }

    pub fn node(&self, node: NodeId) -> Option<&LiveNode> {
        self.nodes.get(&node)
    }

    /// Pictures shown and scope readings applied per second.
    pub fn view_scope_fps(&self, now: Instant) -> (f32, f32) {
        (self.view_rate.rate(now), self.scope_rate.rate(now))
    }

    pub fn any_running(&self) -> bool {
        self.nodes.values().any(LiveNode::is_running)
    }

    /// A new picture reached the viewer.
    pub fn note_view(&mut self, now: Instant) {
        if self.any_running() { self.view_rate.tick(now); }
    }

    /// A new scope reading reached the scope panel.
    pub fn note_scopes(&mut self, now: Instant) {
        if self.any_running() { self.scope_rate.tick(now); }
    }

    /// Starts `device` of `mode` for `node`. Only ever called from an explicit Start click.
    pub fn start(&mut self, node: NodeId, device: Device, notify: Notify, provider: Arc<dyn LiveSink>) {
        let entry = self.nodes.entry(node).or_default();
        Self::stop_node(entry, node, provider.as_ref());
        // A fresh stream keeps the region the user chose.
        let region = entry.region();
        entry.shared = Shared::new();
        entry.set_region(region);
        entry.running = true;
        entry.error = None;
        let (shared, provider, mode, notify) = (entry.shared.clone(), provider, entry.mode, notify);
        let spawned = std::thread::Builder::new()
            .name("rawgraph-live-capture".into())
            .spawn(move || capture_thread(shared, provider, generated_image(node), mode, device.id, notify));
        if let Err(e) = spawned {
            entry.running = false;
            entry.error = Some(format!("could not start capture thread: {e}"));
        }
    }

    fn stop_node(n: &mut LiveNode, node: NodeId, provider: &dyn LiveSink) {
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
    pub fn stop(&mut self, node: NodeId, _provider: &dyn LiveSink) {
        if let Some(n) = self.nodes.get_mut(&node) { Self::halt(n); }
    }

    /// Project switch / new graph: stops everything and forgets all devices and regions.
    pub fn stop_all(&mut self, provider: &dyn LiveSink) {
        for (id, n) in &mut self.nodes { Self::stop_node(n, *id, provider); }
        self.nodes.clear();
    }

    /// Once per frame: stops streams of removed nodes and pauses muted (bypassed) ones.
    pub fn sync(&mut self, graph: &Graph, provider: &dyn LiveSink) {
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

/// "30 fps capture · 30 fps view · 30 fps scopes" (scopes are left out while none are read).
pub fn rates_line(capture: f32, view: f32, scopes: f32) -> String {
    let mut line = format!("{capture:.0} fps capture \u{b7} {view:.0} fps view");
    if scopes > 0.0 {
        line.push_str(&format!(" \u{b7} {scopes:.0} fps scopes"));
    }
    line
}

pub fn mode_label(mode: Mode) -> &'static str {
    match mode { Mode::Webcam => "Webcam", Mode::Monitor => "Monitor" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_engine::{CancelToken, Evaluator, ImageProvider};
    use std::collections::HashMap;
    use std::sync::RwLock;

    #[test]
    fn mode_can_change_after_a_failed_stream_but_not_while_running() {
        let mut n = LiveNode::new();
        n.running = true;
        n.shared.set_status(Status::Opening);
        n.set_mode(Mode::Monitor);
        assert_eq!(n.mode, Mode::Webcam, "locked while opening");
        n.shared.set_status(Status::Failed("no device".into()));
        n.set_mode(Mode::Monitor);
        assert_eq!(n.mode, Mode::Monitor, "a failed stream does not lock the mode");
    }

    /// Minimal provider mirroring the apps': the live frame wins and carries a high-bit revision.
    #[derive(Default)]
    struct TestProvider {
        live: RwLock<HashMap<ImageId, Arc<ImageBuf>>>,
        rev: AtomicU64,
    }

    impl TestProvider {
        fn live_frame(&self, id: ImageId) -> Option<Arc<ImageBuf>> {
            self.live.read().ok()?.get(&id).cloned()
        }
    }

    impl LiveSink for TestProvider {
        fn set_live(&self, id: ImageId, frame: Arc<ImageBuf>) {
            self.rev.fetch_add(1, Ordering::Relaxed);
            self.live.write().unwrap().insert(id, frame);
        }
        fn clear_live(&self, id: ImageId) {
            self.rev.fetch_add(1, Ordering::Relaxed);
            self.live.write().unwrap().remove(&id);
        }
        fn preview_size(&self) -> u32 {
            2560
        }
    }

    impl ImageProvider for TestProvider {
        fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
            self.live_frame(id).ok_or_else(|| "no live frame yet".to_owned())
        }
        fn revision(&self, id: ImageId) -> u64 {
            if self.live_frame(id).is_some() { (1 << 63) | self.rev.load(Ordering::Relaxed) } else { 0 }
        }
    }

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

    fn render(g: &Graph, node: NodeId, provider: &TestProvider) -> Result<Arc<ImageBuf>, rawgraph_engine::EvalError> {
        let image = generated_image(g.nodes().find(|n| n.kind == NodeKind::LiveCapture).unwrap().id);
        Evaluator::new().eval_image(g, node, image, provider, &CancelToken::new())
    }

    #[test]
    fn synthetic_frame_reaches_the_viewer_graph_with_a_new_revision() {
        let provider = TestProvider::default();
        let (g, live, exp) = graph();
        let image = generated_image(live);
        assert!(render(&g, exp, &provider).is_err(), "no frame before Start publishes one");
        let rev0 = provider.revision(image);
        provider.set_live(image, Arc::new(frame_to_image(&frame(4, 2, |_, _| [255, 255, 255])).unwrap()));
        let rev1 = provider.revision(image);
        assert_ne!(rev0, rev1);
        let out = render(&g, exp, &provider).unwrap();
        assert_eq!((out.width(), out.height()), (4, 2));
        let shown = rawgraph_scopes::DisplayTransform { exposure_ev: 0.0, tone_map: rawgraph_scopes::ToneMap::Aces2 }.apply(&out);
        assert!(shown.rgb.iter().all(|v| (v - 1.0).abs() < 2e-3), "captured white is shown as white through Exposure 0");
        // The members of the graph are exactly the stable generated image.
        let members = g.members(exp, 0, &rawgraph_core::graph::Catalog { images: &[], capture: &|_| None, memo: None });
        assert_eq!(members, vec![image]);
        // A newer frame changes the picture and the revision; the image id stays the same.
        provider.set_live(image, Arc::new(frame_to_image(&frame(4, 2, |_, _| [0, 0, 0])).unwrap()));
        assert_ne!(provider.revision(image), rev1);
        let black = rawgraph_scopes::DisplayTransform { exposure_ev: 0.0, tone_map: rawgraph_scopes::ToneMap::Aces2 }.apply(&render(&g, exp, &provider).unwrap());
        assert!(black.rgb.iter().all(|v| *v < 2e-3), "captured black is shown as black");
        provider.clear_live(image);
        assert!(render(&g, exp, &provider).is_err(), "cleared on Stop");
    }

    #[test]
    fn bypassed_live_capture_is_muted() {
        let provider = TestProvider::default();
        let (mut g, live, exp) = graph();
        provider.set_live(generated_image(live), Arc::new(frame_to_image(&frame(2, 2, |_, _| [9, 9, 9])).unwrap()));
        g.node_mut(live).unwrap().bypassed = true;
        assert!(render(&g, exp, &provider).is_err());
        assert_eq!(g.bypass_input(live), None);
    }

    #[test]
    fn the_source_kind_cannot_change_while_a_stream_runs() {
        let mut node = LiveNode::new();
        node.running = true;
        node.set_mode(Mode::Monitor);
        assert_eq!(node.mode, Mode::Webcam, "ignored while running");
        node.running = false;
        node.set_mode(Mode::Monitor);
        assert_eq!(node.mode, Mode::Monitor);
    }

    #[test]
    fn stop_keeps_the_last_frame_as_a_still() {
        let provider = Arc::new(TestProvider::default());
        let (g, live, exp) = graph();
        let image = generated_image(live);
        let mut caps = LiveCaptures::default();
        let mut node = LiveNode::new();
        node.running = true;
        caps.nodes.insert(live, node);
        provider.set_live(image, Arc::new(frame_to_image(&frame(2, 2, |_, _| [255, 255, 255])).unwrap()));
        let rev = provider.revision(image);
        caps.stop(live, &provider);
        assert!(!caps.nodes[&live].running && caps.nodes[&live].shared.stop.load(Ordering::Acquire));
        assert!(render(&g, exp, &provider).is_ok(), "the viewer keeps the captured picture");
        assert_eq!(provider.revision(image), rev, "a still does not re-render");
        caps.stop_all(&provider);
        assert!(provider.live_frame(image).is_none());
    }

    #[test]
    fn stop_all_and_removed_nodes_clear_frames() {
        let provider = Arc::new(TestProvider::default());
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

    /// Reference implementation: crop by copying rows, then box-reduce, as the code did before.
    fn crop_then_reduce(f: &Frame, rect: (u32, u32, u32, u32), max_edge: u32) -> Frame {
        let (x, y, w, h) = rect;
        let mut rgba = Vec::new();
        for row in y..y + h {
            let start = (row as usize * f.width as usize + x as usize) * 4;
            rgba.extend_from_slice(&f.rgba[start..start + w as usize * 4]);
        }
        let c = Frame { width: w, height: h, rgba };
        let k = c.width.max(c.height).div_ceil(max_edge).max(1);
        let (ow, oh) = ((c.width / k).max(1), (c.height / k).max(1));
        let mut out = vec![0u8; ow as usize * oh as usize * 4];
        for oy in 0..oh {
            for ox in 0..ow {
                let mut acc = [0u32; 4];
                let mut n = 0;
                for sy in oy * k..((oy + 1) * k).min(c.height) {
                    for sx in ox * k..((ox + 1) * k).min(c.width) {
                        let i = (sy as usize * c.width as usize + sx as usize) * 4;
                        for ch in 0..4 { acc[ch] += u32::from(c.rgba[i + ch]); }
                        n += 1;
                    }
                }
                let o = (oy as usize * ow as usize + ox as usize) * 4;
                for ch in 0..4 { out[o + ch] = (acc[ch] / n) as u8; }
            }
        }
        Frame { width: ow, height: oh, rgba: out }
    }

    #[test]
    fn cropping_while_reducing_equals_crop_then_reduce() {
        let f = frame(53, 41, |x, y| [(x * 5) as u8, (y * 6) as u8, ((x * y) % 256) as u8]);
        for (rect, edge) in [((0, 0, 53, 41), 16), ((7, 5, 31, 23), 8), ((10, 3, 20, 37), 100), ((52, 40, 1, 1), 4), ((1, 1, 50, 39), 7)] {
            let fast = reduce_rect(&f, rect, edge).unwrap();
            let slow = crop_then_reduce(&f, rect, edge);
            assert_eq!((fast.width, fast.height), (slow.width, slow.height), "{rect:?}");
            assert_eq!(fast.rgba, slow.rgba, "{rect:?}");
        }
        assert!(reduce_rect(&f, (50, 0, 10, 10), 8).is_none(), "outside the frame");
        assert!(reduce_rect(&f, (0, 0, 0, 5), 8).is_none(), "empty");
    }

    #[test]
    fn the_fast_conversion_matches_the_scalar_formula_and_keeps_white_white() {
        let f = frame(19, 7, |x, y| [(x * 13) as u8, (y * 37) as u8, (x * y * 3) as u8]);
        let img = frame_to_image(&f).unwrap();
        let m = rawgraph_core::color::to_f32(&rawgraph_core::color::rec709_to_acescg());
        for y in 0..7 {
            for x in 0..19 {
                let i = (y * 19 + x) as usize * 4;
                let lin: Vec<f32> = (0..3).map(|c| rawgraph_core::color::srgb_eotf(f32::from(f.rgba[i + c]) / 255.0)).collect();
                let px = img.pixel(x, y);
                for c in 0..3 {
                    let want = m[c][0] * lin[0] + m[c][1] * lin[1] + m[c][2] * lin[2];
                    assert!((px[c] - want).abs() < 1e-6, "({x},{y}) channel {c}");
                }
                assert_eq!(px[3], 1.0);
            }
        }
        let white = frame_to_image(&frame(2, 2, |_, _| [255, 255, 255])).unwrap();
        assert!((white.pixel(1, 1)[0] - 1.0).abs() < 1e-3);
        let bad = Frame { width: 3, height: 3, rgba: vec![0; 5] };
        assert!(frame_to_image(&bad).is_none());
    }

    #[test]
    fn the_rate_counter_measures_one_second_windows() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut r = RateCounter::default();
        assert_eq!(r.rate(ms(0)), 0.0);
        for n in 0..=30u64 {
            r.tick(ms(n * 1000 / 30 + 1));
        }
        let rate = r.rate(ms(1100));
        assert!((rate - 30.0).abs() < 1.5, "{rate}");
        assert_eq!(r.rate(ms(5000)), 0.0, "a stopped stream reads 0");
    }

    #[test]
    fn the_status_line_names_the_three_rates() {
        assert_eq!(rates_line(30.0, 29.6, 30.2), "30 fps capture \u{b7} 30 fps view \u{b7} 30 fps scopes");
        assert_eq!(rates_line(60.0, 30.0, 0.0), "60 fps capture \u{b7} 30 fps view");
    }

    #[test]
    fn the_thumbnail_is_refreshed_at_a_lower_rate_than_the_picture() {
        let provider = TestProvider::default();
        let shared = Shared::new();
        // A loaded CI machine may take longer than 200 ms between two publishes.
        shared.thumb_every_ms.store(60_000, Ordering::Relaxed);
        let (_, live, _) = graph();
        let f = frame(8, 8, |_, _| [1, 2, 3]);
        publish(&shared, &provider, generated_image(live), f.clone());
        let first = shared.thumb.lock().unwrap().as_ref().unwrap().generation;
        publish(&shared, &provider, generated_image(live), f.clone());
        assert_eq!(shared.thumb.lock().unwrap().as_ref().unwrap().generation, first, "no new thumbnail within 200 ms");
        shared.thumb_wanted.store(false, Ordering::Relaxed);
        *shared.thumb_at.lock().unwrap() = None;
        publish(&shared, &provider, generated_image(live), f);
        assert_eq!(shared.thumb.lock().unwrap().as_ref().unwrap().generation, first, "a webcam needs none");
    }

    #[test]
    fn region_is_normalised_clamped_and_crops_pixels() {
        assert_eq!(Region::from_drag([0.8, 0.9], [0.2, 0.1]), Some(Region { x0: 0.2, y0: 0.1, x1: 0.8, y1: 0.9 }));
        let r = Region::from_drag([-3.0, 0.5], [2.0, 0.75]).unwrap();
        assert_eq!((r.x0, r.x1), (0.0, 1.0));
        assert_eq!(Region::from_drag([0.5, 0.5], [0.5, 0.9]), None, "a click or a line is no region");
        assert_eq!(norm_point([150.0, 5.0], [100.0, 10.0], [100.0, 50.0]), [0.5, 0.0]);
        let f = frame(10, 10, |x, y| [x as u8 * 10, y as u8 * 10, 0]);
        let rect = Region { x0: 0.2, y0: 0.5, x1: 0.6, y1: 1.0 }.pixel_rect(10, 10);
        let c = reduce_rect(&f, rect, 4096).unwrap();
        assert_eq!((c.width, c.height), (4, 5));
        assert_eq!(&c.rgba[..3], &[20, 50, 0]);
        assert_eq!(&c.rgba[c.rgba.len() - 4..c.rgba.len() - 1], &[50, 90, 0]);
        // Crop reaches the graph: the published picture has the cropped size.
        let provider = TestProvider::default();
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
