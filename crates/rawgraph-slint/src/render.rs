//! Render worker: the UI thread sends the newest (graph, node, image); the worker drops everything
//! but the latest request and renders it. With a GPU the base is evaluated on the CPU once per
//! image, uploaded, the tail chain and the display transform run on the GPU into a texture, and
//! the UI thread wraps that texture in a `slint::Image` (no pixel copies). Without a GPU, or when
//! the GPU path fails, the picture is evaluated and display-transformed on the CPU.
//! Results come back through the Slint event loop.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, PoisonError};
use std::cell::RefCell;
use std::rc::Rc;
use rawgraph_core::color::DisplayProfile;
use std::time::Instant;

use rawgraph_core::{Graph, ImageId, NodeId};
use rawgraph_engine::{CancelToken, Evaluator, ImageProvider};
use rawgraph_gpu::GpuContext;
use rawgraph_scopes::{DisplayTransform, ToneMap};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

use crate::gpu::{gpu_nodes, gpu_tone, BaseKey, GpuViewer};
use crate::idle_preview::{self, IdlePreview};
use crate::prefetch::{self, Busy, Prefetcher};
use crate::provider::Provider;
use crate::MainWindow;

type ImageSink = Box<dyn Fn(Image)>;
type RenderHook = Rc<dyn Fn()>;
/// Receives the per-node timings of a profiled render on the UI thread (rows, the tail ran on the GPU).
type TimingSink = Rc<dyn Fn(Vec<rawgraph_engine::NodeTiming>, bool)>;
thread_local! {
    static SECONDARY_SINK: RefCell<Option<ImageSink>> = const { RefCell::new(None) };
    static RENDER_HOOK: RefCell<Option<RenderHook>> = const { RefCell::new(None) };
    static FRAME_HOOK: RefCell<Option<RenderHook>> = const { RefCell::new(None) };
    static TIMING_SINK: RefCell<Option<TimingSink>> = const { RefCell::new(None) };
}

/// Per-node CPU timing (graph canvas menu > Debug): the worker profiles each render while it is on.
static NODE_TIMING: AtomicBool = AtomicBool::new(false);

/// Turns per-node profiling on or off; the next render delivers its timings to the timing sink.
pub fn set_node_timing(on: bool) {
    NODE_TIMING.store(on, Ordering::Relaxed);
}

/// Called on the UI thread with the per-node timings of every profiled render (see [`set_node_timing`]):
/// the preview stage when it ran (all CPU), else the full stage (`gpu_tail`: its tail ran on the GPU).
pub fn set_timing_sink(f: impl Fn(Vec<rawgraph_engine::NodeTiming>, bool) + 'static) {
    TIMING_SINK.with(|sink| *sink.borrow_mut() = Some(Rc::new(f)));
}

fn deliver_timings(ui: &slint::Weak<MainWindow>, rows: Option<Vec<rawgraph_engine::NodeTiming>>, gpu_tail: bool) {
    let Some(rows) = rows else { return };
    let _ = ui.upgrade_in_event_loop(move |_| {
        let sink = TIMING_SINK.with(|sink| sink.borrow().clone());
        if let Some(sink) = sink {
            sink(rows, gpu_tail);
        }
    });
}

/// Called on the UI thread after the full picture of the wanted image was shown (not after a zoom-detail
/// frame): the app then asks the renderer to prefetch neighbours and warm previews (`Renderer::warm`).
pub fn set_frame_hook(f: impl Fn() + 'static) {
    FRAME_HOOK.with(|hook| *hook.borrow_mut() = Some(Rc::new(f)));
}

fn run_frame_hook() {
    let hook = FRAME_HOOK.with(|hook| hook.borrow().clone());
    if let Some(hook) = hook {
        hook();
    }
}

/// What the benchmark observer (`bench::driver`) is told, on the UI thread, at the moment the
/// picture is handed to the window.
#[derive(Clone, Debug, PartialEq)]
pub enum Observed {
    /// A picture that is not the graph render was put on screen for the requested `image`:
    /// a warmed viewer-size picture ("proxy cache") or the gallery tile ("thumbnail").
    Placeholder { image: ImageId, source: &'static str },
    /// The fast first render (stage 1) of `image`.
    Preview { image: ImageId },
    /// The full render (stage 2) of `image`; `worker_ms`: from the worker taking the request to the frame being ready.
    Final { image: ImageId, path: Path, worker_ms: u128 },
    /// The render of `image` failed.
    Failed { image: ImageId, text: String },
}

type Observer = Rc<dyn Fn(Observed)>;
thread_local! {
    static OBSERVER: RefCell<Option<Observer>> = const { RefCell::new(None) };
}

/// Installs the observer of automated benchmark runs (UI thread).
pub fn set_observer(f: impl Fn(Observed) + 'static) {
    OBSERVER.with(|o| *o.borrow_mut() = Some(Rc::new(f)));
}

fn observe(event: impl FnOnce() -> Observed) {
    let observer = OBSERVER.with(|o| o.borrow().clone());
    if let Some(observer) = observer {
        observer(event());
    }
}

/// While true `Renderer::warm` does nothing: no neighbour decoding, no warmed previews (the uncached benchmark passes).
static WARM_OFF: AtomicBool = AtomicBool::new(false);
/// Set by `drop_caches`: the worker empties its evaluators and the GPU images before its next request.
static DROP_CACHES: AtomicBool = AtomicBool::new(false);
/// `--dump-frame`: where the next finished frame of the wanted picture is written, and how that went.
static DUMP: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);
type Dumped = (std::path::PathBuf, Result<Path, String>);
static DUMPED: Mutex<Option<Dumped>> = Mutex::new(None);

pub fn set_warm_enabled(on: bool) {
    WARM_OFF.store(!on, Ordering::Relaxed);
}

/// The render worker forgets its decoded and evaluated pictures and the GPU base image (benchmarks).
pub fn drop_caches() {
    DROP_CACHES.store(true, Ordering::SeqCst);
}

/// The next finished full frame of the wanted picture is written to `path` as a PNG (CPU pixels, or
/// the GPU texture read back); see [`take_dumped`].
pub fn request_dump(path: std::path::PathBuf) {
    *DUMPED.lock().unwrap_or_else(PoisonError::into_inner) = None;
    *DUMP.lock().unwrap_or_else(PoisonError::into_inner) = Some(path);
}

/// The result of [`request_dump`] once the frame was written: the path it took.
pub fn take_dumped() -> Option<Dumped> {
    DUMPED.lock().unwrap_or_else(PoisonError::into_inner).take()
}

fn dump_frame(result: &Result<(Frame, Path), String>, viewer: Option<&GpuViewer>, path: &std::path::Path) -> Result<Path, String> {
    let (frame, took) = result.as_ref().map_err(Clone::clone)?;
    let (width, height, pixels) = match frame {
        Frame::Cpu { width, height, pixels, .. } => (*width, *height, pixels.as_bytes().to_vec()),
        Frame::Gpu { width, height, .. } => (*width, *height, viewer.ok_or("no GPU viewer")?.read_last().map_err(|e| e.to_string())?),
    };
    std::fs::write(path, crate::shot::encode_png(width, height, &pixels)).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(*took)
}

fn viewer_profile() -> &'static Mutex<DisplayProfile> {
    static PROFILE: OnceLock<Mutex<DisplayProfile>> = OnceLock::new();
    PROFILE.get_or_init(|| Mutex::new(DisplayProfile::srgb()))
}

static PROFILE_OVERRIDE: AtomicBool = AtomicBool::new(false);

/// While the viewer lives in a window of its own the picture is made for THAT window's display: its profile replaces
/// the main window's. `None` gives the main window's profile back.
pub fn set_viewer_override(p: Option<DisplayProfile>) {
    match p {
        Some(p) => {
            PROFILE_OVERRIDE.store(true, Ordering::SeqCst);
            apply_viewer_profile(p);
        }
        None => {
            if PROFILE_OVERRIDE.swap(false, Ordering::SeqCst) {
                crate::display_profile::renotify();
            }
        }
    }
}

/// The main window's profile (ignored while another window's profile is in use).
pub fn set_viewer_profile(p: DisplayProfile) {
    if !PROFILE_OVERRIDE.load(Ordering::SeqCst) {
        apply_viewer_profile(p);
    }
}

fn apply_viewer_profile(p: DisplayProfile) {
    {
        let mut current = viewer_profile().lock().unwrap_or_else(PoisonError::into_inner);
        // The watcher reports the profile once at start (and on every poll that sees a change):
        // the same profile again must not restart the render that is running.
        if *current == p {
            return;
        }
        *current = p;
    }
    RENDER_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow().as_ref() { hook(); }
    });
}

