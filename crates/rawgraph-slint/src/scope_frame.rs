//! High-resolution scope frames (#160): the scopes analyse the WHOLE picture at full resolution,
//! whatever the viewer's zoom or pan.
//!
//! The viewer's own frames (proxy size, or a larger zoom-detail render, which in this app is always
//! the whole picture at a bigger decode, never a crop) keep the scopes live while the picture changes
//! (slider drag). Once the picture rests, a background thread renders a dedicated scope frame of the
//! same view at the image's full resolution (long edge capped by the renderer's texture limit, the
//! same cap as the viewer's 100 % zoom detail) on the CPU and hands it to the scopes. The frame is
//! keyed by [`ScopeKey`], which holds everything the scopes depend on and nothing about zoom or pan,
//! so zooming never starts another one and the scopes stay put.
//!
//! CPU, not the GPU viewer pipeline: the GPU context belongs to the render worker, and a second
//! base at full size would double its texture memory; the CPU path is the reference anyway.
//!
//! UI responsiveness comes first. A full-resolution render (decode, every node at 45 MP) would take
//! every core if it ran on rayon's global pool, which the viewer, the thumbnails and the background
//! passes share, so the next viewer frame and the thumbnails would wait for it. The job therefore runs
//! in its own small pool ([`pool_threads`] workers at the lowest thread priority): every `par_iter` of
//! the engine, the decoder and the scope analysis of that frame stays inside it. And it yields: while
//! the viewer renders or the user interacts (pointer pressed or moved while pressed, wheel, keys), the
//! job does not start, and a running one is cancelled and restarted after the next rest
//! ([`attempt`]). The engine checks the cancel token between nodes, so a preempted job still
//! finishes the node it is in, on the small pool. The evaluator keeps no intermediates (lean mode).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use rawgraph_core::{Graph, ImageBuf, ImageId, NodeId};
use rawgraph_engine::{CancelToken, Evaluator, ImageProvider};
use rawgraph_scopes::{DisplayImage, DisplayTransform, ToneMap};

use crate::prefetch::Busy;
use crate::provider::Provider;

/// Quiet time (10 ms steps) after the last frame or input before the scope frame is made: the picture rests.
const SETTLE_STEPS: usize = 30;

/// How long the thread keeps the decoded full-resolution picture after its last scope frame.
const KEEP_SOURCE: Duration = Duration::from_secs(30);

/// The user counts as interacting this long after a press, release, wheel step, key or drag move.
const INPUT_QUIET: Duration = Duration::from_millis(300);
/// A pointer held down without moving counts as interacting at most this long (a release lost outside
/// the window must not stop the scope frames for good).
const HELD_LIMIT: Duration = Duration::from_secs(10);

/// Everything the scope analysis of a view depends on. No zoom-detail size, no pan, no display
/// profile (the scopes read the display-encoded values before the profile conversion).
#[derive(Clone, PartialEq)]
pub struct ScopeKey {
    pub graph: Graph,
    pub node: NodeId,
    pub image: ImageId,
    /// The provider's revision of `image` (Live Capture frames, rescans).
    pub revision: u64,
    pub tone: ToneMap,
    /// Viewer display exposure (EV).
    pub exposure: f32,
    pub lut: u64,
    /// Scope sampling step the frame is read with (`scopes::sample_step`).
    pub step: usize,
}

/// Long edge of the scope frame: the image's full resolution, capped by the renderer's texture limit
/// (`Renderer::max_texture`: the GPU limit up to 16384, 8192 without a GPU). `None` while the full size
/// is not known yet (nothing decoded).
pub fn scope_edge(full: Option<(u32, u32)>, limit: u32) -> Option<u32> {
    let (w, h) = full?;
    let long = w.max(h);
    (long > 0).then_some(long.min(limit.max(1)))
}

/// What happens to a viewer frame (proxy or zoom detail, always the whole picture) on its way to the scopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Live {
    /// The scopes already hold the full-resolution frame of this view: keep it (zoom / pan).
    Skip,
    /// Feed it: the scopes follow the live picture until the full-resolution frame arrives.
    Feed,
    /// Feed it, and it already has the full resolution: no dedicated scope frame is needed.
    Final,
}

