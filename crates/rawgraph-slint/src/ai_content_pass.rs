//! Background pass of the AI content values (#143, part C): persons, faces, closed eyes, sky share
//! and subject brightness of every image whose `ai_read` is below `AI_CONTENT_VERSION`.
//!
//! * LOW priority: one worker thread at below-normal priority, after the content pass (an image
//!   is taken once its `content_read` is current), source picture only (never an edited one).
//! * Waits while the foreground renders (the renderer's pending flag, copied by the 250 ms timer),
//!   before every decode and before every model run.
//! * Every decode goes through `mem_guard` at a long edge of `ai_content::LONG_EDGE` (small faces).
//! * Never starts a download of the AI Mask models: it waits until sky, person and subject model files exist
//!   (the user has used an AI Mask node). The two small face models are fetched by the first analysis.
//! * Pictures go to the models in batches of [`BATCH`]: the engine keeps ONE loaded model, so a batch
//!   switches models five times instead of five times per picture.
//! * Settings: "Analyse people and sky in the background" (`set_enabled`).
//!
//! The worker only computes; the UI timer stores the results in the project and the provider.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use rawgraph_core::{AiContent, ImageId, Small, AI_CONTENT_VERSION, CONTENT_VERSION};
use rawgraph_engine::ai_content::{self, Picture};
use rawgraph_engine::onnx::ModelError;
use rawgraph_engine::CancelToken;
use rawgraph_project::ImageEntry;

use crate::Shared;

/// Pictures per model pass.
pub const BATCH: usize = 6;
/// How often the pending images are looked up (timer ticks of 250 ms).
const SCAN_TICKS: u32 = 16;
/// Pause after a failed batch (offline, damaged model) before the next try.
const RETRY_AFTER: Duration = Duration::from_secs(300);
/// Longest a worker waits for the foreground (a stuck render must not starve it forever).
const MAX_WAIT: Duration = Duration::from_secs(20);

static ENABLED: AtomicBool = AtomicBool::new(true);
/// The foreground is rendering (set by the UI timer).
static BUSY: AtomicBool = AtomicBool::new(false);
static DONE: AtomicUsize = AtomicUsize::new(0);
static TOTAL: AtomicUsize = AtomicUsize::new(0);

/// Settings > "Analyse people and sky in the background".
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Whether the background AI analysis is switched on (the gallery header says when it is not).
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Status bar text while the pass has work: "Analysing people / sky 12 / 805"; empty otherwise.
pub fn status_text() -> String {
    status_label(DONE.load(Ordering::Relaxed), TOTAL.load(Ordering::Relaxed))
}

fn status_label(done: usize, total: usize) -> String {
    if total == 0 || done >= total {
        String::new()
    } else {
        format!("Analysing people / sky {done} / {total}")
    }
}

/// Images that need the pass, in project order: not missing, content values current (the content
/// pass has been there), AI values outdated, not failed before. At most `limit` are returned, with
/// the number of all pending ones.
pub fn select_pending(images: &[ImageEntry], failed: &HashSet<ImageId>, limit: usize) -> (Vec<(ImageId, PathBuf)>, usize) {
    let mut out = Vec::new();
    let mut count = 0;
    for e in images {
        let c = &e.capture;
        if e.missing || c.scan_pending || c.content_read < CONTENT_VERSION || c.ai_read >= AI_CONTENT_VERSION || failed.contains(&e.id) {
            continue;
        }
        count += 1;
        if out.len() < limit {
            out.push((e.id, e.path.clone()));
        }
    }
    (out, count)
}

enum Msg {
    Done { project: String, id: ImageId, content: AiContent },
    Failed { project: String, id: ImageId },
    /// A model could not run (download, load, inference): try again later.
    Backoff,
    /// The job is over (the next one may be sent).
    Finished,
}

struct Job {
    project: String,
    items: Vec<(ImageId, PathBuf)>,
    cancel: CancelToken,
}

/// Waits while the foreground renders; false when `cancel` fired.
fn wait_idle(cancel: &CancelToken) -> bool {
    let started = Instant::now();
    while BUSY.load(Ordering::Relaxed) && !cancel.is_cancelled() && started.elapsed() < MAX_WAIT {
        std::thread::sleep(Duration::from_millis(20));
    }
    !cancel.is_cancelled()
}