pub fn set_render_hook(f: impl Fn() + 'static) {
    RENDER_HOOK.with(|hook| *hook.borrow_mut() = Some(Rc::new(f)));
}

#[allow(dead_code)] // Called by the clean-feed window when that branch is integrated.
pub fn set_secondary_sink(f: impl Fn(Image) + 'static) {
    SECONDARY_SINK.with(|sink| *sink.borrow_mut() = Some(Box::new(f)));
}

pub(crate) fn secondary_pixels(profile: Option<&DisplayProfile>, rgba: &[u8]) -> Option<Vec<u8>> {
    profile.map(|p| {
        let mut pixels = rgba.to_vec();
        p.convert_srgb8(&mut pixels);
        pixels
    })
}

/// RGBA8 pixels as a Slint pixel buffer, built on the render worker: the UI thread then only wraps it
/// in an `Image` (no copy). A 10240 px zoom-detail frame is ~270 MB; copying it on the UI thread
/// (`clone_from_slice` in the delivery closure) stalled input for a noticeable moment (#160).
type Pixels = SharedPixelBuffer<Rgba8Pixel>;

fn pixel_buffer(rgba: &[u8], width: u32, height: u32) -> Pixels {
    SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba, width, height)
}

pub struct Request {
    pub generation: u64,
    pub graph: Graph,
    pub node: NodeId,
    pub image: ImageId,
    /// Input port of `node` whose mask is tinted red over the picture (View > Show mask overlay).
    overlay: Option<usize>,
    detail: Option<u32>,
    cancel: CancelToken,
    /// The viewer already shows a warmed picture of this image: the small preview stage is skipped
    /// (it would replace a proxy-size picture with a smaller one).
    warm: bool,
    /// Viewer display exposure (EV): preview and scopes only.
    exposure: f32,
    /// The viewer already shows a full-quality frame of this node and image (only parameters or the
    /// zoom detail changed, e.g. a slider drag): no preview stage either, see `run_preview_stage`.
    full_on_screen: bool,
    /// What the scopes analyse of this request (no zoom, no pan), see `scope_frame`.
    scope: crate::scope_frame::ScopeKey,
}

/// Stage numbers of `accept_stage`: 0 a kept / thumbnail picture, 1 the fast preview, 2 the full render.
const STAGE_FULL: u8 = 2;

/// True when the picture on screen is a full-quality frame of the requested node and image: the
/// request did not switch node or image and the last accepted stage was a full render.
fn full_frame_on_screen(target_changed: bool, shown_stage: u8) -> bool {
    !target_changed && shown_stage >= STAGE_FULL
}

/// Whether the worker makes the small CPU preview (`provider::PreviewProvider`, 1600 px) before the full
/// render. Only for a picture that is not on screen at full quality yet (another image or node, the first
/// frame). A parameter edit of the shown picture (a slider drag) goes straight to the full render: with a
/// preview on every tick the viewer alternated between the soft small preview and the full frame (other
/// pixel size, so the fit scale and zoom-detail logic moved too) and every tick paid for two
/// evaluations (#126). Live Capture frames, Export codec views and zoom-detail renders never get one.
fn run_preview_stage(full_on_screen: bool, warm: bool, live: bool, export_view: bool, detail: Option<u32>) -> bool {
    !full_on_screen && !warm && !live && !export_view && detail.is_none()
}

/// A newer request was made while this one waited or ran its preview stage: its full render would
/// only be replaced, so the worker skips it and takes the newer one from the channel.
fn superseded(latest: u64, generation: u64) -> bool {
    latest != generation
}

/// Everything a finished frame depends on. A request equal to the previous one is dropped: timers
/// (Live Capture frames of another node, the display-profile watcher, the clean feed) asked for the
/// same picture again, and each repeat cancelled the full-resolution render before it finished, so
/// the viewer stayed on the preview and the scopes never got a frame.
#[derive(Clone, PartialEq)]
struct RequestKey {
    graph: Graph,
    node: NodeId,
    image: ImageId,
    /// Changes with every Live Capture frame of `image` (0 for a photo).
    revision: u64,
    profile: DisplayProfile,
    secondary: Option<DisplayProfile>,
    /// Scope sampling step (a frequency scope needs every pixel: a new render).
    step: usize,
    /// Moves when a LUT file was loaded, changed on disk or reloaded (`rawgraph_core::lut::generation`).
    lut: u64,
    /// Settings > Renderer > CPU only (the same picture is made again on the other path).
    cpu_only: bool,
    /// Settings > View tone.
    tone: ToneMap,
    /// Mask overlay port: switching the overlay on or off must render (the mask is a part of the frame).
    overlay: Option<usize>,
    detail: Option<u32>,
    /// Viewer display exposure (EV).
    exposure: f32,
}

impl RequestKey {
    /// What the scopes of this view depend on: everything but the zoom detail, the overlay and the
    /// display profiles, so zoom and pan never change it (#160).
    fn scope_key(&self) -> crate::scope_frame::ScopeKey {
        crate::scope_frame::ScopeKey {
            graph: self.graph.clone(),
            node: self.node,
            image: self.image,
            revision: self.revision,
            tone: self.tone,
            exposure: self.exposure,
            lut: self.lut,
            step: self.step,
        }
    }

    /// What a warmed picture of the same view depends on (see `idle_preview::Key`).
    fn warm_key(&self) -> idle_preview::Key {
        idle_preview::Key {
            graph: self.graph.clone(),
            node: self.node,
            tone: self.tone,
            preview: crate::provider::PROXY,
            revision: self.revision,
            lut: self.lut,
            profile: self.profile.clone(),
            secondary: self.secondary.clone(),
        }
    }
}

/// Node, image and zoom-detail size of the newest request.
type Wanted = Arc<Mutex<Option<(NodeId, ImageId, Option<u32>)>>>;

pub struct Renderer {
    tx: mpsc::Sender<Request>,
    last: Mutex<Option<RequestKey>>,
    provider: Arc<Provider>,
    generation: Arc<AtomicU64>,
    /// Node and image of the newest request (an older frame of the same picture may still be shown).
    wanted: Wanted,
    secondary: Arc<Mutex<Option<DisplayProfile>>>,
    cancel: Mutex<Option<CancelToken>>,
    ui: slint::Weak<MainWindow>,
    stages: Arc<Mutex<(u64, u8)>>,
    /// Newest generation whose frame (or error) was delivered; below `generation` a render is pending.
    delivered: Arc<AtomicU64>,
    detail: std::cell::Cell<Option<u32>>,
    max_texture: u32,
    /// Background decode of the neighbours of the shown image (provider cache).
    prefetch: Prefetcher,
    /// Background viewer-size previews of the images likely to be opened next.
    warm: IdlePreview,
}

/// Whether a finished frame may replace the picture. The newest request always may. An older frame
/// of the SAME node and image may too, but never one older than what is already shown: while a
/// slider is dragged every request is superseded before its frame is done, and dropping every
/// superseded frame showed nothing until the mouse stopped. A frame of another node/image is dropped.
pub fn should_deliver(shown: &AtomicU64, latest: u64, generation: u64, same_target: bool) -> bool {
    same_target && generation <= latest && shown.fetch_max(generation, Ordering::SeqCst) <= generation
}

fn is_new_request(last: Option<&RequestKey>, next: &RequestKey) -> bool {
    last != Some(next)
}

/// One cancel token per target (node, image). A request for another target cancels the old token
/// and gets a new one; a request for the SAME target shares the existing token, so a superseded
/// request of the same picture (slider drag, Live Capture) is left to finish (its frame is still
/// delivered, see `should_deliver`) and a later target change or `clear_target` cancels every one
/// of them, however many were queued.
fn target_token(slot: &Mutex<Option<CancelToken>>, target_changed: bool) -> CancelToken {
    let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
    match slot.as_ref() {
        Some(t) if !target_changed && !t.is_cancelled() => t.clone(),
        _ => {
            if let Some(old) = slot.take() { old.cancel(); }
            let t = CancelToken::new();
            *slot = Some(t.clone());
            t
        }
    }
}

/// A cancelled request that still produced a picture is delivered (the target check on the UI
/// thread drops it when the picture is no longer wanted); a cancelled one that failed is dropped
/// (its error is only "cancelled").
fn drop_after_render<T, E>(cancelled: bool, result: &Result<T, E>) -> bool {
    cancelled && result.is_err()
}