/// Pure decision for a viewer frame of `frame_long` px (long edge). `held`: the scopes hold the
/// full-resolution frame of the same [`ScopeKey`]; `edge`: [`scope_edge`].
pub fn live_frame(held: bool, frame_long: u32, edge: Option<u32>) -> Live {
    if held {
        Live::Skip
    } else if edge.is_some_and(|e| frame_long >= e) {
        Live::Final
    } else {
        Live::Feed
    }
}

/// Every `step`-th pixel in x and y starting at (0, 0), `ceil(w / step)` x `ceil(h / step)`: the
/// pixels the GPU scope readback (`rawgraph_gpu::display_samples`) takes. `step` 0 counts as 1.
pub fn sample_every(img: &ImageBuf, step: usize) -> ImageBuf {
    let step = step.max(1);
    if step == 1 {
        return img.clone();
    }
    let (w, h) = (img.width() as usize, img.height() as usize);
    let (ow, oh) = (w.div_ceil(step), h.div_ceil(step));
    let src = img.data();
    let mut data = Vec::with_capacity(ow * oh * ImageBuf::CHANNELS);
    for y in (0..h).step_by(step) {
        let row = y * w;
        for x in (0..w).step_by(step) {
            let i = (row + x) * ImageBuf::CHANNELS;
            data.extend_from_slice(&src[i..i + ImageBuf::CHANNELS]);
        }
    }
    ImageBuf::from_rgba(ow as u32, oh as u32, data).unwrap_or_else(|| ImageBuf::new(0, 0))
}

/// What the last full-resolution scope frame cost (status bar: "full res 2.4 s (decode 1.6 s)").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cost {
    /// Whole attempt that made the frame: decode, graph eval, display transform, sampling.
    pub total: Duration,
    /// Part of `total` spent decoding the file (zero when the decode of an earlier rest was reused).
    pub decode: Duration,
}

/// Which view the scopes are on and whether they hold its full-resolution frame.
#[derive(Default)]
pub struct State {
    /// View of the scheduled / running / finished scope frame (or of a final live frame).
    key: Option<ScopeKey>,
    /// The scopes hold the full-resolution frame of `key`.
    held: bool,
    cancel: Option<CancelToken>,
    /// Cost of the held scope frame (`None` while none is held, or when a viewer frame already was full resolution).
    cost: Option<Cost>,
}

impl State {
    /// A request for `key` (the viewer's newest view): a running scope frame of another view stops.
    /// Same view (only zoom / pan changed): nothing happens.
    pub fn retarget(&mut self, key: Option<&ScopeKey>) {
        if self.key.as_ref() != key {
            self.cost = None;
            if let Some(c) = self.cancel.take() {
                c.cancel();
            }
            self.key = None;
            self.held = false;
        }
    }

    /// The picture of `key` rests: a token for a new scope frame, or `None` when one for this view
    /// is already scheduled, running or done (exactly one per view).
    pub fn schedule(&mut self, key: &ScopeKey) -> Option<CancelToken> {
        if self.key.as_ref() == Some(key) {
            return None;
        }
        if let Some(c) = self.cancel.take() {
            c.cancel();
        }
        let token = CancelToken::new();
        self.key = Some(key.clone());
        self.held = false;
        self.cost = None;
        self.cancel = Some(token.clone());
        Some(token)
    }

    /// Decides a viewer frame of `key` (see [`live_frame`]) and records the outcome. While the scopes
    /// hold a full-resolution frame, every viewer frame is skipped: one of the same view (zoom / pan)
    /// would only replace it with a coarser picture, and one of another view is a late superseded
    /// slider tick (a new view resets `held` in `retarget` before its frames are rendered).
    pub fn live(&mut self, key: &ScopeKey, frame_long: u32, edge: Option<u32>) -> Live {
        let decision = live_frame(self.held, frame_long, edge);
        match decision {
            Live::Skip | Live::Feed => {}
            Live::Final => {
                // A running scope frame of this view is redundant now.
                if let Some(c) = self.cancel.take() {
                    c.cancel();
                }
                self.key = Some(key.clone());
                self.held = true;
                self.cost = None;
            }
        }
        decision
    }