/// The neutral decode of one image: as-shot white balance, default display transform, no edits.
fn decode(path: &std::path::Path) -> Result<Picture, String> {
    let loaded = crate::mem_guard::load(path, Some(ai_content::LONG_EDGE)).map_err(|e| e.to_string())?;
    let small = Small::from_image(&loaded.image);
    Picture::new(&loaded.image, small.width, small.height, small.lightness).map_err(|e| e.to_string())
}

fn run_job(job: &Job, tx: &Sender<Msg>) {
    let mut ids = Vec::new();
    let mut pictures = Vec::new();
    for (id, path) in &job.items {
        if !wait_idle(&job.cancel) {
            return;
        }
        match decode(path) {
            Ok(p) => {
                ids.push(*id);
                pictures.push(p);
            }
            Err(e) => {
                eprintln!("AI content: {}: {e}", path.display());
                let _ = tx.send(Msg::Failed { project: job.project.clone(), id: *id });
            }
        }
    }
    if pictures.is_empty() {
        return;
    }
    let pause = || {
        wait_idle(&job.cancel);
    };
    match ai_content::analyse_batch(&pictures, &job.cancel, &pause) {
        Ok(values) => {
            for (id, content) in ids.into_iter().zip(values) {
                let _ = tx.send(Msg::Done { project: job.project.clone(), id, content });
            }
        }
        Err(ModelError::Cancelled) => {}
        Err(ModelError::Failed(m)) => {
            eprintln!("AI content: {m}");
            let _ = tx.send(Msg::Backoff);
        }
    }
}

fn spawn_worker(rx: Receiver<Job>, tx: Sender<Msg>) {
    let _ = std::thread::Builder::new().name("rawgraph-ai-content".into()).spawn(move || {
        crate::idle_preview::lower_priority();
        while let Ok(job) = rx.recv() {
            run_job(&job, &tx);
            let _ = tx.send(Msg::Finished);
        }
    });
}

/// UI-thread side: starts the worker and returns the timer that feeds it and stores its results.
pub fn install(ctx: &Shared) -> slint::Timer {
    let (job_tx, job_rx) = channel::<Job>();
    let (msg_tx, msg_rx) = channel::<Msg>();
    spawn_worker(job_rx, msg_tx);
    let timer = slint::Timer::default();
    let ctx = ctx.clone();
    let mut state = State::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
        let Ok(mut c) = ctx.try_borrow_mut() else { return };
        // A folder scan reads the same disks: a running batch waits for it too.
        BUSY.store(c.renderer.pending() || c.app.gesture || c.folder_sync.progress.snapshot().is_some(), Ordering::Relaxed);
        let c = &mut *c;
        let project = c.app.project.as_ref().map(|p| p.uuid().to_owned());
        if state.project != project || !ENABLED.load(Ordering::Relaxed) {
            state.reset(project.clone());
        }
        let mut stored = false;
        while let Ok(msg) = msg_rx.try_recv() {
            match msg {
                Msg::Done { project: uuid, id, content } => {
                    if Some(&uuid) != project.as_ref() {
                        continue;
                    }
                    if let Some(p) = c.app.project.as_mut() {
                        p.set_ai_content(id, &content);
                    }
                    c.provider.set_ai_content(id, &content);
                    DONE.fetch_add(1, Ordering::Relaxed);
                    stored = true;
                }
                Msg::Failed { project: uuid, id } => {
                    if Some(&uuid) == project.as_ref() {
                        state.failed.insert(id);
                    }
                }
                Msg::Backoff => state.retry_at = Some(Instant::now() + RETRY_AFTER),
                Msg::Finished => state.in_flight = false,
            }
        }
        if stored {
            c.app.touch();
        }
        state.ticks += 1;
        if state.in_flight || state.ticks < SCAN_TICKS || project.is_none() {
            return;
        }
        state.ticks = 0;
        if !ENABLED.load(Ordering::Relaxed) || c.folder_sync.busy || state.retry_at.is_some_and(|t| Instant::now() < t) || !ai_content::mask_models_present() {
            return;
        }
        let (items, pending) = c.app.project.as_ref().map_or((Vec::new(), 0), |p| select_pending(p.images(), &state.failed, BATCH));
        if items.is_empty() {
            DONE.store(0, Ordering::Relaxed);
            TOTAL.store(0, Ordering::Relaxed);
            return;
        }
        TOTAL.store(DONE.load(Ordering::Relaxed) + pending, Ordering::Relaxed);
        state.in_flight = true;
        state.retry_at = None;
        let job = Job { project: project.unwrap_or_default(), items, cancel: state.cancel.clone() };
        if job_tx.send(job).is_err() {
            state.in_flight = false;
        }
    });
    timer
}

