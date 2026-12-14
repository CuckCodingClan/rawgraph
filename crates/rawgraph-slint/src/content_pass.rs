//! Background measurement of the content values (#143): once the folder scan has settled, every image
//! whose `content_read` is older than `CONTENT_VERSION` is decoded small and neutral (as-shot white
//! balance, no node edits, long edge 1024 px, the default Aces2 display transform), measured with
//! `rawgraph_core::analyse` and stored (`Project::set_content_stats`, `Provider::set_content`).
//!
//! Two worker threads at low priority take the jobs; every decode goes through the `mem_guard` budget and
//! waits while the viewer renders. The UI thread (`tick`, from the 250 ms timer) plans the work, puts the
//! gallery's visible rows first, collects the results and stores them. Nothing here touches the project
//! from a worker.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rawgraph_core::{analyse, ContentStats, ImageId, Measure, Small, AI_CONTENT_VERSION, CONTENT_EDGE};
use rawgraph_project::ImageEntry;
use rawgraph_scopes::{DisplayTransform, ToneMap};

use crate::app::App;
use crate::gallery::ContentKey;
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

/// How far the content (and AI) values of the WHOLE project are (#146), images that still wait for the
/// folder scan included: the status bar and the gallery header say this, not the size of a queued batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Images that get content values: every image whose file is not missing.
    pub total: usize,
    /// Of these, measured with the current maths (`content_read >= CONTENT_VERSION`).
    pub done: usize,
    /// Not measured yet because the folder scan has not read their metadata.
    pub scan_waiting: usize,
}

/// One pass over the images (see [`counts`] for the cached form).
pub fn count(images: &[ImageEntry]) -> Counts {
    let mut n = Counts::default();
    for e in images.iter().filter(|e| !e.missing) {
        let c = &e.capture;
        n.total += 1;
        if !c.needs_content() {
            n.done += 1;
        } else if c.scan_pending {
            n.scan_waiting += 1;
        }
    }
    n
}

/// Bumped whenever measured values are stored (the cached counts follow it; the AI pass touches the app).
static STORED: AtomicU64 = AtomicU64::new(0);

/// Changes whenever the content pass stored values (cache key for the gallery header).
pub fn stored_generation() -> u64 {
    STORED.load(Ordering::Relaxed)
}

/// (project, edit token, stored generation, image count) the cached counts belong to.
type CountKey = (String, u64, u64, usize);

thread_local! {
    // UI thread only (the status bar and the gallery ask from the 250 ms timer).
    static COUNTS: RefCell<Option<(CountKey, Counts)>> = const { RefCell::new(None) };
}

/// [`count`] of the open project, computed again only after an edit / a scan (the touch token), a stored
/// value or a change of the image count. Zero without a project.
pub fn counts(app: &App) -> Counts {
    let Some(p) = app.project.as_ref() else { return Counts::default() };
    let key: CountKey = (p.uuid().to_owned(), app.token, STORED.load(Ordering::Relaxed), p.images().len());
    COUNTS.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some((_, n)) = slot.as_ref().filter(|(k, _)| *k == key) {
            return *n;
        }
        let n = count(p.images());
        *slot = Some((key, n));
        n
    })
}

/// (measured, total) content values of the whole project (#146).
pub fn progress(app: &App) -> (usize, usize) {
    let n = counts(app);
    (n.done, n.total)
}

/// The status bar line of the content analysis and its bar (0..1).
#[derive(Clone, Debug, PartialEq)]
pub struct StatusLine {
    pub text: String,
    pub frac: f32,
}

/// Tooltip of the status bar line.
pub const STATUS_TIP: &str = "Brightness, colour, contrast, sharpness, noise and similarity of every image are measured in the background from the files themselves (a small neutral decode without your edits), for the content sort, the Metadata Filter and the Timeline. The viewer always goes first. The analysis starts once the folder scan has read the metadata; the line disappears when every image is measured.";

/// \"Analysing content 1,200 / 3,500\" while images are being measured, \"Content analysis waits for the folder
/// scan: ...\" while the pass has nothing queued and the scan still runs (or only images whose metadata is
/// not read yet are left). `measuring`: the pass has jobs queued or running. Images whose decode failed in
/// this session count as finished (they are named). `None` once every image is measured.
pub fn status_line(n: Counts, failed: usize, measuring: bool, settled: bool) -> Option<StatusLine> {
    if n.total == 0 || n.done + failed >= n.total {
        return None;
    }
    let counts = format!("{} / {}", crate::statusbar::with_thousands(n.done), crate::statusbar::with_thousands(n.total));
    let waiting = !measuring && (!settled || n.scan_waiting > 0);
    let text = if waiting { format!("Content analysis waits for the folder scan: {counts}") } else { format!("Analysing content {counts}") };
    let text = if failed > 0 { format!("{text} ({} unreadable)", crate::statusbar::with_thousands(failed)) } else { text };
    Some(StatusLine { text, frac: (n.done as f32 / n.total as f32).clamp(0.0, 1.0) })
}