    /// The scope frame of `key` made with `token` is done: true when it may still be shown.
    pub fn finish(&mut self, key: &ScopeKey, token: &CancelToken, cost: Option<Cost>) -> bool {
        let current = self.key.as_ref() == Some(key) && !token.is_cancelled();
        if current {
            self.held = true;
            self.cancel = None;
            self.cost = cost;
        }
        current
    }

    /// Cost of the full-resolution scope frame the scopes hold, if any.
    pub fn cost(&self) -> Option<Cost> {
        self.cost.filter(|_| self.held)
    }
}

/// Cost of the full-resolution scope frame on screen (status bar, UI thread).
pub fn held_cost() -> Option<Cost> {
    state().lock().unwrap_or_else(PoisonError::into_inner).cost()
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default()))
}

struct Job {
    key: ScopeKey,
    cancel: CancelToken,
}

static JOBS: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();
/// Texture limit of the renderer (`scope_edge`'s cap); set by [`spawn`].
static LIMIT: AtomicU32 = AtomicU32::new(8192);
/// Docked scopes or the scopes window are open: only then is a full-resolution frame worth its cost.
static VISIBLE: AtomicBool = AtomicBool::new(true);

/// Whether any scopes are on screen (UI thread, with every viewer request).
pub fn set_visible(on: bool) {
    VISIBLE.store(on, Ordering::Relaxed);
}

/// The scope-frame edge of `image` now (`None` before its first decode).
pub fn edge_of(provider: &dyn ImageProvider, image: ImageId) -> Option<u32> {
    scope_edge(provider.full_size(image), LIMIT.load(Ordering::Relaxed))
}

/// The viewer asks for `key` (UI thread); `None` = nothing shown.
pub fn retarget(key: Option<&ScopeKey>) {
    state().lock().unwrap_or_else(PoisonError::into_inner).retarget(key);
}

/// Hands a viewer frame of `key` (`frame_long` px long edge) to the scopes unless they hold a
/// full-resolution frame (see [`State::live`]). `make` produces the samples and their step (a GPU readback,
/// or the CPU picture); it runs only when the frame is fed. Render worker thread.
pub fn submit_live(key: &ScopeKey, frame_long: u32, edge: Option<u32>, make: impl FnOnce() -> Option<(DisplayImage, usize)>) {
    // Cheap check first: the readback is not made for a frame the scopes would not take.
    if state().lock().unwrap_or_else(PoisonError::into_inner).held {
        return;
    }
    let Some((image, step)) = make() else { return };
    let mut st = state().lock().unwrap_or_else(PoisonError::into_inner);
    // Decided and submitted under the lock: a scope frame finishing meanwhile is never overwritten.
    if st.live(key, frame_long, edge) != Live::Skip {
        crate::scopes::submit(image, step);
    }
}

/// The picture of `key` rests (render worker, after its newest frame): make its full-resolution
/// scope frame in the background unless one exists or is on the way, or no scopes are open.
pub fn schedule(key: &ScopeKey) {
    if !VISIBLE.load(Ordering::Relaxed) {
        return;
    }
    let Some(cancel) = state().lock().unwrap_or_else(PoisonError::into_inner).schedule(key) else { return };
    if let Some(tx) = JOBS.get() {
        let _ = tx.lock().unwrap_or_else(PoisonError::into_inner).send(Job { key: key.clone(), cancel });
    }
}