struct State {
    project: Option<String>,
    failed: HashSet<ImageId>,
    in_flight: bool,
    ticks: u32,
    retry_at: Option<Instant>,
    cancel: CancelToken,
}

impl Default for State {
    fn default() -> Self {
        // Scan on the first tick that has a project.
        Self { project: None, failed: HashSet::new(), in_flight: false, ticks: SCAN_TICKS, retry_at: None, cancel: CancelToken::new() }
    }
}

impl State {
    /// Another project (or the pass was switched off): stop the running job, forget its progress.
    fn reset(&mut self, project: Option<String>) {
        self.cancel.cancel();
        self.cancel = CancelToken::new();
        self.project = project;
        self.failed.clear();
        self.retry_at = None;
        self.ticks = SCAN_TICKS;
        DONE.store(0, Ordering::Relaxed);
        TOTAL.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::CaptureInfo;

    fn entry(id: u64, content_read: u8, ai_read: u8) -> ImageEntry {
        ImageEntry {
            id: ImageId(id),
            uuid: format!("{id:032x}"),
            path: PathBuf::from(format!("/photos/{id}.arw")),
            content_hash: String::new(),
            file_size: 0,
            modified_unix_ms: None,
            capture: CaptureInfo { content_read, ai_read, ..Default::default() },
            rating: 0,
            flag: rawgraph_project::Flag::None,
            color_label: None,
            keywords: Vec::new(),
            missing: false,
        }
    }

    #[test]
    fn only_images_after_the_content_pass_with_old_ai_values_are_pending() {
        let mut missing = entry(5, CONTENT_VERSION, 0);
        missing.missing = true;
        let images = vec![
            entry(1, CONTENT_VERSION, 0),
            entry(2, 0, 0),
            entry(3, CONTENT_VERSION, AI_CONTENT_VERSION),
            entry(4, CONTENT_VERSION, 0),
            missing,
            entry(6, CONTENT_VERSION, 0),
        ];
        let (items, count) = select_pending(&images, &HashSet::new(), 2);
        assert_eq!((count, items.iter().map(|i| i.0 .0).collect::<Vec<_>>()), (3, vec![1, 4]));
        let failed: HashSet<ImageId> = [ImageId(1)].into_iter().collect();
        let (items, count) = select_pending(&images, &failed, 10);
        assert_eq!((count, items.len()), (2, 2));
        assert_eq!(items[0].1, PathBuf::from("/photos/4.arw"));
        assert_eq!(select_pending(&[], &HashSet::new(), 3), (Vec::new(), 0));
    }

    #[test]
    fn status_text_counts_while_there_is_work() {
        assert_eq!(status_label(12, 805), "Analysing people / sky 12 / 805");
        assert_eq!(status_label(0, 0), "");
        assert_eq!(status_label(805, 805), "");
    }

    #[test]
    fn a_new_project_or_the_switch_cancels_the_running_job() {
        let mut s = State::default();
        let old = s.cancel.clone();
        s.failed.insert(ImageId(3));
        s.retry_at = Some(Instant::now());
        s.reset(Some("p".into()));
        assert!(old.is_cancelled() && !s.cancel.is_cancelled());
        assert!(s.failed.is_empty() && s.retry_at.is_none());
        assert_eq!((s.project.as_deref(), s.ticks), (Some("p"), SCAN_TICKS));
    }

    #[test]
    fn waiting_ends_at_once_when_cancelled() {
        BUSY.store(true, Ordering::Relaxed);
        let cancel = CancelToken::new();
        cancel.cancel();
        let started = Instant::now();
        assert!(!wait_idle(&cancel));
        assert!(started.elapsed() < Duration::from_secs(2));
        BUSY.store(false, Ordering::Relaxed);
        assert!(wait_idle(&CancelToken::new()));
    }
}
