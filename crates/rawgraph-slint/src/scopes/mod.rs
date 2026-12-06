//! Scopes panel data flow: layout, per-slot scope choice and settings (`layout`), analysis on
//! a scope thread (`sched`, `view`), pictures and curves for the panes (`raster`, `freq`) and
//! the Slint glue (`bind`).
//!
//! The render worker hands every finished frame to [`submit`] together with the pixel step it
//! was sampled with. The scope thread keeps only the newest one (latest wins), analyses it
//! quickly while frames keep arriving and once more with every pixel after `sched::IDLE`. While a
//! frequency pane is visible the step is 1 everywhere ([`sample_step`]).

// Pure axis-label placement, mirrored by the Slint drawing; kept with its tests as the reference.
#[cfg(test)]
mod axis;
mod bind;
mod freq;
mod layout;
mod raster;
mod sched;
mod view;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

use rawgraph_scope_prep::analyze_panes;
use rawgraph_scopes::DisplayImage;

use layout::Panel;
use sched::{Poll, Scheduler};

pub use bind::{init, set_resample_hook};
use sched::FAST_STEP;

static LAST_MS: AtomicU32 = AtomicU32::new(0);

/// Milliseconds the scope thread needed for its last analysis (status bar); 0 before the first one.
pub fn last_ms() -> u32 {
    LAST_MS.load(Ordering::Relaxed)
}

/// A frame for the scopes and the pixel step it was already sampled with (1 = every pixel).
pub struct Sampled {
    pub image: DisplayImage,
    pub step: usize,
}

struct Inner {
    sched: Scheduler<Sampled>,
    panel: Panel,
    redraw: bool,
}

struct Shared {
    inner: Mutex<Inner>,
    wake: Condvar,
}

impl Shared {
    fn new() -> Shared {
        Shared { inner: Mutex::new(Inner { sched: Scheduler::default(), panel: Panel::default(), redraw: false }), wake: Condvar::new() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

static HANDLE: OnceLock<Arc<Shared>> = OnceLock::new();

/// Pixel step the next frame must be sampled with: [`FAST_STEP`], or 1 while a frequency pane is
/// visible (the frequency analysis needs every pixel).
pub fn sample_step() -> usize {
    HANDLE.get().map_or(FAST_STEP, |s| s.lock().panel.sample_step(FAST_STEP))
}

/// Hand the newest display-transformed frame to the scopes (latest wins). Cheap; call it from the
/// render worker. `step` is the sampling step the image was made with (1 for a full picture).
pub fn submit(image: DisplayImage, step: usize) {
    if let Some(shared) = HANDLE.get() {
        shared.lock().sched.submit(Sampled { image, step: step.max(1) });
        shared.wake.notify_one();
    }
}

/// True when the newest frame was sampled coarser than the visible panes need (a frequency pane
/// was just chosen): the render worker has to make a new one.
fn needs_resample(shared: &Shared) -> bool {
    let inner = shared.lock();
    inner.sched.current().is_some_and(|c| c.step > inner.panel.sample_step(FAST_STEP))
}

/// Starts the scope thread; `deliver` gets every finished frame (on the scope thread).
fn spawn_thread(shared: Arc<Shared>, deliver: impl Fn(view::Frame) + Send + 'static) {
    std::thread::Builder::new()
        .name("rawgraph-scopes".into())
        .spawn(move || {
            // Last analysis: (frame pointer, panel). A refinement of a frame that was sampled
            // already (step > 1) with the same panel cannot give a different picture.
            let mut done: Option<(usize, Panel)> = None;
            let mut cached: Option<(Panel, rawgraph_scope_prep::PreparedScopes)> = None;
            let mut inner = shared.lock();
            loop {
                if inner.redraw {
                    inner.redraw = false;
                    if let Some((cached_panel, prepared)) = &cached {
                        if !bind::needs_reanalysis(cached_panel, &inner.panel) {
                            let panel = inner.panel.clone();
                            drop(inner);
                            deliver(view::frame_from(&panel, prepared));
                            inner = shared.lock();
                            continue;
                        }
                    }
                }
                let now = Instant::now();
                let fast = inner.panel.sample_step(FAST_STEP);
                match inner.sched.poll(now, fast) {
                    Poll::Run { item, step } => {
                        let panel = inner.panel.clone();
                        let ptr = Arc::as_ptr(&item) as usize;
                        if step == 1 && item.step > 1 && done.as_ref().is_some_and(|d| d.0 == ptr && d.1 == panel) {
                            continue;
                        }
                        drop(inner);
                        let started = Instant::now();
                        let prepared = analyze_panes(&item.image, &panel.prepare_settings(step), item.step > 1);
                        LAST_MS.store(started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32, Ordering::Relaxed);
                        deliver(view::frame_from(&panel, &prepared));
                        cached = Some((panel.clone(), prepared));
                        done = Some((ptr, panel));
                        inner = shared.lock();
                        if let Some((cached_panel, _)) = &cached {
                            if cached_panel != &inner.panel && !bind::needs_reanalysis(cached_panel, &inner.panel) {
                                inner.redraw = true;
                            }
                        }
                    }
                    Poll::WaitUntil(at) => {
                        inner = shared.wake.wait_timeout(inner, at.saturating_duration_since(now)).unwrap_or_else(|e| e.into_inner()).0;
                    }
                    Poll::Idle => inner = shared.wake.wait(inner).unwrap_or_else(|e| e.into_inner()),
                }
            }
        })
        .expect("spawn scopes thread");
}