/// Starts the scope-frame thread. It waits for a rest (no viewer render, no input), runs the job in the
/// small low-priority pool and gives way again whenever the viewer or the user needs the machine.
pub fn spawn(provider: Arc<Provider>, busy: Busy, limit: u32) {
    LIMIT.store(limit.max(1), Ordering::Relaxed);
    let (tx, rx) = mpsc::channel::<Job>();
    if JOBS.set(Mutex::new(tx)).is_err() {
        return;
    }
    let _ = std::thread::Builder::new().name("rawgraph-scope-frame".into()).spawn(move || {
        crate::idle_preview::lower_priority();
        let provider: &Provider = &provider;
        let mut eval = Evaluator::new();
        // Lean: an upstream full-size result is dropped as soon as its consumer is computed, so one
        // render holds about two full-size pictures at a time instead of one per node.
        eval.set_keep_intermediates(false);
        // The decoded full-resolution source of the last job (one picture; re-decoding a RAW for every
        // rest after a slider drag would cost a second each), per scope-frame edge.
        let mut source: Option<(u32, crate::provider::SizedProvider<'_>)> = None;
        loop {
            let mut job = match rx.recv_timeout(KEEP_SOURCE) {
                Ok(job) => job,
                // Idle: give the full-resolution decode back (a 45 MP RAW is ~700 MB as float RGBA).
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    source = None;
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            // Latest wins.
            while let Ok(newer) = rx.try_recv() {
                job = newer;
            }
            let made = run(&job, provider, &busy, &mut eval, &mut source);
            // Full-size intermediates of every node are not kept between rests (hundreds of MB each).
            eval.clear();
            if let Some((image, step, cost)) = made {
                let mut st = state().lock().unwrap_or_else(PoisonError::into_inner);
                if st.finish(&job.key, &job.cancel, Some(cost)) {
                    crate::scopes::submit_background(image, step);
                }
            }
        }
    });
}

/// Workers of the scope-frame pool on a machine with `cores` logical cores: a quarter of them, at
/// least 1 and at most 4 (2 on 8 cores). Few threads keep the cores, the memory bandwidth and the
/// global rayon pool free for the viewer; more than 4 would only add bandwidth pressure.
pub fn pool_threads(cores: usize) -> usize {
    (cores / 4).clamp(1, 4)
}

/// The small pool of [`pool_threads`] lowest-priority workers; `None` when it could not be built.
fn pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        rayon::ThreadPoolBuilder::new()
            .num_threads(pool_threads(cores))
            .thread_name(|i| format!("rawgraph-scope-pool-{i}"))
            .start_handler(|_| crate::idle_preview::lowest_priority())
            .build()
            .map_err(|e| eprintln!("scope-frame pool not available, using the shared pool: {e}"))
            .ok()
    })
    .as_ref()
}

/// Runs `f` in the scope-frame pool: every rayon `par_*` call inside it (engine, decoder, scope
/// analysis) uses the pool's few low-priority workers instead of the global pool.
pub fn in_pool<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    match pool() {
        Some(p) => p.install(f),
        None => f(),
    }
}

/// Kinds of user input that make the scope frame give way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Press,
    Release,
    /// Pointer moved (counts only while a button is held: a drag).
    Move,
    Wheel,
    Key,
}

/// Time base of the input stamps (ms since the first use; 0 means "never").
fn now_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis().min(u128::from(u64::MAX - 1)) as u64 + 1
}

/// Last input (ms stamp), and since when a pointer button is held (0 = none).
static INPUT_AT: AtomicU64 = AtomicU64::new(0);
static DOWN_AT: AtomicU64 = AtomicU64::new(0);

/// The input `input` happened now (UI thread, from the window event hook).
pub fn note_input(input: Input) {
    let now = now_ms();
    match input {
        Input::Press => {
            DOWN_AT.store(now, Ordering::Relaxed);
            INPUT_AT.store(now, Ordering::Relaxed);
        }
        Input::Release => {
            DOWN_AT.store(0, Ordering::Relaxed);
            INPUT_AT.store(now, Ordering::Relaxed);
        }
        Input::Move => {
            if DOWN_AT.load(Ordering::Relaxed) != 0 {
                INPUT_AT.store(now, Ordering::Relaxed);
            }
        }
        Input::Wheel | Input::Key => INPUT_AT.store(now, Ordering::Relaxed),
    }
}

/// The scope-frame relevant input of a window event, if any.
pub fn input_of(event: &slint::winit_030::winit::event::WindowEvent) -> Option<Input> {
    use slint::winit_030::winit::event::{ElementState, TouchPhase, WindowEvent};
    match event {
        WindowEvent::MouseInput { state: ElementState::Pressed, .. } => Some(Input::Press),
        WindowEvent::MouseInput { state: ElementState::Released, .. } => Some(Input::Release),
        WindowEvent::CursorMoved { .. } => Some(Input::Move),
        WindowEvent::MouseWheel { .. } | WindowEvent::PinchGesture { .. } => Some(Input::Wheel),
        WindowEvent::KeyboardInput { .. } => Some(Input::Key),
        WindowEvent::Touch(t) => Some(match t.phase {
            TouchPhase::Started => Input::Press,
            TouchPhase::Moved => Input::Move,
            TouchPhase::Ended | TouchPhase::Cancelled => Input::Release,
        }),
        _ => None,
    }
}

