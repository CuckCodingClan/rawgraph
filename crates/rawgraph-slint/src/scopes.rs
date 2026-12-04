//! Scopes panel data flow: waveform, RGB parade, vectorscope and histogram pictures made
//! from the display-transformed frame by the UI-free `rawgraph-scope-prep`.
//!
//! The render worker hands every finished frame to [`submit`]. A separate thread keeps only
//! the newest one (latest wins), analyses it quickly (every 2nd pixel) while frames keep
//! arriving and once more with every pixel after [`IDLE`] without a new frame, and sets the
//! images through the Slint event loop. Pixels are premultiplied RGBA8, which is what
//! `rawgraph-scope-prep` produces.

use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rawgraph_scope_prep::render::histogram_to_rgba;
use rawgraph_scope_prep::{
    analyze_panes, readout, PrepareSettings, PreparedScopes, PreparedTrace, VECTORSCOPE_SIZE,
};
use rawgraph_scopes::{vectorscope_bin, vectorscope_targets, DisplayImage};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::MainWindow;

/// Quiet time after the last frame before the full-resolution pass runs.
pub const IDLE: Duration = Duration::from_millis(250);
/// Pixel sampling step while frames keep arriving.
pub const FAST_STEP: usize = 2;
/// Raster size of the histogram picture.
pub const HISTOGRAM_SIZE: (usize, usize) = (256, 128);

// ---- pure: pixels ---------------------------------------------------------------------

/// Premultiplied RGBA8 picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Raw {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl Raw {
    fn from_trace(t: &PreparedTrace) -> Option<Raw> {
        (t.width > 0 && t.height > 0 && t.rgba.len() == t.width * t.height * 4)
            .then(|| Raw { width: t.width, height: t.height, rgba: t.rgba.clone() })
    }

    /// Premultiplied buffer for `Image::from_rgba8_premultiplied`.
    pub fn to_buffer(&self) -> SharedPixelBuffer<Rgba8Pixel> {
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&self.rgba, self.width as u32, self.height as u32)
    }
}

/// Planes side by side (the parade). `None` when empty or when sizes disagree.
pub fn hconcat(traces: &[PreparedTrace]) -> Option<Raw> {
    let height = traces.first()?.height;
    if height == 0 || traces.iter().any(|t| t.height != height || t.width == 0 || t.rgba.len() != t.width * height * 4) {
        return None;
    }
    let width: usize = traces.iter().map(|t| t.width).sum();
    let mut out = vec![0u8; width * height * 4];
    let mut x0 = 0;
    for t in traces {
        let row = t.width * 4;
        for y in 0..height {
            let dst = (y * width + x0) * 4;
            out[dst..dst + row].copy_from_slice(&t.rgba[y * row..(y + 1) * row]);
        }
        x0 += t.width;
    }
    Some(Raw { width, height, rgba: out })
}

/// Centres of the six 75 % vectorscope targets as fractions (x, y) of the scope picture,
/// y down, matching how the prepared 256 x 256 vectorscope is laid out.
pub fn target_positions() -> Vec<(f32, f32)> {
    let size = VECTORSCOPE_SIZE;
    vectorscope_targets()
        .iter()
        .map(|&(_, cb, cr)| {
            let (x, y) = vectorscope_bin(cb * 0.75, cr * 0.75, size);
            ((x as f32 + 0.5) / size as f32, (y as f32 + 0.5) / size as f32)
        })
        .collect()
}

/// Everything one analysis produces for the panel.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Frame {
    pub waveform: Option<Raw>,
    pub parade: Option<Raw>,
    pub vectorscope: Option<Raw>,
    pub histogram: Option<Raw>,
    pub readout: String,
}

/// Short readout line: clipping (only the shares when something clips) and mean saturation.
pub fn readout_text(p: &PreparedScopes) -> String {
    let mut parts = Vec::new();
    match &p.clipping {
        Some(stats) => {
            let spans = readout::clip_spans(stats, true);
            parts.push(if spans.is_empty() { "no clipping".to_owned() } else { format!("clip {}", readout::spans_text(&spans)) });
        }
        None => {}
    }
    if let Some(sat) = p.mean_saturation {
        parts.push(readout::spans_text(&readout::saturation_spans(sat, false)));
    }
    parts.join(" \u{b7} ")
}

