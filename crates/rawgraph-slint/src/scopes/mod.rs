//! Scopes panel data flow: layout, per-slot scope choice and settings (`layout`), analysis on
//! a scope thread (`sched`, `view`), pictures and curves for the panes (`raster`, `freq`) and
//! the Slint glue (`bind`).
//!
//! The render worker hands every finished frame to [`submit`] together with the pixel step it
//! was read back with (through `crate::scope_frame`, which also adds a full-resolution frame of the
//! whole picture once it rests, so the scopes never depend on the viewer's zoom, #160). The scope thread keeps only the newest one (latest wins) and analyses it
//! once at the working resolution chosen in the panel (Full / Half / Quarter); there is no idle
//! refinement. A visible frequency pane (or Full) makes the readback step 1; the other panes
//! then sub-sample that picture to the chosen step, so they look the same with or without it.

// Pure axis-label placement, mirrored by the Slint drawing; kept with its tests as the reference.
#[cfg(test)]
mod axis;
mod bind;
mod freq;
mod layout;
mod raster;
mod sched;
mod view;

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

use rawgraph_scope_prep::analyze_panes_at;
use rawgraph_scopes::DisplayImage;

use layout::{Panel, Resolution};
use sched::{Poll, Scheduler};

pub use bind::{init, refresh_status, set_resample_hook};

static LAST_MS: AtomicU32 = AtomicU32::new(0);
/// Pixel step of the last analysis (the working resolution); 0 before the first one.
static LAST_STEP: AtomicUsize = AtomicUsize::new(0);

/// Pixel step the shown scopes were analysed with (1 = every pixel); 0 before the first analysis.
pub fn last_step() -> usize {
    LAST_STEP.load(Ordering::Relaxed)
}

/// "scopes: all pixels" / "scopes: every 2nd pixel" / "scopes: every 4th pixel"; empty before the first analysis.
pub fn step_label(step: usize) -> String {
    match step {
        0 => String::new(),
        1 => "scopes: all pixels".to_owned(),
        2 => "scopes: every 2nd pixel".to_owned(),
        3 => "scopes: every 3rd pixel".to_owned(),
        n => format!("scopes: every {n}th pixel"),
    }
}

/// Tooltip of the sampling label.
pub const STEP_TIP: &str = "The scopes analyse the whole picture at full resolution, whatever the viewer's zoom (while you drag a slider they follow the viewer's picture and refine when you stop), at the working resolution set in the scopes menu (Full = every pixel, Half = every 2nd, Quarter = every 4th). A visible Frequency scope always measures every pixel.";


/// The scopes show another image than the viewer: `scoped` is the image of the last frame the
/// scopes analysed, `shown` the one the viewer wants now. Nothing analysed yet, or no image in the
/// viewer, is not stale.
pub fn is_stale(scoped: Option<u64>, shown: Option<u64>) -> bool {
    scoped.is_some() && shown.is_some() && scoped != shown
}

/// Milliseconds the scope thread needed for its last analysis (status bar); 0 before the first one.
pub fn last_ms() -> u32 {
    LAST_MS.load(Ordering::Relaxed)
}

/// A frame for the scopes and the pixel step it was already sampled with (1 = every pixel).
pub struct Sampled {
    pub image: DisplayImage,
    pub step: usize,
    /// A full-resolution scope frame: analysed in the scope-frame pool (`scope_frame::in_pool`).
    pub background: bool,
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

/// Pixel step the next frame must be read back with: the working resolution, or 1 while a
/// frequency pane is visible or the resolution is Full (the other panes then sub-sample).
pub fn sample_step() -> usize {
    HANDLE.get().map_or(Resolution::default().step(), |s| s.lock().panel.sample_step())
}

/// Hand the newest display-transformed frame to the scopes (latest wins). Cheap; call it from the
/// render worker. `step` is the sampling step the image was made with (1 for a full picture).
pub fn submit(image: DisplayImage, step: usize) {
    submit_item(Sampled { image, step: step.max(1), background: false });
}

/// [`submit`] for a full-resolution scope frame (`scope_frame`): its analysis runs in the scope-frame
/// pool's few low-priority workers instead of rayon's global pool, which the viewer needs.
pub fn submit_background(image: DisplayImage, step: usize) {
    submit_item(Sampled { image, step: step.max(1), background: true });
}

fn submit_item(item: Sampled) {
    if let Some(shared) = HANDLE.get() {
        shared.lock().sched.submit(item);
        shared.wake.notify_one();
    }
}

/// True when the newest frame was read back coarser than the panel needs now (a frequency pane
/// was chosen or the resolution got finer): the render worker has to make a new one.
fn needs_resample(shared: &Shared) -> bool {
    let inner = shared.lock();
    inner.sched.current().is_some_and(|c| c.step > inner.panel.sample_step())
}

/// Starts the scope thread; `deliver` gets every finished frame (on the scope thread).
fn spawn_thread(shared: Arc<Shared>, deliver: impl Fn(view::Frame) + Send + 'static) {
    std::thread::Builder::new()
        .name("rawgraph-scopes".into())
        .spawn(move || {
            // Last analysis: the panel it was made for, to redraw instead of re-analysing.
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
                match inner.sched.poll() {
                    Poll::Run { item } => {
                        let panel = inner.panel.clone();
                        drop(inner);
                        let started = Instant::now();
                        // Every pane analyses at the working resolution, whatever the readback step.
                        let settings = panel.prepare_settings(panel.step());
                        let prepared = if item.background {
                            crate::scope_frame::in_pool(|| analyze_panes_at(&item.image, &settings, item.step))
                        } else {
                            analyze_panes_at(&item.image, &settings, item.step)
                        };
                        LAST_MS.store(started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32, Ordering::Relaxed);
                        LAST_STEP.store(panel.step().max(1), Ordering::Relaxed);
                        deliver(view::frame_from(&panel, &prepared));
                        cached = Some((panel.clone(), prepared));
                        inner = shared.lock();
                        if let Some((cached_panel, _)) = &cached {
                            if cached_panel != &inner.panel && !bind::needs_reanalysis(cached_panel, &inner.panel) {
                                inner.redraw = true;
                            }
                        }
                    }
                    Poll::Idle => inner = shared.wake.wait(inner).unwrap_or_else(|e| e.into_inner()),
                }
            }
        })
        .expect("spawn scopes thread");
}

#[cfg(test)]
mod label_tests {
    use super::*;

    #[test]
    fn sampling_labels_like_the_egui_app() {
        assert_eq!(step_label(0), "");
        assert_eq!(step_label(1), "scopes: all pixels");
        assert_eq!(step_label(2), "scopes: every 2nd pixel");
        assert_eq!(step_label(4), "scopes: every 4th pixel");
        assert_eq!(step_label(3), "scopes: every 3rd pixel");
    }

    #[test]
    fn scopes_of_another_image_are_stale() {
        assert!(!is_stale(None, Some(1)), "nothing analysed yet");
        assert!(!is_stale(Some(1), Some(1)));
        assert!(is_stale(Some(1), Some(2)), "the viewer moved on");
        assert!(!is_stale(Some(1), None), "the viewer shows nothing: nothing to compare with");
    }
}