/// The folder scan and its metadata reads are over (the pass plans only then).
pub fn scan_settled(c: &Ctx) -> bool {
    !c.folder_sync.busy && c.folder_sync.queued.is_empty() && c.folder_sync.progress.snapshot().is_none()
}

/// The status bar line of the open project (see [`status_line`]).
pub fn status(c: &Ctx) -> Option<StatusLine> {
    let (done, total) = progress(&c.app);
    let n = Counts { done, total, scan_waiting: counts(&c.app).scan_waiting };
    status_line(n, c.content.failed.len(), c.content.remaining() > 0, scan_settled(c))
}

// ---- gallery header line (#146) ----

/// A content key the gallery header reports on: its label and whether the AI pass measures it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyProgress {
    pub label: &'static str,
    pub ai: bool,
}

/// The header key of a content sort.
pub fn sort_key_progress(k: ContentKey) -> KeyProgress {
    let (label, ai) = match k {
        ContentKey::Brightness => ("Brightness", false),
        ContentKey::Saturation => ("Saturation", false),
        ContentKey::Hue => ("Hue", false),
        ContentKey::Contrast => ("Contrast", false),
        ContentKey::Warmth => ("Warmth", false),
        ContentKey::Sharpness => ("Sharpness", false),
        ContentKey::Noise => ("Noise", false),
        ContentKey::Colourfulness => ("Colourfulness", false),
        ContentKey::Persons => ("Persons", true),
        ContentKey::SkyShare => ("Sky", true),
        ContentKey::SubjectBrightness => ("Subject brightness", true),
    };
    KeyProgress { label, ai }
}

/// The header key of a Metadata Filter key; `None` for keys that are not measured in the background.
pub fn measure_progress(m: Measure) -> Option<KeyProgress> {
    let ai = match m {
        Measure::Persons | Measure::Faces | Measure::SkyShare | Measure::SubjectBrightness | Measure::EyesClosed => true,
        _ if rawgraph_core::edited_content::measures_on_edited(m) => false,
        _ => return None,
    };
    Some(KeyProgress { label: m.label(), ai })
}

/// Why the AI values of a key may not be arriving.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiState {
    /// The AI pass runs (or will once the content values are there).
    Running,
    /// Settings > \"Analyse people and sky in the background\" is off.
    Off,
    /// The AI Mask models are not downloaded: the pass never downloads them itself.
    NoModels,
}

/// (measured, listed) of the listed images `rows` for a content (`ai` false) or AI key; missing files are
/// not counted (they can never be measured).
pub fn listed_progress(images: impl Iterator<Item = Option<(bool, u8, u8)>>, ai: bool) -> (usize, usize) {
    let (mut done, mut total) = (0, 0);
    for (missing, content_read, ai_read) in images.flatten() {
        if missing {
            continue;
        }
        total += 1;
        done += usize::from(if ai { ai_read >= AI_CONTENT_VERSION } else { content_read >= rawgraph_core::CONTENT_VERSION });
    }
    (done, total)
}

/// The gallery header line: \"Brightness: 1,200 / 3,500 measured\" while values of listed images are
/// missing (with what blocks AI values), `None` when every listed image has its value.
pub fn header_text(key: KeyProgress, done: usize, total: usize, ai: AiState) -> Option<String> {
    if total == 0 || done >= total {
        return None;
    }
    let base = format!("{}: {} / {} measured", key.label, crate::statusbar::with_thousands(done), crate::statusbar::with_thousands(total));
    Some(match (key.ai, ai) {
        (true, AiState::NoModels) => format!("{base}. Needs the AI models: use an AI Mask node once"),
        (true, AiState::Off) => format!("{base}. Background AI analysis is off (Settings)"),
        _ => base,
    })
}

