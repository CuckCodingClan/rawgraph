//! Background measurement of the content values (#143): once the folder scan has settled, every image
//! whose `content_read` is older than `CONTENT_VERSION` is decoded small and neutral (as-shot white
//! balance, no node edits, long edge 1024 px, the default Aces2 display transform), measured with
//! `rawgraph_core::analyse` and stored (`Project::set_content_stats`, `Provider::set_content`).
//!
//! Two worker threads at low priority take the jobs; every decode goes through the `mem_guard` budget and
//! waits while the viewer renders. The UI thread (`tick`, from the 250 ms timer) plans the work, puts the
//! gallery's visible rows first, collects the results and stores them. Nothing here touches the project
//! from a worker.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rawgraph_core::{analyse, ContentStats, ImageId, Small, CONTENT_EDGE};
use rawgraph_project::ImageEntry;
use rawgraph_scopes::{DisplayTransform, ToneMap};

use crate::app::App;
use crate::prefetch::{wait_while_busy, Busy};
use crate::{Ctx, MainWindow};

/// Images measured at the same time (each decode also waits for the `mem_guard` budget).
pub const MAX_PARALLEL: usize = 2;
/// How often the project is looked at for images that still need measuring.
const PLAN_EVERY: Duration = Duration::from_secs(3);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- pure parts ----

/// The image still has to be measured: not missing, its metadata read, no values of this version yet.
pub fn wants(e: &ImageEntry) -> bool {
    !e.missing && !e.capture.scan_pending && e.capture.needs_content()
}

/// How many images of the open project still need measuring (failed ones included: this is a count
/// of the project, the pass remembers its own failures).
pub fn pending(app: &App) -> usize {
    app.project.as_ref().map_or(0, |p| p.images().iter().filter(|e| wants(e)).count())
}

/// Puts the jobs whose image is a visible gallery row first (in gallery order); the others keep their
/// order (stable sort). `visible` indexes `rows` and is clamped to it.
pub fn prioritise<T>(jobs: &mut [T], id: impl Fn(&T) -> ImageId, rows: &[ImageId], visible: Range<usize>) {
    let end = visible.end.min(rows.len());
    let start = visible.start.min(end);
    let position: HashMap<ImageId, usize> = rows[start..end].iter().enumerate().map(|(i, id)| (*id, i)).collect();
    if position.is_empty() {
        return;
    }
    jobs.sort_by_key(|j| position.get(&id(j)).map_or((1, 0), |p| (0, *p)));
}

/// \"Analysing 120 / 805\"; empty when nothing is being measured.
pub fn status_text(done: usize, total: usize) -> String {
    if total == 0 || done >= total {
        return String::new();
    }
    format!("Analysing {} / {}", crate::statusbar::with_thousands(done), crate::statusbar::with_thousands(total))
}

// ---- the measurement ----

/// The neutral small decode of `path` and its values. Raw files: as-shot white balance, binned to the
/// proxy size without a demosaic where the file allows it; rendered files: decoded and box-shrunk.
fn measure_file(path: &Path) -> Result<ContentStats, String> {
    let loaded = crate::mem_guard::load(path, Some(CONTENT_EDGE)).map_err(|e| e.to_string())?;
    let (_, rgba) = DisplayTransform { exposure_ev: 0.0, tone_map: ToneMap::Aces2 }.apply_with_rgba8(&loaded.image);
    let small = Small::from_rgba8(loaded.image.width(), loaded.image.height(), &rgba);
    if small.is_empty() {
        return Err("empty picture".into());
    }
    Ok(analyse(&small))
}

// ---- workers ----

struct Job {
    id: ImageId,
    path: PathBuf,
    generation: u64,
}

struct Outcome {
    id: ImageId,
    generation: u64,
    stats: Option<ContentStats>,
}

struct Shared {
    queue: Mutex<VecDeque<Job>>,
    wake: Condvar,
    /// Bumped by `reset`: queued jobs and results of an older project are dropped.
    generation: AtomicU64,
    closed: AtomicBool,
    results: Mutex<Vec<Outcome>>,
}