/// Pure: the user interacts at `now` (ms stamps as [`now_ms`]; 0 = never): an input less than
/// [`INPUT_QUIET`] ago, or a pointer held down for less than [`HELD_LIMIT`].
pub fn interacting(now: u64, input_at: u64, down_at: u64) -> bool {
    let quiet = INPUT_QUIET.as_millis() as u64;
    let held = HELD_LIMIT.as_millis() as u64;
    (input_at != 0 && now.saturating_sub(input_at) < quiet) || (down_at != 0 && now.saturating_sub(down_at) < held)
}

fn interacting_now() -> bool {
    interacting(now_ms(), INPUT_AT.load(Ordering::Relaxed), DOWN_AT.load(Ordering::Relaxed))
}

/// How one attempt at a scope frame ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Attempt<R> {
    Done(R),
    /// The viewer or the user needed the machine: try again after the next rest.
    Preempted,
    /// The job was cancelled (another view), or the render failed.
    Cancelled,
}

/// Runs `work` with a token of its own that is cancelled as soon as `job` is cancelled or
/// `yield_now()` holds (checked every 5 ms by a watcher thread while `work` runs).
pub fn attempt<R>(job: &CancelToken, yield_now: &(dyn Fn() -> bool + Sync), work: impl FnOnce(&CancelToken) -> Option<R>) -> Attempt<R> {
    let token = CancelToken::new();
    let done = AtomicBool::new(false);
    let preempted = AtomicBool::new(false);
    let result = std::thread::scope(|s| {
        s.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                if job.is_cancelled() {
                    token.cancel();
                    break;
                }
                if yield_now() {
                    preempted.store(true, Ordering::Relaxed);
                    token.cancel();
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let r = work(&token);
        done.store(true, Ordering::Relaxed);
        r
    });
    match result {
        _ if job.is_cancelled() => Attempt::Cancelled,
        // Finished before the watcher saw the input: the frame is good.
        Some(r) => Attempt::Done(r),
        None if preempted.load(Ordering::Relaxed) => Attempt::Preempted,
        None => Attempt::Cancelled,
    }
}

/// Makes the scope samples of one job and what they cost; `None` when cancelled, failed or the size
/// is unknown. Preempted attempts start over after the next rest (the decoded source is kept).
fn run<'a>(job: &Job, provider: &'a Provider, busy: &Busy, eval: &mut Evaluator, source: &mut Option<(u32, crate::provider::SizedProvider<'a>)>) -> Option<(DisplayImage, usize, Cost)> {
    let yield_now = || busy() || interacting_now();
    loop {
        // The rest: SETTLE_STEPS quiet steps in a row (no viewer render, no input).
        let mut quiet = 0;
        while quiet < SETTLE_STEPS {
            if job.cancel.is_cancelled() {
                return None;
            }
            quiet = if yield_now() { 0 } else { quiet + 1 };
            std::thread::sleep(Duration::from_millis(10));
        }
        let key = &job.key;
        let edge = edge_of(provider, key.image)?;
        if source.as_ref().is_none_or(|(e, _)| *e != edge) {
            *source = Some((edge, crate::provider::SizedProvider::new(provider, edge)));
        }
        let (_, sized) = source.as_ref()?;
        let started = Instant::now();
        let decode_before = sized.decode_time();
        let outcome = attempt(&job.cancel, &yield_now, |token| {
            in_pool(|| {
                let img = eval.eval_image(&key.graph, key.node, key.image, sized, token).ok()?;
                let step = key.step.max(1);
                let size = (img.width(), img.height());
                Some((DisplayTransform { exposure_ev: key.exposure, tone_map: key.tone }.apply(&sample_every(&img, step)), step, size))
            })
        });
        let total = started.elapsed();
        let decode = sized.decode_time().saturating_sub(decode_before);
        eval.clear();
        let (word, size) = match &outcome {
            Attempt::Done((_, _, size)) => ("done", Some(*size)),
            Attempt::Preempted => ("preempted", None),
            Attempt::Cancelled => ("cancelled", None),
        };
        crate::mem_diag::log_frame("scope full-res", size, decode, total.saturating_sub(decode), word);
        match outcome {
            Attempt::Done((display, step, _)) => return Some((display, step, Cost { total, decode })),
            Attempt::Preempted => continue,
            Attempt::Cancelled => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(image: u64) -> ScopeKey {
        ScopeKey { graph: Graph::default(), node: NodeId(1), image: ImageId(image), revision: 0, tone: ToneMap::Aces2, exposure: 0.0, lut: 0, step: 2 }
    }

    #[test]
    fn the_scope_frame_has_the_full_resolution_up_to_the_texture_limit() {
        assert_eq!(scope_edge(Some((6000, 4000)), 16384), Some(6000), "full resolution, no fixed cap");
        assert_eq!(scope_edge(Some((4000, 6000)), 16384), Some(6000), "portrait: the long edge");
        assert_eq!(scope_edge(Some((12000, 8000)), 8192), Some(8192), "capped by the renderer's texture limit");
        assert_eq!(scope_edge(None, 16384), None, "unknown before the first decode");
        assert_eq!(scope_edge(Some((0, 0)), 16384), None);
    }

    #[test]
    fn viewer_frames_feed_the_scopes_until_the_full_resolution_frame_is_held() {
        assert_eq!(live_frame(false, 2560, Some(6000)), Live::Feed, "proxy frame while dragging");
        assert_eq!(live_frame(false, 5120, Some(6000)), Live::Feed, "zoom detail below full resolution: live only");
        assert_eq!(live_frame(false, 6000, Some(6000)), Live::Final, "zoom detail at full resolution is the scope frame");
        assert_eq!(live_frame(false, 2000, Some(2000)), Live::Final, "a small image: the proxy already is full resolution");
        assert_eq!(live_frame(false, 2560, None), Live::Feed);
        for long in [2560, 5120, 6000] {
            assert_eq!(live_frame(true, long, Some(6000)), Live::Skip, "zoom / pan never replaces the full-resolution frame");
        }
    }

    #[test]
    fn a_rest_makes_exactly_one_scope_frame_per_view() {
        let mut st = State::default();
        let a = key(1);
        st.retarget(Some(&a));
        assert_eq!(st.live(&a, 2560, Some(6000)), Live::Feed);
        let token = st.schedule(&a).expect("first rest of the view");
        assert!(st.schedule(&a).is_none(), "a second rest (zoom-detail frame) makes no second one");
        // Zoom: same view, the request does not cancel it.
        st.retarget(Some(&a));
        assert!(!token.is_cancelled());
        assert!(st.finish(&a, &token, None));
        assert_eq!(st.live(&a, 5120, Some(6000)), Live::Skip, "zoomed detail frame after the scope frame");
        assert_eq!(st.live(&a, 2560, Some(6000)), Live::Skip, "zoomed back out");
        assert!(st.schedule(&a).is_none(), "no new scope frame after zoom / pan");
    }

    #[test]
    fn a_new_view_cancels_the_scope_frame() {
        let mut st = State::default();
        let (a, mut b) = (key(1), key(1));
        b.exposure = 1.0;
        let token = st.schedule(&a).unwrap();
        st.retarget(Some(&b));
        assert!(token.is_cancelled(), "an edit cancels the running scope frame");
        assert!(!st.finish(&a, &token, None), "a cancelled frame is never shown");
        assert_eq!(st.live(&b, 2560, Some(6000)), Live::Feed);
        let tb = st.schedule(&b).unwrap();
        let cost = Cost { total: Duration::from_millis(2400), decode: Duration::from_millis(1600) };
        assert!(st.finish(&b, &tb, Some(cost)));
        assert_eq!(st.cost(), Some(cost), "the status bar shows what the held frame cost");
        // Undo back to the first view: the scopes show b, so a's live frame must be fed again.
        st.retarget(Some(&a));
        assert_eq!(st.cost(), None, "another view: the cost of b's frame is no longer shown");
        assert_eq!(st.live(&a, 2560, Some(6000)), Live::Feed);
        assert!(st.schedule(&a).is_some(), "and a gets its own scope frame again");
        st.retarget(None);
        assert_eq!(st.live(&a, 2560, Some(6000)), Live::Feed);
    }

    #[test]
    fn a_late_frame_of_an_older_view_never_replaces_the_full_resolution_frame() {
        let mut st = State::default();
        let (old, mut new) = (key(1), key(1));
        new.exposure = 0.5;
        st.retarget(Some(&new));
        let token = st.schedule(&new).unwrap();
        assert!(st.finish(&new, &token, None));
        assert_eq!(st.live(&old, 2560, Some(6000)), Live::Skip, "a superseded slider tick finishing late");
    }

    #[test]
    fn a_full_resolution_live_frame_makes_the_scope_frame_redundant() {
        let mut st = State::default();
        let a = key(3);
        let token = st.schedule(&a).unwrap();
        assert_eq!(st.live(&a, 6000, Some(6000)), Live::Final);
        assert!(token.is_cancelled());
        assert!(st.schedule(&a).is_none());
    }

    #[test]
    fn sampling_takes_every_nth_pixel_like_the_gpu_readback() {
        let data: Vec<f32> = (0..5 * 3).flat_map(|i| [i as f32, 0.0, 0.0, 1.0]).collect();
        let img = ImageBuf::from_rgba(5, 3, data).unwrap();
        let s = sample_every(&img, 2);
        assert_eq!((s.width(), s.height()), (3, 2));
        let reds: Vec<f32> = s.data().iter().step_by(4).copied().collect();
        assert_eq!(reds, vec![0.0, 2.0, 4.0, 10.0, 12.0, 14.0]);
        assert_eq!(sample_every(&img, 1), img);
        assert_eq!(sample_every(&img, 0), img);
    }

    #[test]
    fn the_scope_frame_pool_is_a_quarter_of_the_cores() {
        assert_eq!(pool_threads(1), 1);
        assert_eq!(pool_threads(4), 1);
        assert_eq!(pool_threads(8), 2, "2 on 8 cores");
        assert_eq!(pool_threads(16), 4);
        assert_eq!(pool_threads(64), 4, "never more than 4");
        assert_eq!(pool_threads(0), 1);
    }

    #[test]
    fn the_pool_runs_parallel_work_off_the_global_pool() {
        use rayon::prelude::*;
        let names: Vec<String> = in_pool(|| (0..64).into_par_iter().map(|_| std::thread::current().name().unwrap_or("").to_owned()).collect());
        assert!(names.iter().all(|n| n.starts_with("rawgraph-scope-pool-")), "{names:?}");
    }

    #[test]
    fn presses_drags_wheel_and_keys_count_as_interaction_for_a_while() {
        assert!(!interacting(10_000, 0, 0), "no input ever");
        assert!(interacting(10_000, 9_900, 0), "an input 100 ms ago");
        assert!(!interacting(10_000, 9_600, 0), "400 ms of quiet is a rest");
        assert!(interacting(10_000, 5_000, 4_000), "a button held for 6 s (slider gesture)");
        assert!(!interacting(20_000, 5_000, 4_000), "a lost release does not block for good");
    }

    #[test]
    fn a_viewer_request_or_input_during_the_job_preempts_it() {
        let job = CancelToken::new();
        let busy = AtomicBool::new(false);
        let yield_now = || busy.load(Ordering::Relaxed);
        // The viewer gets a request while the job runs: the job's token is cancelled, the job itself not.
        let outcome = attempt(&job, &yield_now, |token| {
            busy.store(true, Ordering::Relaxed);
            for _ in 0..400 {
                if token.is_cancelled() {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Some(1)
        });
        assert_eq!(outcome, Attempt::Preempted);
        assert!(!job.is_cancelled(), "the job restarts after the next rest");
        busy.store(false, Ordering::Relaxed);
        assert_eq!(attempt(&job, &yield_now, |_| Some(7)), Attempt::Done(7), "a quiet attempt finishes");
    }

    #[test]
    fn another_view_cancels_the_job_for_good() {
        let job = CancelToken::new();
        let outcome = attempt(&job, &|| false, |token| {
            job.cancel();
            for _ in 0..400 {
                if token.is_cancelled() {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Some(1)
        });
        assert_eq!(outcome, Attempt::Cancelled);
        assert_eq!(attempt(&job, &|| false, |_| Some(2)), Attempt::Cancelled, "a cancelled job's frame is never used");
    }
}