/// Status text of a failed render: engine jargon becomes a plain sentence. The provider's
/// "File not found: <path>" (wrapped by the engine as "could not load image: ...") is shown as is.
pub(crate) fn render_error_text(e: String, viewed: &str) -> String {
    if let Some(at) = e.find("File not found: ") {
        return e[at..].to_owned();
    }
    if e.contains("not part of the collection") {
        return format!("This image is not in the collection of the {viewed} node (outside a Source folder, or filtered out on the way)");
    }
    e
}

/// The image is left out of the viewed node's collection (an information, not an error).
pub(crate) fn is_excluded_text(text: &str) -> bool {
    text.starts_with("This image is not in the collection")
}

fn accept_stage(shown: (u64, u8), generation: u64, stage: u8, same_target: bool) -> bool {
    same_target && (generation, stage) >= shown
}

/// The mask on input `port` of the rendered node as red RGBA8 pixels `(width, height, rgba)` (the
/// luminance of the control image).
fn mask_pixels(eval: &mut Evaluator, req: &Request, port: usize, provider: &dyn ImageProvider) -> Option<(u32, u32, Vec<u8>)> {
    let map = eval.eval_control_image(&req.graph, req.node, port, req.image, provider, &req.cancel).ok().flatten()?;
    let [r, g, b] = rawgraph_core::color::AP1_LUMA;
    let luma: Vec<f32> = map.data().as_chunks::<4>().0.iter().map(|p| r * p[0] + g * p[1] + b * p[2]).collect();
    Some((map.width(), map.height(), crate::overlay::mask_rgba(&luma)))
}

/// After this many GPU failures in a row the worker stays on the CPU.
const MAX_GPU_FAILURES: u32 = 3;

/// Which path made a frame (the status text names it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    Gpu,
    Cpu,
}

static CPU_ONLY: AtomicBool = AtomicBool::new(false);
static GPU_PRESENT: AtomicBool = AtomicBool::new(false);
static TONE: AtomicU8 = AtomicU8::new(TONE_ACES);
/// Viewer display exposure in EV as f32 bits (preview and scopes only; exports never read it).
static EXPOSURE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The viewer bar's display exposure changed: the picture is made again (`viewer::clamp_exposure` applied).
pub fn set_display_exposure(ev: f32) {
    let bits = crate::viewer::clamp_exposure(ev).to_bits();
    if EXPOSURE.swap(bits, Ordering::Relaxed) != bits {
        rerender();
    }
}

pub fn display_exposure() -> f32 {
    f32::from_bits(EXPOSURE.load(Ordering::Relaxed))
}

/// Asks the app for the current view again (the render hook; later on the UI thread, so callers may hold the context).
pub fn rerender() {
    slint::Timer::single_shot(std::time::Duration::ZERO, || {
        let hook = RENDER_HOOK.with(|hook| hook.borrow().clone());
        if let Some(hook) = hook { hook(); }
    });
}