pub fn frame_from(p: &PreparedScopes) -> Frame {
    let histogram = p.histogram.as_ref().map(|h| {
        let (width, height) = HISTOGRAM_SIZE;
        Raw { width, height, rgba: histogram_to_rgba(&h.r, &h.g, &h.b, &h.luma, width, height, true, false, 1.0) }
    });
    Frame {
        waveform: p.waveform.as_ref().and_then(Raw::from_trace),
        parade: p.parade_traces().and_then(hconcat),
        vectorscope: p.vectorscope.as_ref().and_then(Raw::from_trace),
        histogram,
        readout: readout_text(p),
    }
}

/// Analyse `image` with pixel step `step` and convert everything for the panel.
pub fn build_frame(image: &DisplayImage, step: usize) -> Frame {
    let settings = PrepareSettings { step: step.max(1), ..Default::default() };
    frame_from(&analyze_panes(image, &settings, false))
}

// ---- pure: latest-wins scheduler -----------------------------------------------------

/// What the scope thread should do next.
#[derive(Debug, PartialEq)]
pub enum Poll<T> {
    /// Analyse `item` with this sampling step.
    Run { item: Arc<T>, step: usize },
    /// Nothing to do before this instant (the idle refinement is due then).
    WaitUntil(Instant),
    /// Nothing to do until the next submit.
    Idle,
}

/// Keeps only the newest item; each one is first run at [`FAST_STEP`], and once at step 1
/// after [`IDLE`] without a newer one.
#[derive(Debug)]
pub struct Scheduler<T> {
    pending: Option<Arc<T>>,
    current: Option<Arc<T>>,
    refine_at: Option<Instant>,
}

impl<T> Default for Scheduler<T> {
    fn default() -> Self {
        Self { pending: None, current: None, refine_at: None }
    }
}

impl<T> Scheduler<T> {
    pub fn submit(&mut self, item: T) {
        self.pending = Some(Arc::new(item));
        self.refine_at = None;
    }

    pub fn poll(&mut self, now: Instant) -> Poll<T> {
        if let Some(item) = self.pending.take() {
            self.current = Some(item.clone());
            self.refine_at = Some(now + IDLE);
            return Poll::Run { item, step: FAST_STEP };
        }
        match (self.refine_at, &self.current) {
            (Some(at), Some(item)) if now >= at => {
                let item = item.clone();
                self.refine_at = None;
                Poll::Run { item, step: 1 }
            }
            (Some(at), Some(_)) => Poll::WaitUntil(at),
            _ => Poll::Idle,
        }
    }
}

// ---- thread + Slint ------------------------------------------------------------------

struct Shared {
    state: Mutex<Scheduler<DisplayImage>>,
    wake: Condvar,
}

static HANDLE: OnceLock<Arc<Shared>> = OnceLock::new();

/// Hand the newest display-transformed frame to the scopes (latest wins). Cheap; call it
/// from the render worker. Does nothing before [`init`].
pub fn submit(image: DisplayImage) {
    if let Some(shared) = HANDLE.get() {
        shared.state.lock().unwrap_or_else(|e| e.into_inner()).submit(image);
        shared.wake.notify_one();
    }
}

