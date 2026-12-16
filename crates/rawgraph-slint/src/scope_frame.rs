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

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use rawgraph_core::{Graph, ImageBuf, ImageId, NodeId};
use rawgraph_engine::{CancelToken, Evaluator, ImageProvider};
use rawgraph_scopes::{DisplayImage, DisplayTransform, ToneMap};

use crate::prefetch::{wait_while_busy, Busy};
use crate::provider::Provider;

/// Quiet time (10 ms steps) after the last frame before the scope frame is made: the picture rests.
const SETTLE_STEPS: usize = 30;

/// How long the thread keeps the decoded full-resolution picture after its last scope frame.
const KEEP_SOURCE: Duration = Duration::from_secs(30);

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

/// Which view the scopes are on and whether they hold its full-resolution frame.
#[derive(Default)]
pub struct State {
    /// View of the scheduled / running / finished scope frame (or of a final live frame).
    key: Option<ScopeKey>,
    /// The scopes hold the full-resolution frame of `key`.
    held: bool,
    cancel: Option<CancelToken>,
}

impl State {
    /// A request for `key` (the viewer's newest view): a running scope frame of another view stops.
    /// Same view (only zoom / pan changed): nothing happens.
    pub fn retarget(&mut self, key: Option<&ScopeKey>) {
        if self.key.as_ref() != key {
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
            }
        }
        decision
    }

    /// The scope frame of `key` made with `token` is done: true when it may still be shown.
    pub fn finish(&mut self, key: &ScopeKey, token: &CancelToken) -> bool {
        let current = self.key.as_ref() == Some(key) && !token.is_cancelled();
        if current {
            self.held = true;
            self.cancel = None;
        }
        current
    }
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

/// Starts the scope-frame thread (low priority; it waits while the viewer renders).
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
            let sampled = run(&job, provider, &busy, &mut eval, &mut source);
            // Full-size intermediates of every node are not kept between rests (hundreds of MB each).
            eval.clear();
            if let Some(sampled) = sampled {
                let mut st = state().lock().unwrap_or_else(PoisonError::into_inner);
                if st.finish(&job.key, &job.cancel) {
                    crate::scopes::submit(sampled.0, sampled.1);
                }
            }
        }
    });
}

/// Makes the scope samples of one job; `None` when cancelled, failed or the size is unknown.
fn run<'a>(job: &Job, provider: &'a Provider, busy: &Busy, eval: &mut Evaluator, source: &mut Option<(u32, crate::provider::SizedProvider<'a>)>) -> Option<(DisplayImage, usize)> {
    let cancelled = || job.cancel.is_cancelled();
    for _ in 0..SETTLE_STEPS {
        if cancelled() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    wait_while_busy(busy, cancelled);
    if cancelled() {
        return None;
    }
    let key = &job.key;
    let edge = edge_of(provider, key.image)?;
    if source.as_ref().is_none_or(|(e, _)| *e != edge) {
        *source = Some((edge, crate::provider::SizedProvider::new(provider, edge)));
    }
    let (_, sized) = source.as_ref()?;
    let img = eval.eval_image(&key.graph, key.node, key.image, sized, &job.cancel).ok()?;
    if cancelled() {
        return None;
    }
    let step = key.step.max(1);
    let display = DisplayTransform { exposure_ev: key.exposure, tone_map: key.tone }.apply(&sample_every(&img, step));
    Some((display, step))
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
        assert!(st.finish(&a, &token));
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
        assert!(!st.finish(&a, &token), "a cancelled frame is never shown");
        assert_eq!(st.live(&b, 2560, Some(6000)), Live::Feed);
        let tb = st.schedule(&b).unwrap();
        assert!(st.finish(&b, &tb));
        // Undo back to the first view: the scopes show b, so a's live frame must be fed again.
        st.retarget(Some(&a));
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
        assert!(st.finish(&new, &token));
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
}