fn work(shared: &Shared, busy: &Busy) {
    crate::idle_preview::lower_priority();
    loop {
        let job = {
            let mut queue = lock(&shared.queue);
            loop {
                if shared.closed.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(job) = queue.pop_front() {
                    break job;
                }
                queue = shared.wake.wait(queue).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let current = || shared.generation.load(Ordering::SeqCst) == job.generation;
        if !current() {
            continue;
        }
        // The viewer's render always wins.
        wait_while_busy(busy, || !current() || shared.closed.load(Ordering::Relaxed));
        if !current() {
            continue;
        }
        let stats = std::panic::catch_unwind(AssertUnwindSafe(|| measure_file(&job.path))).ok().and_then(Result::ok);
        lock(&shared.results).push(Outcome { id: job.id, generation: job.generation, stats });
    }
}

/// The background pass; one per application (a field of `Ctx`).
pub struct Pass {
    shared: Arc<Shared>,
    /// Set from the UI tick: the viewer is rendering or a Controls drag runs.
    busy_flag: Arc<AtomicBool>,
    project: Option<String>,
    /// Images whose decode failed: not tried again in this session.
    failed: HashSet<ImageId>,
    total: usize,
    done: usize,
    last_plan: Option<Instant>,
    view: ViewKey,
}

/// What the queue was last ordered for: (visible range, rows, first row).
type ViewKey = (Range<usize>, usize, Option<ImageId>);

impl Pass {
    pub fn new() -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            generation: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            results: Mutex::new(Vec::new()),
        });
        let busy_flag = Arc::new(AtomicBool::new(false));
        let busy: Busy = {
            let flag = busy_flag.clone();
            Arc::new(move || flag.load(Ordering::Relaxed))
        };
        for n in 0..MAX_PARALLEL {
            let (shared, busy) = (shared.clone(), busy.clone());
            let _ = std::thread::Builder::new().name(format!("rawgraph-content-{n}")).spawn(move || work(&shared, &busy));
        }
        Self { shared, busy_flag, project: None, failed: HashSet::new(), total: 0, done: 0, last_plan: None, view: (0..0, 0, None) }
    }

    /// Drops everything queued or running (another project, no project).
    fn reset(&mut self, project: Option<String>) {
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        lock(&self.shared.queue).clear();
        lock(&self.shared.results).clear();
        self.failed.clear();
        (self.total, self.done) = (0, 0);
        self.last_plan = None;
        self.view = (0..0, 0, None);
        self.project = project;
    }

    /// Images queued or running.
    pub fn remaining(&self) -> usize {
        self.total.saturating_sub(self.done)
    }

    /// The status bar text while the pass runs.
    pub fn label(&self) -> String {
        status_text(self.done, self.total)
    }

    fn submit(&mut self, jobs: Vec<(ImageId, PathBuf)>) {
        let generation = self.shared.generation.load(Ordering::SeqCst);
        self.total += jobs.len();
        lock(&self.shared.queue).extend(jobs.into_iter().map(|(id, path)| Job { id, path, generation }));
        self.shared.wake.notify_all();
    }

    /// The finished measurements of the current project; failed images are remembered.
    fn take_outcomes(&mut self) -> Vec<(ImageId, ContentStats)> {
        let generation = self.shared.generation.load(Ordering::SeqCst);
        let taken = std::mem::take(&mut *lock(&self.shared.results));
        let mut ok = Vec::new();
        for o in taken.into_iter().filter(|o| o.generation == generation) {
            self.done += 1;
            match o.stats {
                Some(s) => ok.push((o.id, s)),
                None => {
                    self.failed.insert(o.id);
                }
            }
        }
        ok
    }

    /// The gallery scrolled or changed: the visible rows go first in the queue.
    fn reprioritise(&mut self, rows: &[ImageId], visible: Range<usize>) {
        let key: ViewKey = (visible.clone(), rows.len(), rows.first().copied());
        if key == self.view {
            return;
        }
        self.view = key;
        let mut queue = lock(&self.shared.queue);
        prioritise(queue.make_contiguous(), |j| j.id, rows, visible);
    }
}

impl Default for Pass {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }
}

// ---- UI thread ----

/// Rows on screen, or the first screen before the gallery reported them.
fn visible_rows(c: &Ctx) -> Range<usize> {
    if c.visible.is_empty() {
        crate::gallery::initial_visible(c.rows.len())
    } else {
        c.visible.clone()
    }
}