/// The display profile the viewer renders for (the compare reference uses it too).
pub fn current_profile() -> DisplayProfile {
    viewer_profile().lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// View tone indices of the Settings window (0 Clip, 1 Soft highlights, 2 ACES 2.0).
pub const TONE_ACES: u8 = 2;

/// Settings > Renderer: with true the viewer never uses the GPU path.
pub fn set_cpu_only(on: bool) {
    CPU_ONLY.store(on, Ordering::Relaxed);
}

pub fn cpu_only() -> bool {
    CPU_ONLY.load(Ordering::Relaxed)
}

/// True when the render worker has a GPU viewer (false with the software Slint backend).
pub fn gpu_present() -> bool {
    GPU_PRESENT.load(Ordering::Relaxed)
}

/// Settings > View tone (session only): 0 Clip, 1 Soft highlights, 2 ACES 2.0.
pub fn set_tone(index: u8) {
    TONE.store(index.min(TONE_ACES), Ordering::Relaxed);
}

pub fn tone() -> ToneMap {
    tone_of(TONE.load(Ordering::Relaxed))
}

pub fn tone_of(index: u8) -> ToneMap {
    match index {
        0 => ToneMap::Clip,
        1 => ToneMap::SoftHighlights,
        _ => ToneMap::Aces2,
    }
}

/// Counts consecutive GPU failures; a lost device or `MAX_GPU_FAILURES` in a row switches the
/// GPU off for the rest of the session. A success resets the count.
#[derive(Default, Debug)]
pub struct GpuGate {
    failures: u32,
    off: bool,
}

impl GpuGate {
    pub fn usable(&self) -> bool {
        !self.off
    }

    pub fn success(&mut self) {
        self.failures = 0;
    }

    pub fn failure(&mut self, device_lost: bool) {
        self.failures += 1;
        if device_lost || self.failures >= MAX_GPU_FAILURES {
            self.off = true;
        }
    }
}

enum Frame {
    /// A texture rendered on the GPU (`Send`; the `Image` is built on the UI thread).
    Gpu { texture: wgpu::Texture, secondary: Option<wgpu::Texture>, width: u32, height: u32 },
    /// A picture made on the CPU, already in Slint pixel buffers (built on the worker, see [`pixel_buffer`]).
    Cpu { width: u32, height: u32, pixels: Pixels, secondary: Option<Pixels>, note: Option<String>, codec: Option<String> },
}

/// What a viewed Export node shows: the picture after the export's codec.
pub struct ExportFrame {
    pub display: rawgraph_scopes::DisplayImage,
    pub rgba: Vec<u8>,
    /// e.g. "JPEG 92 %, 2048 px", or why the preview is not a real roundtrip.
    pub note: Option<String>,
}

pub const XMP_NO_PREVIEW: &str = "XMP sidecar has no image preview";

/// The picture of `node` when it is an Export node: `Ok(None)` for any other node
/// (show the plain picture), `Err` for XMP (no picture) or a codec that failed.
pub fn export_frame(graph: &Graph, node: NodeId, image: ImageId, buf: &rawgraph_core::ImageBuf, transform: DisplayTransform) -> Result<Option<ExportFrame>, String> {
    let Some(n) = graph.node(node).filter(|n| n.kind == rawgraph_core::NodeKind::Export) else { return Ok(None) };
    let spec = rawgraph_core::export_spec(n, image);
    match rawgraph_batch::codec_preview(buf, &spec, transform) {
        Ok(Some(p)) => {
            let note = p.note.or_else(|| codec_summary(&spec));
            Ok(Some(ExportFrame { rgba: p.image.to_rgba8(), display: p.image, note }))
        }
        Ok(None) => Err(XMP_NO_PREVIEW.into()),
        Err(e) => Err(format!("Export preview: {e}")),
    }
}

/// "JPEG 92 %, 2048 px" for a lossy format with a real roundtrip; "PNG 16-bit raw values" otherwise.
fn codec_summary(spec: &rawgraph_core::ExportSpec) -> Option<String> {
    use rawgraph_core::ExportFileFormat as F;
    let lossy = matches!(spec.format, F::Jpeg | F::Webp | F::Heic) && !(spec.format == F::Webp && spec.webp_lossless);
    let mut parts = Vec::new();
    if lossy {
        parts.push(format!("{} {} %", spec.format.label(), spec.quality));
    } else {
        parts.push(spec.format_label());
    }
    if let Some(s) = crate::export_nodes::size_label(spec.size) {
        parts.push(s);
    }
    Some(parts.join(", "))
}

enum GpuOutcome {
    Frame(Frame),
    /// Evaluation (not the GPU) failed: report it, do not fall back.
    Error(String),
    /// The GPU failed or is unsuitable for this picture: use the CPU for this frame.
    Fallback(String),
}

/// `RAWGRAPH_DEBUG_TIMING=1`: one stderr line per render stage, then the per-node CPU work (slowest first).
fn print_timings(stage: &str, total: std::time::Duration, nodes: Option<&[rawgraph_engine::NodeTiming]>) {
    eprintln!("[timing] {stage}: {:.1} ms", total.as_secs_f32() * 1000.0);
    let mut sorted: Vec<&rawgraph_engine::NodeTiming> = nodes.unwrap_or_default().iter().collect();
    sorted.sort_by_key(|t| std::cmp::Reverse(t.cpu));
    for t in sorted {
        eprintln!("[timing]   node {}: {:.2} ms cpu, {} computed, {} cache hits", t.node.0, t.cpu.as_secs_f32() * 1000.0, t.computed, t.cache_hits);
    }
}

struct Worker {
    eval: Evaluator,
    viewer: Option<GpuViewer>,
    gate: GpuGate,
    secondary_profile: Option<(DisplayProfile, rawgraph_gpu::GpuDisplayProfile)>,
}

impl Worker {
    fn render(&mut self, req: &Request, provider: &dyn ImageProvider, profile: &DisplayProfile, secondary: Option<&DisplayProfile>) -> Result<(Frame, Path), String> {
        let mut note = None;
        // A viewed Export node is shown through its codec: CPU only.
        let export_view = req.graph.node(req.node).is_some_and(|n| n.kind == rawgraph_core::NodeKind::Export);
        if self.viewer.is_some() && self.gate.usable() && !cpu_only() && !export_view {
            match self.render_gpu(req, provider, profile, secondary) {
                GpuOutcome::Frame(f) => {
                    self.gate.success();
                    return Ok((f, Path::Gpu));
                }
                GpuOutcome::Error(e) => return Err(e),
                GpuOutcome::Fallback(reason) => {
                    let lost = self.viewer.as_ref().is_some_and(GpuViewer::device_lost);
                    self.gate.failure(lost);
                    if let Some(v) = self.viewer.as_mut() {
                        v.reset();
                    }
                    eprintln!("GPU path failed, using the CPU for this frame: {reason}");
                    note = Some(format!("GPU failed: {reason}"));
                }
            }
        }
        self.render_cpu(req, provider, note, profile, secondary).map(|f| (f, Path::Cpu))
    }

    fn render_cpu(&mut self, req: &Request, provider: &dyn ImageProvider, note: Option<String>, profile: &DisplayProfile, secondary: Option<&DisplayProfile>) -> Result<Frame, String> {
        let img = self.eval.eval_image(&req.graph, req.node, req.image, provider, &req.cancel).map_err(|e| e.to_string())?;
        // A viewed Export node shows the file as written: no display exposure there.
        let exposure = if req.graph.node(req.node).is_some_and(|n| n.kind == rawgraph_core::NodeKind::Export) { 0.0 } else { req.exposure };
        let transform = DisplayTransform { exposure_ev: exposure, tone_map: tone() };
        // A viewed Export node shows the picture through its export settings.
        let (display, mut rgba, codec) = match export_frame(&req.graph, req.node, req.image, &img, transform)? {
            Some(f) => (f.display, f.rgba, f.note),
            None => {
                let (display, rgba) = transform.apply_with_rgba8(&img);
                (display, rgba, None)
            }
        };
        let (width, height) = (display.width, display.height);
        // Scopes: this whole-picture frame keeps them live unless they hold the full-resolution frame of this view.
        let edge = crate::scope_frame::edge_of(provider, req.image);
        crate::scope_frame::submit_live(&req.scope, width.max(height), edge, || Some((display, 1)));
        let secondary = secondary_pixels(secondary, &rgba).map(|px| pixel_buffer(&px, width, height));
        profile.convert_srgb8(&mut rgba);
        let pixels = pixel_buffer(&rgba, width, height);
        Ok(Frame::Cpu { width, height, pixels, secondary, note, codec })
    }

    fn render_gpu(&mut self, req: &Request, provider: &dyn ImageProvider, profile: &DisplayProfile, secondary: Option<&DisplayProfile>) -> GpuOutcome {
        let Some(viewer) = self.viewer.as_mut() else { return GpuOutcome::Fallback("no GPU".into()) };
        if let Err(e) = viewer.set_profile(profile) { return GpuOutcome::Fallback(e.to_string()); }
        if let Some(p) = secondary {
            if self.secondary_profile.as_ref().is_none_or(|(old, _)| old != p) {
                match viewer.make_profile(p) {
                    Ok(gpu) => self.secondary_profile = Some((p.clone(), gpu)),
                    Err(e) => return GpuOutcome::Fallback(e.to_string()),
                }
            }
        } else { self.secondary_profile = None; }
        let cancel = &req.cancel;
        let plan = match self.eval.plan_tail_gpu(&req.graph, req.node, req.image, provider) {
            Ok(p) => p,
            Err(e) => return GpuOutcome::Error(e.to_string()),
        };
        let key = BaseKey { image: req.image, fingerprint: plan.base_fingerprint };
        if !viewer.has_base(&key) {
            let base = match self.eval.eval_base(&req.graph, &plan, req.image, provider, cancel) {
                Ok(b) => b,
                Err(e) => return GpuOutcome::Error(e.to_string()),
            };
            if let Err(e) = viewer.set_base(key, &base) {
                return GpuOutcome::Fallback(e.to_string());
            }
        }
        // The edge-aware base of a local tone operation is estimated on the CPU and cached by id.
        let mut grids = Vec::with_capacity(plan.ops.len());
        for (i, op) in plan.ops.iter().enumerate() {
            if matches!(op, rawgraph_engine::TailOp::LocalTone { .. }) {
                match self.eval.tail_grid(&req.graph, &plan, i, req.image, provider, cancel) {
                    Ok(g) => grids.push(Some(g)),
                    Err(e) => return GpuOutcome::Error(e.to_string()),
                }
            } else {
                grids.push(None);
            }
        }
        let Some((width, height)) = viewer.base_size() else { return GpuOutcome::Fallback("no base on the GPU".into()) };
        let nodes = match gpu_nodes(&plan.ops, &grids, (width, height)) {
            Ok(n) => n,
            Err(e) => return GpuOutcome::Fallback(e.to_string()),
        };
        match viewer.render(&nodes, req.exposure, gpu_tone(tone())) {
            Ok(texture) => {
                // The scopes get their readback after the frame was handed to the UI (`Worker::gpu_scopes`).
                let secondary = if let Some((_, p)) = self.secondary_profile.as_ref() {
                    match viewer.render_secondary(p) {
                        Ok(texture) => Some(texture),
                        Err(e) => return GpuOutcome::Fallback(e.to_string()),
                    }
                } else { None };
                GpuOutcome::Frame(Frame::Gpu { texture, secondary, width, height })
            }
            Err(e) => GpuOutcome::Fallback(e.to_string()),
        }
    }

    /// SCOPES HOOK (GPU frames): the texture has no CPU copy, so the scopes get the display-encoded
    /// picture of the last `render_gpu` read back at the working resolution (every 1st / 2nd / 4th
    /// pixel), or at every pixel while a frequency scope is visible (it measures the real picture; the
    /// other panes then sub-sample to the working resolution). Called after the frame was posted to the
    /// UI thread, so the readback (a GPU sync) does not delay the picture. Skipped (no readback) while
    /// the scopes hold the full-resolution scope frame of this view (`scope_frame`, #160): a zoom-detail
    /// frame then changes nothing. `long`: the frame's long edge (always the whole picture).
    fn gpu_scopes(&self, req: &Request, long: u32, edge: Option<u32>) {
        let Some(viewer) = self.viewer.as_ref() else { return };
        let step = crate::scopes::sample_step();
        crate::scope_frame::submit_live(&req.scope, long, edge, || match viewer.scope_samples(req.exposure, gpu_tone(tone()), step as u32) {
            Ok(display) => Some((display, step)),
            Err(e) => {
                eprintln!("GPU scope readback failed (scopes not updated for this frame): {e}");
                None
            }
        });
    }
}

/// Least time between two GPU scope readbacks of frames that a newer request already replaces.
const SCOPE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// Whether a GPU frame gets its scope readback: always the newest one (the picture the drag ends on),
/// a superseded one (slider drag) only every `SCOPE_INTERVAL`, so the scopes still move while dragging
/// but the next frame does not wait for a readback per tick.
fn scopes_due(superseded: bool, since_last: std::time::Duration) -> bool {
    !superseded || since_last >= SCOPE_INTERVAL
}

impl Renderer {
    /// `gpu` is the context on the device Slint renders with (see `gpu::GpuSetup`); `None` renders
    /// on the CPU only.
    pub fn spawn(provider: Arc<Provider>, ui: slint::Weak<MainWindow>, gpu: Option<Arc<GpuContext>>) -> Self {
        let max_texture = gpu.as_ref().map_or(8192, |g| g.max_texture_dimension().min(16384));
        let (tx, rx) = mpsc::channel::<Request>();
        GPU_PRESENT.store(gpu.is_some(), Ordering::Relaxed);
        let provider_key = provider.clone();
        let generation = Arc::new(AtomicU64::new(0));
        let latest = generation.clone();
        let wanted: Wanted = Arc::new(Mutex::new(None));
        let shown_gen = Arc::new(AtomicU64::new(0));
        let delivered = shown_gen.clone();
        let wanted_ui = wanted.clone();
        let secondary = Arc::new(Mutex::new(None::<DisplayProfile>));
        let secondary_worker = secondary.clone();
        let ui_request = ui.clone();
        let stage_shown = Arc::new(Mutex::new((0u64, 0u8)));
        let stages_ui = stage_shown.clone();
        // Background work waits while a picture is being made for the user.
        let busy: Busy = {
            let (requested, done) = (generation.clone(), shown_gen.clone());
            Arc::new(move || requested.load(Ordering::SeqCst) > done.load(Ordering::SeqCst))
        };
        let prefetcher = Prefetcher::new(provider_key.clone(), busy.clone());
        // Full-resolution scope frames of the resting picture (#160), capped like the 100 % zoom detail.
        crate::scope_frame::spawn(provider_key.clone(), busy.clone(), max_texture);
        let warm = IdlePreview::new(provider_key.clone(), busy);
        std::thread::Builder::new()
            .name("rawgraph-render".into())
            .spawn(move || {
                let mut worker = Worker { eval: Evaluator::new(), viewer: gpu.map(GpuViewer::new), gate: GpuGate::default(), secondary_profile: None };
                let mut preview_eval = Evaluator::new();
                let debug = std::env::var_os("RAWGRAPH_DEBUG_TIMING").is_some_and(|v| !v.is_empty() && v != "0");
                let mut last_scope: Option<Instant> = None;
                while let Ok(mut req) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        req = newer;
                    }
                    if superseded(latest.load(Ordering::SeqCst), req.generation) {
                        continue;
                    }
                    // Benchmarks (`drop_caches`): start from empty evaluators and no GPU base image.
                    if DROP_CACHES.swap(false, Ordering::SeqCst) {
                        worker.eval = Evaluator::new();
                        preview_eval = Evaluator::new();
                        if let Some(v) = worker.viewer.as_mut() {
                            v.reset();
                        }
                    }
                    let start = Instant::now();
                    let profile = viewer_profile().lock().unwrap_or_else(PoisonError::into_inner).clone();
                    let secondary = secondary_worker.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(crate::display_profile::effective);
                    // A Live Capture frame is small and arrives 30 times a second: no preview stage.
                    let live = provider.revision(req.image) & (1 << 63) != 0;
                    // A viewed Export node is only shown through its codec: no plain preview stage.
                    let export_view = req.graph.node(req.node).is_some_and(|n| n.kind == rawgraph_core::NodeKind::Export);
                    let run_preview = run_preview_stage(req.full_on_screen, req.warm, live, export_view, req.detail);
                    let timed = NODE_TIMING.load(Ordering::Relaxed);
                    preview_eval.set_timing_enabled(debug || (timed && run_preview));
                    let preview_start = Instant::now();
                    let preview = run_preview.then(|| preview_eval.eval_image(&req.graph, req.node, req.image, &crate::provider::PreviewProvider(provider.as_ref()), &req.cancel).ok()).flatten();
                    if debug && run_preview {
                        print_timings("preview", preview_start.elapsed(), preview_eval.timings().as_deref());
                    }
                    if timed && run_preview && !req.cancel.is_cancelled() {
                        deliver_timings(&ui, preview_eval.timings(), false);
                    }
                    if let Some(img) = preview.filter(|_| !req.cancel.is_cancelled()) {
                            let (_, mut rgba) = DisplayTransform { exposure_ev: req.exposure, tone_map: tone() }.apply_with_rgba8(&img);
                            // The clean feed / detached windows get the fast picture too (their own profile), not
                            // only the full stage: otherwise they lag behind the viewer by a whole render.
                            let feed = secondary_pixels(secondary.as_ref(), &rgba);
                            profile.convert_srgb8(&mut rgba);
                            let (w, h) = (img.width(), img.height());
                            let (feed, pixels) = (feed.map(|px| pixel_buffer(&px, w, h)), pixel_buffer(&rgba, w, h));
                            drop(rgba);
                            let (target, key, generation, stages) = (wanted.clone(), (req.node, req.image, req.detail), req.generation, stage_shown.clone());
                            let _ = ui.upgrade_in_event_loop(move |ui| {
                                let same = *target.lock().unwrap_or_else(PoisonError::into_inner) == Some(key);
                                let mut shown = stages.lock().unwrap_or_else(PoisonError::into_inner);
                                if accept_stage(*shown, generation, 1, same) {
                                    *shown = (generation, 1);
                                    if let Some(pixels) = feed {
                                        let image = Image::from_rgba8(pixels);
                                        SECONDARY_SINK.with(|sink| { if let Some(sink) = sink.borrow().as_ref() { sink(image); } });
                                    }
                                    ui.set_photo(Image::from_rgba8(pixels));
                                    crate::workspaces::mirror_viewer_now();
                                    crate::viewer::preview_shown(&ui);
                                    observe(|| Observed::Preview { image: key.1 });
                                }
                            });
                    }
                    // A newer request of the same picture is NOT a reason to skip the full render here: right after a
                    // node switch every slider tick would run the preview again and the full frame would never come.
                    if req.cancel.is_cancelled() { continue; }
                    let full_timed = timed && !run_preview;
                    worker.eval.set_timing_enabled(debug || full_timed);
                    let full_start = Instant::now();
                    let sized = req.detail.map(|size| crate::provider::SizedProvider::new(provider.as_ref(), size));
                    let source: &dyn ImageProvider = sized.as_ref().map_or(provider.as_ref() as &dyn ImageProvider, |s| s);
                    let result = worker.render(&req, source, &profile, secondary.as_ref());
                    if debug {
                        print_timings("full", full_start.elapsed(), worker.eval.timings().as_deref());
                    }
                    // RAWGRAPH_DEBUG_MEM: one line per zoom-detail render (decode vs eval, peak memory).
                    if let Some(sized) = sized.as_ref() {
                        let size = match &result {
                            Ok((Frame::Gpu { width, height, .. } | Frame::Cpu { width, height, .. }, _)) => Some((*width, *height)),
                            Err(_) => None,
                        };
                        let outcome = if req.cancel.is_cancelled() { "cancelled" } else if result.is_ok() { "done" } else { "failed" };
                        let decode = sized.decode_time();
                        crate::mem_diag::log_frame("viewer detail", size, decode, full_start.elapsed().saturating_sub(decode), outcome);
                    }
                    if full_timed && !req.cancel.is_cancelled() {
                        let gpu_tail = matches!(result, Ok((_, Path::Gpu)));
                        deliver_timings(&ui, worker.eval.timings(), gpu_tail);
                    }
                    if drop_after_render(req.cancel.is_cancelled(), &result) { continue; }
                    // `--dump-frame`: write this picture now (the GPU texture is read back before the next render).
                    if result.is_ok() && req.detail.is_none() && !req.cancel.is_cancelled() {
                        let wanted = DUMP.lock().unwrap_or_else(PoisonError::into_inner).take();
                        if let Some(path) = wanted {
                            let written = dump_frame(&result, worker.viewer.as_ref(), &path);
                            *DUMPED.lock().unwrap_or_else(PoisonError::into_inner) = Some((path, written));
                        }
                    }
                    let took = result.as_ref().ok().map(|(_, p)| *p);
                    // The mask overlay is best effort: a mask that cannot be computed shows nothing.
                    let overlay = match (&result, req.overlay) {
                        (Ok(_), Some(port)) => mask_pixels(&mut worker.eval, &req, port, source).map(|(w, h, px)| pixel_buffer(&px, w, h)),
                        _ => None,
                    };
                    if drop_after_render(req.cancel.is_cancelled(), &result) { continue; }
                    let ms = start.elapsed().as_millis();
                    let (gate, shown, target, generation, key) = (latest.clone(), shown_gen.clone(), wanted.clone(), req.generation, (req.node, req.image, req.detail));
                    let viewed = req.graph.node(req.node).map_or("this", |n| n.kind.label());
                    let stages = stage_shown.clone();
                    // Long edge of a GPU frame (always the whole picture, zoom detail or not) for the scope readback.
                    let frame_long = match &result {
                        Ok((Frame::Gpu { width, height, .. }, _)) => Some((*width).max(*height)),
                        _ => None,
                    };
                    let frame_ok = result.is_ok();
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        let same = *target.lock().unwrap_or_else(PoisonError::into_inner) == Some(key);
                        if !should_deliver(&shown, gate.load(Ordering::SeqCst), generation, same) {
                            return;
                        }
                        let full_ok = result.is_ok();
                        if result.is_ok() {
                            let mut shown = stages.lock().unwrap_or_else(PoisonError::into_inner);
                            if !accept_stage(*shown, generation, 2, same) { return; }
                            *shown = (generation, 2);
                            crate::viewer::frame_shown(&ui);
                            ui.set_mask_overlay(overlay.map_or_else(Image::default, Image::from_rgba8));
                            crate::workspaces::mirror_viewer_now();
                        }
                        // A frame replaces an earlier render error, but never another message ("Saved", scan summaries).
                        let had_error = ui.get_status_warn();
                        ui.set_status_warn(false);
                        if result.is_ok() && had_error {
                            ui.set_status(slint::SharedString::default());
                        }
                        match result {
                            Ok((Frame::Gpu { texture, secondary, width, height }, path)) => match Image::try_from(texture) {
                                // Slint keeps this clone of the texture alive while it shows it.
                                Ok(image) => {
                                    if let Some(texture) = secondary {
                                        match Image::try_from(texture) {
                                            Ok(image) => SECONDARY_SINK.with(|sink| { if let Some(sink) = sink.borrow().as_ref() { sink(image); } }),
                                            Err(e) => eprintln!("secondary GPU texture rejected by Slint: {e}"),
                                        }
                                    }
                                    ui.set_photo(image);
                                    crate::workspaces::mirror_viewer_now();
                                    crate::capture::note_view();
                                    crate::statusbar::frame_done(&ui, width, height, path, ms, None, None);
                                }
                                Err(e) => ui.set_status(format!("GPU texture rejected by Slint: {e}").into()),
                            },
                            Ok((Frame::Cpu { width, height, pixels, secondary, note, codec }, path)) => {
                                // The pixel buffers were built on the worker: wrapping them here copies nothing.
                                if let Some(pixels) = secondary {
                                    let image = Image::from_rgba8(pixels);
                                    SECONDARY_SINK.with(|sink| { if let Some(sink) = sink.borrow().as_ref() { sink(image); } });
                                }
                                ui.set_photo(Image::from_rgba8(pixels));
                                crate::workspaces::mirror_viewer_now();
                                crate::capture::note_view();
                                crate::statusbar::frame_done(&ui, width, height, path, ms, note.as_deref(), codec.as_deref());
                            }
                            Err(e) => {
                                // Engine wording ("not part of the collection at node N") is jargon: say what it means.
                                let text = render_error_text(e, viewed);
                                observe(|| Observed::Failed { image: key.1, text: text.clone() });
                                crate::viewer::show_notice(&ui, &text, !is_excluded_text(&text));
                                ui.set_status_warn(true);
                                ui.set_status(text.into());
                            }
                        }
                        // The picture rests: prefetch the neighbours and warm previews (not after a zoom-detail frame).
                        if full_ok && key.2.is_none() {
                            if let Some(path) = took {
                                observe(|| Observed::Final { image: key.1, path, worker_ms: ms });
                            }
                            run_frame_hook();
                        }
                    });
                    // The frame is on its way to the UI thread: now the scope readback (throttled while dragging).
                    let due = scopes_due(superseded(latest.load(Ordering::SeqCst), req.generation), last_scope.map_or(std::time::Duration::MAX, |t| t.elapsed()));
                    if let Some(long) = frame_long.filter(|_| due) {
                        worker.gpu_scopes(&req, long, crate::scope_frame::edge_of(source, req.image));
                        last_scope = Some(Instant::now());
                    }
                    // The newest frame is done, the picture rests: the scopes get a full-resolution frame of the
                    // whole picture in the background (once per view; zoom / pan never start another one, #160).
                    // Not for Live Capture (the picture changes by itself) or an Export codec view (its scopes
                    // show the codec preview).
                    if frame_ok && !live && !export_view && !superseded(latest.load(Ordering::SeqCst), req.generation) {
                        crate::scope_frame::schedule(&req.scope);
                    }
                }
            })
            .expect("spawn render thread");
        Self { tx, last: Mutex::new(None), provider: provider_key, generation, wanted: wanted_ui, secondary, cancel: Mutex::new(None), ui: ui_request, stages: stages_ui, delivered, detail: std::cell::Cell::new(None), max_texture, prefetch: prefetcher, warm }
    }

    /// A requested picture is still being made (status bar "rendering…").
    pub fn pending(&self) -> bool {
        self.generation.load(Ordering::SeqCst) > self.delivered.load(Ordering::SeqCst)
    }

    /// Requests made but not delivered (or superseded) yet, and the warmed viewer pictures
    /// (count, bytes): `RAWGRAPH_DEBUG_MEM`.
    pub fn debug_stats(&self) -> (u64, (usize, usize)) {
        (self.generation.load(Ordering::SeqCst).saturating_sub(self.delivered.load(Ordering::SeqCst)), self.warm.stats())
    }

    #[allow(dead_code)] // Called by the clean-feed window when integrated.
    pub fn set_secondary(&self, profile: Option<DisplayProfile>) {
        *self.secondary.lock().unwrap_or_else(PoisonError::into_inner) = profile;
    }

    /// Forget the last request: the next one renders even when nothing changed (a new window wants the picture).
    pub fn invalidate(&self) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    pub fn detail(&self) -> Option<u32> { self.detail.get() }
    pub fn set_detail(&self, detail: Option<u32>) { self.detail.set(detail); }
    pub fn max_texture(&self) -> u32 { self.max_texture }

    pub fn clear_target(&self) {
        self.detail.set(None);
        crate::scope_frame::retarget(None);
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.wanted.lock().unwrap_or_else(PoisonError::into_inner) = None;
        if let Some(token) = self.cancel.lock().unwrap_or_else(PoisonError::into_inner).take() { token.cancel(); }
        // The cancelled render never delivers: nothing is pending any more.
        self.delivered.fetch_max(self.generation.load(Ordering::SeqCst), Ordering::SeqCst);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_photo(Image::default());
            crate::workspaces::mirror_viewer_now();
            crate::statusbar::frame_cleared(&ui);
            crate::viewer::frame_shown(&ui);
        }
    }

    /// Latest request wins: older queued or running ones are discarded. `overlay`: the input port of
    /// `node` whose mask is tinted red over the picture, if any.
    pub fn request(&self, graph: Graph, node: NodeId, image: ImageId, overlay: Option<usize>) {
        // Compare: the reference pane follows (or pins) the same selection with its own live render.
        crate::compare::follow(&self.provider, &self.ui, &graph, node, image);
        // Pin viewer: the pinned node / image replace the selection (the mask overlay names a port of the
        // selected node, so it is off while another node is shown).
        let (node, image, overlay) = match crate::viewer::pinned_target(&graph, node, image) {
            Some((n, i)) => (n, i, overlay.filter(|_| n == node)),
            None => (node, image, overlay),
        };
        if self.wanted.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|(n, i, _)| *n != node || *i != image) {
            self.detail.set(None);
        }
        let key = RequestKey {
            revision: self.provider.revision(image),
            profile: viewer_profile().lock().unwrap_or_else(PoisonError::into_inner).clone(),
            secondary: self.secondary.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            step: crate::scopes::sample_step(),
            lut: rawgraph_core::lut::generation(),
            cpu_only: cpu_only(),
            tone: tone(),
            overlay,
            detail: self.detail.get(),
            exposure: display_exposure(),
            graph,
            node,
            image,
        };
        {
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            if !is_new_request(last.as_ref(), &key) {
                return;
            }
            *last = Some(key.clone());
        }
        let detail = key.detail;
        let exposure = key.exposure;
        let warm_key = key.warm_key();
        let scope = key.scope_key();
        // Another view stops a running full-resolution scope frame; a zoom / pan request keeps it (#160).
        crate::scope_frame::retarget(Some(&scope));
        let graph = key.graph;
        // Another view (edit, LUT, tone, profile, node): the pictures warmed for the old one are stale.
        self.warm.retarget(&warm_key);
        let mut wanted = self.wanted.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = wanted.as_ref().is_none_or(|(n, i, _)| *n != node || *i != image);
        // Another node of the SAME image (e.g. Source -> White Balance): the picture on screen is still this
        // photo, only less or more edited. Keep it until the new render arrives instead of swapping in the
        // gallery thumbnail or a blank viewer for a moment (#124: the viewer flickered).
        let same_image = wanted.as_ref().is_some_and(|(_, i, _)| *i == image);
        let resolution_changed = wanted.as_ref().is_some_and(|(n, i, d)| *n == node && *i == image && *d != detail);
        *wanted = Some((node, image, detail));
        drop(wanted);
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let cancel = target_token(&self.cancel, changed || resolution_changed);
        // Read before this request touches the stage: a slider tick of the picture on screen skips the preview.
        let full_on_screen = full_frame_on_screen(changed, self.stages.lock().unwrap_or_else(PoisonError::into_inner).1);
        let mut warm = false;
        if changed {
            use slint::Model;
            if let Some(ui) = self.ui.upgrade() {
                crate::viewer::new_target(&ui);
                // The tint belongs to the picture it was computed for.
                ui.set_mask_overlay(Image::default());
                // Warmed pictures are made at 0 EV: not shown while a display exposure is set.
                let warmed = if detail.is_none() && exposure == 0.0 { self.warm.get(&warm_key, image) } else { None };
                if same_image && warmed.is_none() {
                    // Keep the picture (and its size / path / time in the status bar): the render replaces it.
                    *self.stages.lock().unwrap_or_else(PoisonError::into_inner) = (generation, 0);
                    let _ = self.tx.send(Request { generation, graph, node, image, overlay, detail, cancel, warm, exposure, full_on_screen, scope });
                    return;
                }
                // Another picture: the size / path / time of the old one no longer describe it.
                crate::statusbar::frame_cleared(&ui);
                crate::workspaces::mirror_viewer_now();
                // A viewer-size picture made while idle: shown at once (the clean feed and a detached viewer get
                // it too, as with the fast preview stage); the render below refines it.
                let gallery = ui.get_gallery();
                let thumb = (0..gallery.row_count()).filter_map(|i| gallery.row_data(i)).find(|r| r.id as u64 == image.0 && r.has_thumb).map(|r| r.thumb);
                if let Some(px) = warmed {
                    observe(|| Observed::Placeholder { image, source: "proxy cache" });
                    if let Some(feed) = px.feed.as_ref() {
                        let image = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(feed, px.width, px.height));
                        SECONDARY_SINK.with(|sink| { if let Some(sink) = sink.borrow().as_ref() { sink(image); } });
                    }
                    ui.set_photo(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&px.rgba, px.width, px.height)));
                    crate::workspaces::mirror_viewer_now();
                    *self.stages.lock().unwrap_or_else(PoisonError::into_inner) = (generation, 1);
                    warm = true;
                } else if let Some(thumb) = thumb {
                    observe(|| Observed::Placeholder { image, source: "thumbnail" });
                    ui.set_photo(thumb);
                    crate::workspaces::mirror_viewer_now();
                    *self.stages.lock().unwrap_or_else(PoisonError::into_inner) = (generation, 0);
                } else {
                    let weak = self.ui.clone();
                    let target = self.wanted.clone();
                    let stages = self.stages.clone();
                    slint::Timer::single_shot(std::time::Duration::from_millis(150), move || {
                        if *target.lock().unwrap_or_else(PoisonError::into_inner) == Some((node, image, detail)) && *stages.lock().unwrap_or_else(PoisonError::into_inner) < (generation, 0) {
                            if let Some(ui) = weak.upgrade() { ui.set_photo(Image::default()); crate::workspaces::mirror_viewer_now(); }
                        }
                    });
                }
            }
        }
        // A render of the same picture that takes longer than 150 ms shows the Rendering… pill.
        if !changed {
            let (weak, delivered) = (self.ui.clone(), self.delivered.clone());
            slint::Timer::single_shot(std::time::Duration::from_millis(150), move || {
                if delivered.load(Ordering::SeqCst) < generation {
                    if let Some(ui) = weak.upgrade() { crate::viewer::new_target(&ui); }
                }
            });
        }
        let _ = self.tx.send(Request { generation, graph, node, image, overlay, detail, cancel, warm, exposure, full_on_screen, scope });
    }

    /// The picture of the wanted image is on screen and the renderer is idle: decode the neighbours
    /// of `image` in `rows` (gallery order) into the provider cache, then make viewer-size previews
    /// of them, the rows on screen (`visible`) and the rest of the list. `graph` is the graph the viewer
    /// renders (a crop tool shows the picture uncropped, which differs per image: no warming then).
    /// Both generators wait while a picture is requested and stop when the view changes. `previews` is
    /// false when the viewer shows a per-image graph (crop tool): only the decode prefetch runs then.
    pub fn warm(&self, graph: &Graph, node: NodeId, image: ImageId, rows: &[ImageId], visible: std::ops::Range<usize>, previews: bool) {
        if self.pending() || WARM_OFF.load(Ordering::Relaxed) {
            return;
        }
        let neighbours = prefetch::neighbours(rows, image, prefetch::RADIUS);
        self.prefetch.request(self.provider.file_revision(), neighbours);
        // Pinned viewer: `graph` / `node` / `image` are the selection's, not what is shown; nothing to warm.
        if !previews || display_exposure() != 0.0 || crate::viewer::pin().is_pinned() || idle_preview::skipped(graph) || self.provider.revision(image) & (1 << 63) != 0 {
            return;
        }
        let key = idle_preview::Key {
            graph: graph.clone(),
            node,
            tone: tone(),
            preview: crate::provider::PROXY,
            revision: self.provider.file_revision(),
            lut: rawgraph_core::lut::generation(),
            profile: viewer_profile().lock().unwrap_or_else(PoisonError::into_inner).clone(),
            secondary: self.secondary.lock().unwrap_or_else(PoisonError::into_inner).clone(),
        };
        let near = prefetch::neighbours(rows, image, 4);
        let end = visible.end.min(rows.len());
        let shown = &rows[visible.start.min(end)..end];
        let plan = idle_preview::plan_order(image, &near, shown, rows, idle_preview::MAX_IMAGES);
        self.warm.request(key, plan);
    }

    /// Drops every warmed picture and stops the background work (project switch, nothing to show).
    pub fn forget_warm(&self) {
        self.warm.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_gets_a_clear_message() {
        let wrapped = "could not load image: File not found: /pics/a.nef".to_owned();
        assert_eq!(render_error_text(wrapped, "Exposure"), "File not found: /pics/a.nef");
        let text = render_error_text("this image is not part of the collection at node 3".to_owned(), "Source");
        assert!(text.starts_with("This image is not in the collection of the Source node"));
        assert_eq!(render_error_text("boom".to_owned(), "Source"), "boom");
        assert!(is_excluded_text(&text), "an excluded image is a notice, not an error");
        assert!(!is_excluded_text("File not found: /pics/a.nef"));
    }

    #[test]
    fn export_node_shows_the_codec_and_xmp_has_no_picture() {
        let pixels: Vec<f32> = (0..48 * 48).flat_map(|i| {
            let (x, y) = ((i % 48) as f32 / 47.0, (i / 48) as f32 / 47.0);
            [x * 0.9, y * 0.7, 0.5 * (x + y) * if (i % 7) == 0 { 0.2 } else { 1.0 }, 1.0]
        }).collect();
        let buf = rawgraph_core::ImageBuf::from_rgba(48, 48, pixels).unwrap();
        let transform = DisplayTransform { exposure_ev: 0.0, tone_map: ToneMap::Aces2 };
        let (plain, _) = transform.apply_with_rgba8(&buf);
        let mut g = Graph::default();
        let exp = g.add_node(rawgraph_core::NodeKind::Export, [0.0, 0.0]);
        let blur = g.add_node(rawgraph_core::NodeKind::Exposure, [0.0, 0.0]);
        assert!(export_frame(&g, blur, ImageId(1), &buf, transform).unwrap().is_none(), "other nodes show the plain picture");
        g.node_mut(exp).unwrap().set_param("format", ImageId(1), 0.0);
        g.node_mut(exp).unwrap().set_param("quality", ImageId(1), 10.0);
        let jpeg = export_frame(&g, exp, ImageId(1), &buf, transform).unwrap().unwrap();
        assert_ne!(jpeg.display, plain, "JPEG 10 differs from the plain picture");
        assert_eq!(jpeg.rgba.len(), 48 * 48 * 4);
        assert_eq!(jpeg.note.as_deref(), Some("JPEG 10 %"));
        g.node_mut(exp).unwrap().set_param("quality", ImageId(1), 95.0);
        let better = export_frame(&g, exp, ImageId(1), &buf, transform).unwrap().unwrap();
        assert_ne!(better.display, jpeg.display, "the quality setting reaches the frame");
        g.node_mut(exp).unwrap().set_param("format", ImageId(1), 7.0);
        assert_eq!(export_frame(&g, exp, ImageId(1), &buf, transform).err().as_deref(), Some(XMP_NO_PREVIEW));
    }

    #[test]
    fn a_repeated_request_is_dropped_but_any_change_renders() {
        let mut graph = Graph::default();
        let node = graph.add_node(rawgraph_core::NodeKind::Exposure, [0.0, 0.0]);
        let key = RequestKey { graph: graph.clone(), node, image: ImageId(1), revision: 0, profile: DisplayProfile::srgb(), secondary: None, step: 2, lut: 0, cpu_only: false, tone: ToneMap::Aces2, overlay: None, detail: None, exposure: 0.0 };
        assert!(is_new_request(None, &key));
        assert!(!is_new_request(Some(&key), &key.clone()), "same picture again: keep the running render");
        assert!(is_new_request(Some(&key), &RequestKey { detail: Some(5120), ..key.clone() }), "detail has a distinct request key");
        assert!(is_new_request(Some(&key), &RequestKey { image: ImageId(2), ..key.clone() }));
        assert!(is_new_request(Some(&key), &RequestKey { revision: 7, ..key.clone() }), "a new Live Capture frame");
        assert!(is_new_request(Some(&key), &RequestKey { step: 1, ..key.clone() }), "frequency scope needs every pixel");
        assert!(is_new_request(Some(&key), &RequestKey { lut: 3, ..key.clone() }), "a LUT file was loaded or reloaded");
        assert!(is_new_request(Some(&key), &RequestKey { cpu_only: true, ..key.clone() }), "Settings > Renderer changed");
        assert!(is_new_request(Some(&key), &RequestKey { tone: ToneMap::Clip, ..key.clone() }), "Settings > View tone changed");
        assert!(is_new_request(Some(&key), &RequestKey { overlay: Some(2), ..key.clone() }), "the mask overlay switched on");
        assert!(is_new_request(Some(&key), &RequestKey { exposure: 1.5, ..key.clone() }), "the display exposure changed");
        let mut p3 = DisplayProfile::srgb();
        p3.name = "P3".into();
        p3.matrix[0][1] = 0.1;
        assert!(is_new_request(Some(&key), &RequestKey { profile: p3, ..key.clone() }));
        let mut edited = graph;
        edited.node_mut(node).unwrap().set_param("ev", ImageId(1), 1.0);
        assert!(is_new_request(Some(&key), &RequestKey { graph: edited, ..key.clone() }), "an edit");
    }

    #[test]
    fn zoom_and_pan_never_change_what_the_scopes_analyse() {
        let mut graph = Graph::default();
        let node = graph.add_node(rawgraph_core::NodeKind::Exposure, [0.0, 0.0]);
        let key = RequestKey { graph: graph.clone(), node, image: ImageId(1), revision: 0, profile: DisplayProfile::srgb(), secondary: None, step: 2, lut: 0, cpu_only: false, tone: ToneMap::Aces2, overlay: None, detail: None, exposure: 0.0 };
        let scope = key.scope_key();
        for detail in [Some(2560), Some(5120), Some(10240)] {
            assert!(RequestKey { detail, ..key.clone() }.scope_key() == scope, "a zoom-detail request keeps the scope frame");
        }
        assert!(RequestKey { overlay: Some(1), ..key.clone() }.scope_key() == scope, "the mask overlay is not in the scopes");
        assert!(RequestKey { exposure: 1.0, ..key.clone() }.scope_key() != scope, "display exposure reaches the scopes");
        assert!(RequestKey { step: 1, ..key.clone() }.scope_key() != scope, "a frequency scope needs a finer frame");
        assert!(RequestKey { tone: ToneMap::Clip, ..key.clone() }.scope_key() != scope);
        let mut edited = graph;
        edited.node_mut(node).unwrap().set_param("ev", ImageId(1), 1.0);
        assert!(RequestKey { graph: edited, ..key.clone() }.scope_key() != scope, "an edit makes a new scope frame");
    }

    #[test]
    fn no_secondary_profile_produces_no_secondary_pixels() {
        assert!(secondary_pixels(None, &[255, 0, 0, 255]).is_none());
        assert_eq!(secondary_pixels(Some(&DisplayProfile::srgb()), &[255, 0, 0, 255]), Some(vec![255, 0, 0, 255]));
    }

    #[test]
    fn superseded_frames_of_the_same_picture_are_shown_in_order() {
        let shown = AtomicU64::new(0);
        assert!(should_deliver(&shown, 5, 3, true), "a slider drag keeps showing frames");
        assert!(should_deliver(&shown, 5, 4, true));
        assert!(!should_deliver(&shown, 5, 3, true), "never go back to an older frame");
        assert!(!should_deliver(&shown, 6, 5, false), "another image or node is dropped");
        assert!(!should_deliver(&shown, 6, 6, false), "even the newest generation must match the wanted target");
        assert!(should_deliver(&shown, 6, 6, true));
    }

    #[test]
    fn stages_and_cancellation_follow_the_current_request() {
        assert!(accept_stage((3, 0), 3, 1, true));
        assert!(!accept_stage((3, 0), 3, 1, false));
        assert!(accept_stage((3, 1), 3, 2, true));
        assert!(!accept_stage((3, 2), 3, 1, true));
        let slot = Mutex::new(None);
        let first = target_token(&slot, true);
        let second = target_token(&slot, false);
        assert!(!first.is_cancelled(), "same picture: the running render finishes and is delivered");
        for _ in 0..20 { target_token(&slot, false); }
        let third = target_token(&slot, true);
        assert!(first.is_cancelled() && second.is_cancelled(), "another picture: every older render is cancelled, however many were queued");
        assert!(!third.is_cancelled());
        let cleared = slot.lock().unwrap().take().unwrap();
        cleared.cancel();
        assert!(third.is_cancelled());
        assert!(drop_after_render(true, &Err::<(), _>("cancelled")));
        assert!(!drop_after_render(true, &Ok::<_, ()>(1)), "a finished superseded frame is delivered");
        assert!(!drop_after_render(false, &Err::<(), _>("real error")), "a real error is shown");
    }

    #[test]
    fn a_slider_drag_on_the_shown_picture_skips_the_preview_stage() {
        // First frame of a node/image: preview, then full.
        assert!(run_preview_stage(full_frame_on_screen(true, STAGE_FULL), false, false, false, None), "another picture gets the fast preview");
        // Same node and image, full frame on screen: every slider tick goes straight to the full render.
        assert!(!run_preview_stage(full_frame_on_screen(false, STAGE_FULL), false, false, false, None), "no alternating preview / full frames while dragging");
        // Same target but only the preview (or a kept picture) is on screen yet: the preview may still come.
        assert!(run_preview_stage(full_frame_on_screen(false, 1), false, false, false, None));
        assert!(run_preview_stage(full_frame_on_screen(false, 0), false, false, false, None));
        // The old exclusions still hold.
        assert!(!run_preview_stage(false, true, false, false, None), "a warmed picture is on screen");
        assert!(!run_preview_stage(false, false, true, false, None), "Live Capture");
        assert!(!run_preview_stage(false, false, false, true, None), "Export codec view");
        assert!(!run_preview_stage(false, false, false, false, Some(5120)), "zoom-detail render");
    }

    #[test]
    fn a_drag_shows_one_picture_size() {
        // Simulates the stages of a drag: after the first full frame only full frames are accepted, so
        // the picture never drops back to the (smaller) preview and the fit scale stays put.
        let mut shown = (0u64, 0u8);
        let preview = |g: u64| (g, 1u8);
        let full = |g: u64| (g, STAGE_FULL);
        // Selecting the node: preview then full.
        assert!(accept_stage(shown, preview(1).0, preview(1).1, true));
        shown = preview(1);
        assert!(accept_stage(shown, full(1).0, full(1).1, true));
        shown = full(1);
        // Drag ticks 2..=6: no preview stage runs, each full frame is accepted in order.
        for g in 2..=6u64 {
            assert!(!run_preview_stage(full_frame_on_screen(false, shown.1), false, false, false, None));
            assert!(accept_stage(shown, g, STAGE_FULL, true));
            shown = full(g);
        }
        // A late preview of an older tick never replaces a newer full frame.
        assert!(!accept_stage(shown, 5, 1, true));
    }

    #[test]
    fn superseded_requests_and_scope_readbacks() {
        assert!(!superseded(4, 4));
        assert!(superseded(5, 4));
        assert!(scopes_due(false, std::time::Duration::ZERO), "the newest frame always gets scopes");
        assert!(!scopes_due(true, std::time::Duration::from_millis(10)), "a drag tick right after a readback does not wait for another");
        assert!(scopes_due(true, SCOPE_INTERVAL), "the scopes still move while dragging");
        assert!(scopes_due(true, std::time::Duration::MAX), "first frame ever");
    }

    #[test]
    fn gate_switches_off_after_repeated_failures_or_a_lost_device() {
        let mut g = GpuGate::default();
        assert!(g.usable());
        g.failure(false);
        g.failure(false);
        g.success();
        g.failure(false);
        g.failure(false);
        assert!(g.usable(), "a success resets the count");
        g.failure(false);
        assert!(!g.usable());
        let mut lost = GpuGate::default();
        lost.failure(true);
        assert!(!lost.usable());
    }
}