/// Start the scope thread and set the static graticule data. Call once with the window.
pub fn init(ui: &MainWindow) {
    let targets = target_positions();
    ui.set_scope_target_x(ModelRc::new(VecModel::from(targets.iter().map(|t| t.0).collect::<Vec<f32>>())));
    ui.set_scope_target_y(ModelRc::new(VecModel::from(targets.iter().map(|t| t.1).collect::<Vec<f32>>())));

    let shared = Arc::new(Shared { state: Mutex::new(Scheduler::default()), wake: Condvar::new() });
    if HANDLE.set(shared.clone()).is_err() {
        return;
    }
    let weak = ui.as_weak();
    std::thread::Builder::new()
        .name("rawgraph-scopes".into())
        .spawn(move || {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let now = Instant::now();
                match state.poll(now) {
                    Poll::Run { item, step } => {
                        drop(state);
                        let frame = build_frame(&item, step);
                        let _ = weak.upgrade_in_event_loop(move |ui| apply(&ui, frame));
                        state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    }
                    Poll::WaitUntil(at) => {
                        state = shared.wake.wait_timeout(state, at.saturating_duration_since(now)).unwrap_or_else(|e| e.into_inner()).0;
                    }
                    Poll::Idle => {
                        state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        })
        .expect("spawn scopes thread");
}

fn image_of(raw: &Option<Raw>) -> Image {
    raw.as_ref().map(|r| Image::from_rgba8_premultiplied(r.to_buffer())).unwrap_or_default()
}

fn apply(ui: &MainWindow, f: Frame) {
    ui.set_scope_waveform(image_of(&f.waveform));
    ui.set_scope_parade(image_of(&f.parade));
    ui.set_scope_vectorscope(image_of(&f.vectorscope));
    ui.set_scope_histogram(image_of(&f.histogram));
    ui.set_scope_readout(f.readout.into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_scopes::patterns;

    fn trace(w: usize, h: usize, fill: u8) -> PreparedTrace {
        PreparedTrace { width: w, height: h, rgba: vec![fill; w * h * 4], edges: Vec::new() }
    }

    #[test]
    fn hconcat_places_planes_left_to_right() {
        let r = hconcat(&[trace(2, 2, 1), trace(3, 2, 2), trace(1, 2, 3)]).unwrap();
        assert_eq!((r.width, r.height, r.rgba.len()), (6, 2, 6 * 2 * 4));
        for y in 0..2 {
            let row: Vec<u8> = (0..6).map(|x| r.rgba[(y * 6 + x) * 4]).collect();
            assert_eq!(row, [1, 1, 2, 2, 2, 3]);
        }
    }

    #[test]
    fn hconcat_rejects_mismatches() {
        assert!(hconcat(&[]).is_none());
        assert!(hconcat(&[trace(2, 2, 0), trace(2, 3, 0)]).is_none());
        let mut bad = trace(2, 2, 0);
        bad.rgba.pop();
        assert!(hconcat(&[bad]).is_none());
        assert!(Raw::from_trace(&trace(0, 4, 0)).is_none());
    }

    #[test]
    fn buffer_keeps_size_and_bytes() {
        let raw = Raw { width: 3, height: 2, rgba: (0..24).collect() };
        let b = raw.to_buffer();
        assert_eq!((b.width(), b.height()), (3, 2));
        assert_eq!(b.as_bytes(), &raw.rgba[..]);
    }

    #[test]
    fn targets_are_inside_the_picture() {
        let t = target_positions();
        assert_eq!(t.len(), 6);
        assert!(t.iter().all(|&(x, y)| (0.0..1.0).contains(&x) && (0.0..1.0).contains(&y)));
        // Red has positive Cr: above the centre.
        assert!(t[0].1 < 0.5);
    }

    #[test]
    fn frame_has_all_four_pictures() {
        let img = patterns::color_bars(256, 32, 0.75);
        let f = build_frame(&img, 1);
        assert!(f.waveform.is_some() && f.parade.is_some() && f.vectorscope.is_some());
        let h = f.histogram.unwrap();
        assert_eq!((h.width, h.height, h.rgba.len()), (HISTOGRAM_SIZE.0, HISTOGRAM_SIZE.1, HISTOGRAM_SIZE.0 * HISTOGRAM_SIZE.1 * 4));
        let p = f.parade.unwrap();
        assert_eq!(p.width, 3 * rawgraph_scope_prep::PARADE_COLUMNS);
        assert!(f.readout.contains("sat"), "{}", f.readout);
    }

    #[test]
    fn scheduler_latest_wins_then_refines_when_idle() {
        let t0 = Instant::now();
        let mut s = Scheduler::<u32>::default();
        assert_eq!(s.poll(t0), Poll::Idle);
        s.submit(1);
        s.submit(2);
        s.submit(3);
        // Only the newest survives, at the fast step.
        assert_eq!(s.poll(t0), Poll::Run { item: Arc::new(3), step: FAST_STEP });
        // Quiet period not over yet.
        assert_eq!(s.poll(t0 + IDLE / 2), Poll::WaitUntil(t0 + IDLE));
        // Idle: one full-resolution pass of the same item, then nothing.
        assert_eq!(s.poll(t0 + IDLE), Poll::Run { item: Arc::new(3), step: 1 });
        assert_eq!(s.poll(t0 + IDLE * 2), Poll::Idle);
    }

    #[test]
    fn scheduler_new_frame_cancels_pending_refinement() {
        let t0 = Instant::now();
        let mut s = Scheduler::<u32>::default();
        s.submit(1);
        assert!(matches!(s.poll(t0), Poll::Run { step: FAST_STEP, .. }));
        s.submit(2);
        let t1 = t0 + IDLE / 2;
        assert_eq!(s.poll(t1), Poll::Run { item: Arc::new(2), step: FAST_STEP });
        // The refinement is measured from the newest run.
        assert_eq!(s.poll(t0 + IDLE), Poll::WaitUntil(t1 + IDLE));
        assert_eq!(s.poll(t1 + IDLE), Poll::Run { item: Arc::new(2), step: 1 });
    }
}