/// From the 250 ms timer: stores finished values, plans the work once the scan has settled and keeps the
/// visible rows first. Cheap while idle (a count every few seconds).
pub fn tick(ui: &MainWindow, c: &mut Ctx) {
    let uuid = c.app.project.as_ref().map(|p| p.uuid().to_owned());
    if c.content.project != uuid {
        c.content.reset(uuid.clone());
    }
    if uuid.is_none() {
        return;
    }
    // A folder scan reads the same disks: measurements already queued wait for it too.
    c.content.busy_flag.store(c.renderer.pending() || c.app.gesture || c.folder_sync.progress.snapshot().is_some(), Ordering::Relaxed);

    let outcomes = c.content.take_outcomes();
    let mut changed: Vec<ImageId> = Vec::new();
    let mut bump = false;
    if !outcomes.is_empty() {
        if let Some(p) = c.app.project.as_mut() {
            bump = crate::collection::reads_library_state(&p.graph);
            c.provider.set_content_bump(bump);
            for (id, stats) in &outcomes {
                if p.set_content_stats(*id, stats) {
                    c.provider.set_content(*id, stats);
                    changed.push(*id);
                }
            }
        }
    }
    let finished = c.content.total > 0 && c.content.remaining() == 0;
    // Live Save writes the values like any metadata: not on every tick.
    if c.folder_sync.dirty_due(!changed.is_empty(), finished) {
        c.app.touch();
        if bump {
            crate::request_render(c);
        }
    }
    if finished {
        (c.content.total, c.content.done) = (0, 0);
    }
    if c.app.image.is_some_and(|id| changed.contains(&id)) {
        crate::panels::refresh(ui, &c.app, &mut c.panels);
    }

    let range = visible_rows(c);
    if c.content.remaining() > 0 {
        c.content.reprioritise(&c.rows, range);
        return;
    }
    let settled = !c.folder_sync.busy && c.folder_sync.queued.is_empty() && c.folder_sync.progress.snapshot().is_none();
    if !settled || !c.content.last_plan.is_none_or(|t| t.elapsed() >= PLAN_EVERY) {
        return;
    }
    c.content.last_plan = Some(Instant::now());
    if pending(&c.app) == 0 {
        return;
    }
    let Some(p) = c.app.project.as_ref() else { return };
    let mut jobs: Vec<(ImageId, PathBuf)> = p.images().iter().filter(|e| wants(e) && !c.content.failed.contains(&e.id)).map(|e| (e.id, e.path.clone())).collect();
    if jobs.is_empty() {
        return;
    }
    prioritise(&mut jobs, |j| j.0, &c.rows, range.clone());
    c.content.view = (range, c.rows.len(), c.rows.first().copied());
    c.content.submit(jobs);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::CaptureInfo;

    fn ids(v: &[u64]) -> Vec<ImageId> {
        v.iter().map(|n| ImageId(*n)).collect()
    }

    fn entry(id: u64, capture: CaptureInfo, missing: bool) -> ImageEntry {
        ImageEntry {
            id: ImageId(id),
            uuid: format!("{id:032x}"),
            path: PathBuf::from(format!("/photos/{id}.jpg")),
            content_hash: String::new(),
            file_size: 0,
            modified_unix_ms: None,
            capture,
            rating: 0,
            flag: rawgraph_project::Flag::None,
            color_label: None,
            keywords: Vec::new(),
            missing,
        }
    }

    #[test]
    fn visible_rows_come_first_in_gallery_order_and_the_rest_keeps_its_order() {
        let rows = ids(&[9, 8, 7, 6, 5, 4, 3, 2, 1]);
        let mut jobs = ids(&[1, 2, 3, 4, 5, 6, 7, 8, 9]);
        prioritise(&mut jobs, |j| *j, &rows, 2..5); // rows 7, 6, 5 are on screen
        assert_eq!(jobs, ids(&[7, 6, 5, 1, 2, 3, 4, 8, 9]));
    }

    #[test]
    fn prioritising_clamps_the_range_and_ignores_unknown_images() {
        let rows = ids(&[1, 2]);
        let mut jobs = ids(&[5, 2, 1]);
        prioritise(&mut jobs, |j| *j, &rows, 0..500);
        assert_eq!(jobs, ids(&[1, 2, 5]));
        let mut same = ids(&[3, 2, 1]);
        prioritise(&mut same, |j| *j, &rows, 7..9);
        assert_eq!(same, ids(&[3, 2, 1]), "an empty window changes nothing");
        prioritise(&mut same, |j| *j, &[], 0..4);
        assert_eq!(same, ids(&[3, 2, 1]));
    }

    #[test]
    fn only_read_present_and_unmeasured_images_are_wanted() {
        let fresh = CaptureInfo::default();
        assert!(wants(&entry(1, fresh.clone(), false)));
        assert!(!wants(&entry(2, fresh.clone(), true)), "missing file");
        assert!(!wants(&entry(3, CaptureInfo { scan_pending: true, ..Default::default() }, false)), "metadata not read yet");
        let mut done = fresh;
        done.set_content(&ContentStats::default());
        assert!(!wants(&entry(4, done.clone(), false)), "measured with this version");
        done.content_read = rawgraph_core::CONTENT_VERSION - 1;
        assert!(wants(&entry(5, done, false)), "measured by older maths");
    }

    #[test]
    fn the_status_text_counts_and_hides_when_done() {
        assert_eq!(status_text(120, 805), "Analysing 120 / 805");
        assert_eq!(status_text(1200, 20_000), "Analysing 1,200 / 20,000");
        assert_eq!(status_text(0, 0), "");
        assert_eq!(status_text(805, 805), "");
    }

    #[test]
    fn the_queue_follows_the_gallery_and_failures_are_remembered() {
        let mut pass = Pass::new();
        pass.reset(Some("p".into()));
        // Jobs for files that do not exist fail without a decode; the workers are real threads.
        pass.submit(vec![(ImageId(1), PathBuf::from("/nonexistent/rawgraph/a.jpg")), (ImageId(2), PathBuf::from("/nonexistent/rawgraph/b.jpg"))]);
        assert_eq!(pass.remaining(), 2);
        pass.reprioritise(&ids(&[2, 1]), 0..1);
        let started = Instant::now();
        while pass.remaining() > 0 && started.elapsed() < Duration::from_secs(10) {
            assert!(pass.take_outcomes().is_empty(), "nothing could be measured");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(pass.remaining(), 0);
        assert!(pass.failed.contains(&ImageId(1)) && pass.failed.contains(&ImageId(2)));
        assert_eq!(pass.label(), "");
        // A reset forgets the failures (another project).
        pass.reset(Some("q".into()));
        assert!(pass.failed.is_empty());
    }
}