/// Tooltip of the gallery header line.
pub fn header_tip(ai: bool) -> &'static str {
    if ai {
        "Persons, faces, closed eyes, sky and subject brightness are found by the AI models in the background, from the files themselves (a small neutral decode without your edits), after the content values. Images without a value yet sort last. The list keeps its order while values arrive: Re-sort puts the newly measured images in place."
    } else {
        "The content values are measured in the background from the RAW files themselves (a small neutral decode without your edits). Images without a value yet sort last. The list keeps its order while values arrive: Re-sort puts the newly measured images in place."
    }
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
    if !changed.is_empty() {
        STORED.fetch_add(1, Ordering::Relaxed);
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
    let settled = scan_settled(c);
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
    fn the_project_counts_cover_every_present_image_including_those_waiting_for_the_scan() {
        let mut measured = CaptureInfo::default();
        measured.set_content(&ContentStats::default());
        let mut old = measured.clone();
        old.content_read = rawgraph_core::CONTENT_VERSION - 1;
        let mut ai = measured.clone();
        ai.ai_read = AI_CONTENT_VERSION;
        let images = vec![
            entry(1, measured.clone(), false),
            entry(2, CaptureInfo::default(), false),
            entry(3, CaptureInfo { scan_pending: true, ..Default::default() }, false),
            entry(4, measured, true),
            entry(5, old, false),
            entry(6, ai, false),
        ];
        let n = count(&images);
        assert_eq!(n, Counts { total: 5, done: 2, scan_waiting: 1 }, "the missing file is not counted, older maths is not done");
        assert_eq!(count(&[]), Counts::default());
    }

    #[test]
    fn the_status_line_counts_the_project_says_when_it_waits_and_hides_when_done() {
        let n = Counts { total: 3500, done: 1200, scan_waiting: 0 };
        let line = status_line(n, 0, true, true).unwrap();
        assert_eq!(line.text, "Analysing content 1,200 / 3,500");
        assert!((line.frac - 1200.0 / 3500.0).abs() < 1e-6);
        // Nothing queued while the scan runs: the pass waits for it.
        assert_eq!(status_line(n, 0, false, false).unwrap().text, "Content analysis waits for the folder scan: 1,200 / 3,500");
        let waiting = Counts { scan_waiting: 300, ..n };
        assert_eq!(status_line(waiting, 0, false, true).unwrap().text, "Content analysis waits for the folder scan: 1,200 / 3,500", "metadata of some images not read yet");
        assert_eq!(status_line(waiting, 0, true, false).unwrap().text, "Analysing content 1,200 / 3,500", "measuring wins");
        assert_eq!(status_line(Counts { total: 10, done: 8, ..Counts::default() }, 1, true, true).unwrap().text, "Analysing content 8 / 10 (1 unreadable)");
        assert_eq!(status_line(Counts { total: 10, done: 9, ..Counts::default() }, 1, false, true), None, "the unreadable image does not keep the line forever");
        assert_eq!(status_line(Counts { total: 805, done: 805, ..Counts::default() }, 0, false, false), None);
        assert_eq!(status_line(Counts::default(), 0, false, false), None);
    }

    #[test]
    fn the_gallery_header_counts_listed_images_and_names_what_blocks_ai_values() {
        let cv = rawgraph_core::CONTENT_VERSION;
        // (missing, content_read, ai_read); None = an id the project no longer has.
        let rows = [Some((false, cv, 0)), Some((false, 0, 0)), Some((true, 0, 0)), Some((false, cv, AI_CONTENT_VERSION)), None];
        assert_eq!(listed_progress(rows.iter().copied(), false), (2, 3), "missing files and unknown ids are not counted");
        assert_eq!(listed_progress(rows.iter().copied(), true), (1, 3));
        let bright = sort_key_progress(ContentKey::Brightness);
        assert_eq!(bright, KeyProgress { label: "Brightness", ai: false });
        assert_eq!(header_text(bright, 1200, 3500, AiState::NoModels).as_deref(), Some("Brightness: 1,200 / 3,500 measured"), "content keys ignore the AI state");
        assert_eq!(header_text(bright, 3500, 3500, AiState::Running), None, "complete: no line");
        assert_eq!(header_text(bright, 0, 0, AiState::Running), None);
        let persons = sort_key_progress(ContentKey::Persons);
        assert!(persons.ai);
        assert_eq!(header_text(persons, 3, 10, AiState::Running).as_deref(), Some("Persons: 3 / 10 measured"));
        assert_eq!(header_text(persons, 3, 10, AiState::NoModels).as_deref(), Some("Persons: 3 / 10 measured. Needs the AI models: use an AI Mask node once"));
        assert!(header_text(persons, 3, 10, AiState::Off).unwrap().contains("off"));
        assert!(header_tip(false).contains("RAW files") && header_tip(true).contains("AI models"));
    }

    #[test]
    fn metadata_filter_keys_map_to_content_or_ai_progress() {
        assert_eq!(measure_progress(Measure::Brightness), Some(KeyProgress { label: "Brightness", ai: false }));
        assert_eq!(measure_progress(Measure::ClipHigh).map(|k| k.ai), Some(false));
        for m in [Measure::Persons, Measure::Faces, Measure::EyesClosed, Measure::SkyShare, Measure::SubjectBrightness] {
            assert_eq!(measure_progress(m).map(|k| k.ai), Some(true), "{m:?}");
        }
        assert_eq!(measure_progress(Measure::Iso), None, "metadata keys are read by the scan, not measured");
        assert_eq!(measure_progress(Measure::Keyword), None);
        // Every content sort key has a header label.
        for k in crate::gallery::CONTENT_KEYS {
            assert!(!sort_key_progress(k).label.is_empty());
        }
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
        // A reset forgets the failures (another project).
        pass.reset(Some("q".into()));
        assert!(pass.failed.is_empty());
    }
}
