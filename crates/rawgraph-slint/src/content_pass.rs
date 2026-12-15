//! Background analysis of every image (#143, #148): once the folder scan has settled, every image whose
//! `content_read` is older than `CONTENT_VERSION` is decoded small and neutral (as-shot white balance, no
//! node edits, long edge 1024 px, the default Aces2 display transform), measured with
//! `rawgraph_core::analyse` and stored (`Project::set_content_stats`, `Provider::set_content`).
//!
//! The same job reads the full metadata (white balance as shot, baseline exposure, camera angles, developed
//! size; `staged::needs_full_read`) of images the folder scan only read from the header (`header_only`) or
//! that were saved before every field was read: the small decode and the metadata come from ONE file open
//! (`rawgraph_io::load_with_capture`) and are stored in the same UI tick (`Project::finish_capture`,
//! `Provider::set_full_capture`). Images whose content values are current but whose metadata is not (old
//! projects) get the metadata read alone (no decode). The folder scan never reads them a second time.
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

use rawgraph_core::{analyse, CaptureInfo, ContentStats, ImageBuf, ImageId, Measure, Small, AI_CONTENT_VERSION, CONTENT_EDGE};
use rawgraph_project::staged::needs_full_read;
use rawgraph_project::{ImageEntry, Project};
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

/// What the pass does for one image (#148): the small decode for the content values, the full metadata
/// read, or both from one file open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    /// Content values and full metadata: one `load_with_capture`.
    Both,
    /// Content values only: a plain small decode.
    Content,
    /// Full metadata only (content values are current, e.g. an old project): `read_capture_info`, no decode.
    Metadata,
}

/// The work an image still needs, `None` when it has everything (or the file is missing, or the folder
/// scan has not read its header yet).
pub fn work_for(e: &ImageEntry) -> Option<Work> {
    if e.missing || e.capture.scan_pending {
        return None;
    }
    match (e.capture.needs_content(), needs_full_read(&e.capture)) {
        (true, true) => Some(Work::Both),
        (true, false) => Some(Work::Content),
        (false, true) => Some(Work::Metadata),
        (false, false) => None,
    }
}

/// The image still has to be analysed: not missing, its header read, content values or full metadata missing.
pub fn wants(e: &ImageEntry) -> bool {
    work_for(e).is_some()
}

/// How many images of the open project still need analysing (failed ones included: this is a count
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

/// How far the background analysis of the WHOLE project is (#146, #148): content values and the full
/// metadata read together, images that still wait for the folder scan included. The status bar says this,
/// not the size of a queued batch (the gallery header counts content values alone, `listed_progress`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Images the pass analyses: every image whose file is not missing.
    pub total: usize,
    /// Of these, finished: content values of the current maths and the full metadata.
    pub done: usize,
    /// Not analysed yet because the folder scan has not read their header.
    pub scan_waiting: usize,
}

/// One pass over the images (see [`counts`] for the cached form).
pub fn count(images: &[ImageEntry]) -> Counts {
    let mut n = Counts::default();
    for e in images.iter().filter(|e| !e.missing) {
        let c = &e.capture;
        n.total += 1;
        if c.scan_pending {
            n.scan_waiting += 1;
        } else if !c.needs_content() && !needs_full_read(c) {
            n.done += 1;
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

/// (analysed, total) of the whole project (#146, #148): content values and full metadata together.
pub fn progress(app: &App) -> (usize, usize) {
    let n = counts(app);
    (n.done, n.total)
}

/// The status bar line of the background analysis and its bar (0..1).
#[derive(Clone, Debug, PartialEq)]
pub struct StatusLine {
    pub text: String,
    pub frac: f32,
}

/// Tooltip of the status bar line.
pub const STATUS_TIP: &str = "Measuring brightness, colour, sharpness ... and reading white balance from the RAW files in the background. Each file is opened once: a small neutral decode without your edits gives the content values (for the content sort, the Metadata Filter and the Timeline), and the same read gives the white balance as shot, baseline exposure, camera angles and size where the folder scan only read the file header. The viewer always goes first. The analysis starts once the folder scan is done; the line disappears when every image is analysed.";

/// \"Analysing 1,200 / 3,500\" while images are being analysed (content values and full metadata, #148),
/// \"Analysis waits for the folder scan: ...\" while the pass has nothing queued and the scan still runs (or
/// only images whose header is not read yet are left). `measuring`: the pass has jobs queued or running.
/// Images whose read failed in this session count as finished (they are named). `None` once every image
/// is analysed.
pub fn status_line(n: Counts, failed: usize, measuring: bool, settled: bool) -> Option<StatusLine> {
    if n.total == 0 || n.done + failed >= n.total {
        return None;
    }
    let counts = format!("{} / {}", crate::statusbar::with_thousands(n.done), crate::statusbar::with_thousands(n.total));
    let waiting = !measuring && (!settled || n.scan_waiting > 0);
    let text = if waiting { format!("Analysis waits for the folder scan: {counts}") } else { format!("Analysing {counts}") };
    let text = if failed > 0 { format!("{text} ({} unreadable)", crate::statusbar::with_thousands(failed)) } else { text };
    Some(StatusLine { text, frac: (n.done as f32 / n.total as f32).clamp(0.0, 1.0) })
}

/// The folder scan is over (the pass plans only then).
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

/// The content values of a neutral small decode (as-shot white balance, Aces2 display transform).
fn measure(image: &ImageBuf) -> Result<ContentStats, String> {
    let (_, rgba) = DisplayTransform { exposure_ev: 0.0, tone_map: ToneMap::Aces2 }.apply_with_rgba8(image);
    let small = Small::from_rgba8(image.width(), image.height(), &rgba);
    if small.is_empty() {
        return Err("empty picture".into());
    }
    Ok(analyse(&small))
}

/// The neutral small decode of `path` (raw files: binned to the proxy size without a demosaic where the file
/// allows it; rendered files: decoded and box-shrunk). `with_capture`: the decode also gives the complete
/// metadata record from the same file open (`rawgraph_io::load_with_capture`, #148).
fn load_small(path: &Path, with_capture: bool) -> Result<(ImageBuf, CaptureInfo), String> {
    let loaded = if with_capture { crate::mem_guard::load_with_capture(path, Some(CONTENT_EDGE)) } else { crate::mem_guard::load(path, Some(CONTENT_EDGE)) };
    loaded.map(|l| (l.image, l.capture)).map_err(|e| e.to_string())
}

/// The full metadata read alone (content values are current): no pixel decode.
fn read_full(path: &Path) -> Option<CaptureInfo> {
    rawgraph_io::read_capture_info(path).ok()
}

/// The small decode: (picture, capture record) of a file; `true` asks for the complete record.
type LoadFn = dyn Fn(&Path, bool) -> Result<(ImageBuf, CaptureInfo), String> + Send + Sync;
/// The full metadata read alone.
type ReadFn = dyn Fn(&Path) -> Option<CaptureInfo> + Send + Sync;

/// What a job brought back about the metadata.
// One value per finished job, moved straight into the result list: boxing the record buys nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum Meta {
    /// Not asked for (the record was complete) or lost to a panic.
    NotRead,
    /// The full read ran: the record, or `None` when the file could not be read (settles the record,
    /// `Project::finish_capture`, so it is not tried again).
    Read(Option<CaptureInfo>),
}

/// The result of one job.
#[derive(Clone, Debug, PartialEq)]
pub struct Done {
    /// Content values; `None` when not asked or the decode failed.
    pub stats: Option<ContentStats>,
    pub meta: Meta,
}

/// Runs one job: ONE file open for the picture and, when needed, the metadata (`load(path, true)`); the
/// metadata alone without a decode for `Work::Metadata`. Only a decode that fails while the metadata was
/// asked for falls back to the plain metadata read (a sensor layout the decoder cannot develop may still have
/// readable metadata).
fn run_job(path: &Path, work: Work, load: &LoadFn, read: &ReadFn) -> Done {
    match work {
        Work::Metadata => Done { stats: None, meta: Meta::Read(read(path)) },
        Work::Content => Done { stats: load(path, false).ok().and_then(|(img, _)| measure(&img).ok()), meta: Meta::NotRead },
        Work::Both => match load(path, true) {
            Ok((img, capture)) => Done { stats: measure(&img).ok(), meta: Meta::Read(Some(capture)) },
            Err(_) => Done { stats: None, meta: Meta::Read(read(path)) },
        },
    }
}

/// The job left part of its work undone (a decode failed, or a panic lost the metadata): the image is not
/// tried again in this session. A failed metadata read is not "undone": `Meta::Read(None)` settles the record.
pub fn unfinished(work: Work, done: &Done) -> bool {
    let content_missing = matches!(work, Work::Both | Work::Content) && done.stats.is_none();
    let meta_missing = matches!(work, Work::Both | Work::Metadata) && done.meta == Meta::NotRead;
    content_missing || meta_missing
}

/// What storing one result changed in the project.
#[derive(Debug, Default, PartialEq)]
pub struct Stored {
    /// New content values.
    pub content: bool,
    /// The full metadata record was stored: the entry afterwards (content values included).
    pub capture: Option<ImageEntry>,
}

/// Stores the result of image `id` read from `path` (UI thread): the full metadata record first
/// (`Project::finish_capture`: content values, AI values and the library state are kept, `header_only` is
/// cleared), then the content values, so both land in the same tick. A record is only taken while the image
/// still needs it and its file is still `path` (not rescanned / moved meanwhile).
pub fn store(p: &mut Project, id: ImageId, path: &Path, done: &Done) -> Stored {
    let mut out = Stored::default();
    if let Meta::Read(capture) = &done.meta {
        let due = p.image(id).is_some_and(|e| e.path == path && !e.capture.scan_pending && needs_full_read(&e.capture));
        if due && p.finish_capture(id, capture.clone()).is_some() {
            out.capture = p.image(id).cloned();
        }
    }
    if let Some(stats) = &done.stats {
        out.content = p.set_content_stats(id, stats);
        if out.capture.is_some() {
            out.capture = p.image(id).cloned();
        }
    }
    out
}

// ---- workers ----

struct Job {
    id: ImageId,
    path: PathBuf,
    work: Work,
    generation: u64,
}

struct Outcome {
    id: ImageId,
    path: PathBuf,
    work: Work,
    generation: u64,
    done: Done,
}

struct Shared {
    queue: Mutex<VecDeque<Job>>,
    wake: Condvar,
    /// Bumped by `reset`: queued jobs and results of an older project are dropped.
    generation: AtomicU64,
    closed: AtomicBool,
    results: Mutex<Vec<Outcome>>,
}

fn work(shared: &Shared, busy: &Busy, load: &LoadFn, read: &ReadFn) {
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
        let done = std::panic::catch_unwind(AssertUnwindSafe(|| run_job(&job.path, job.work, load, read))).unwrap_or(Done { stats: None, meta: Meta::NotRead });
        lock(&shared.results).push(Outcome { id: job.id, path: job.path, work: job.work, generation: job.generation, done });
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
        let load: Arc<LoadFn> = Arc::new(load_small);
        let read: Arc<ReadFn> = Arc::new(read_full);
        Self::with_readers(load, read)
    }

    /// The pass with its own file readers (tests use fakes that count the opens).
    fn with_readers(load: Arc<LoadFn>, read: Arc<ReadFn>) -> Self {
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
            let (shared, busy, load, read) = (shared.clone(), busy.clone(), load.clone(), read.clone());
            let _ = std::thread::Builder::new().name(format!("rawgraph-content-{n}")).spawn(move || work(&shared, &busy, load.as_ref(), read.as_ref()));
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

    fn submit(&mut self, jobs: Vec<(ImageId, PathBuf, Work)>) {
        let generation = self.shared.generation.load(Ordering::SeqCst);
        self.total += jobs.len();
        lock(&self.shared.queue).extend(jobs.into_iter().map(|(id, path, work)| Job { id, path, work, generation }));
        self.shared.wake.notify_all();
    }

    /// The finished jobs of the current project; images whose content decode failed are remembered.
    fn take_outcomes(&mut self) -> Vec<Outcome> {
        let generation = self.shared.generation.load(Ordering::SeqCst);
        let taken = std::mem::take(&mut *lock(&self.shared.results));
        let mut out = Vec::new();
        for o in taken.into_iter().filter(|o| o.generation == generation) {
            self.done += 1;
            if unfinished(o.work, &o.done) {
                self.failed.insert(o.id);
            }
            out.push(o);
        }
        out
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

    let mut outcomes: Vec<(ImageId, PathBuf, Done)> = c.content.take_outcomes().into_iter().map(|o| (o.id, o.path, o.done)).collect();
    // Full records the viewer's / an analysis' decode read on the side (#148: an image opened before the pass
    // reached it): stored the same way, and the pass does not read them again.
    outcomes.extend(c.provider.take_full_captures().into_iter().map(|(id, path, capture)| (id, path, Done { stats: None, meta: Meta::Read(Some(capture)) })));
    let mut changed: Vec<ImageId> = Vec::new();
    let mut captured: Vec<ImageId> = Vec::new();
    let mut bump = false;
    if !outcomes.is_empty() {
        if let Some(p) = c.app.project.as_mut() {
            bump = crate::collection::reads_library_state(&p.graph);
            c.provider.set_content_bump(bump);
            for (id, path, done) in &outcomes {
                let stored = store(p, *id, path, done);
                // Metadata and content values reach the provider in the same tick (one lookup copy each).
                if let Some(entry) = &stored.capture {
                    c.provider.set_full_capture(entry);
                    captured.push(*id);
                } else if let (true, Some(stats)) = (stored.content, &done.stats) {
                    c.provider.set_content(*id, stats);
                }
                if stored.content || stored.capture.is_some() {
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
    if c.app.image.is_some_and(|id| captured.contains(&id)) {
        // The viewed image got its white balance as shot / baseline: the Develop card's "As shot" line and the
        // render (the Develop fingerprint hashes these values) follow.
        crate::refresh_params(ui, &c.app);
        crate::panels::refresh(ui, &c.app, &mut c.panels);
        crate::request_render(c);
    } else if c.app.image.is_some_and(|id| changed.contains(&id)) {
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
    let mut jobs = plan(p.images(), &c.content.failed);
    if jobs.is_empty() {
        return;
    }
    prioritise(&mut jobs, |j| j.0, &c.rows, range.clone());
    // The viewed image first of all (its white balance as shot feeds the Develop node).
    if let Some(at) = c.app.image.and_then(|id| jobs.iter().position(|j| j.0 == id)) {
        let viewed = jobs.remove(at);
        jobs.insert(0, viewed);
    }
    c.content.view = (range, c.rows.len(), c.rows.first().copied());
    c.content.submit(jobs);
}

/// The jobs for `images`: every image that still needs content values or its full metadata, with the work
/// it needs (one job per image, whatever it needs), images that failed in this session left out.
pub fn plan(images: &[ImageEntry], failed: &HashSet<ImageId>) -> Vec<(ImageId, PathBuf, Work)> {
    images.iter().filter(|e| !failed.contains(&e.id)).filter_map(|e| Some((e.id, e.path.clone(), work_for(e)?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn only_read_present_and_unanalysed_images_are_wanted() {
        let fresh = all_read();
        assert!(wants(&entry(1, fresh.clone(), false)));
        assert!(!wants(&entry(2, fresh.clone(), true)), "missing file");
        assert!(!wants(&entry(3, CaptureInfo { scan_pending: true, ..Default::default() }, false)), "header not read yet");
        let mut done = fresh;
        done.set_content(&ContentStats::default());
        assert!(!wants(&entry(4, done.clone(), false)), "measured with this version, full metadata read");
        assert!(wants(&entry(6, CaptureInfo { header_only: true, ..done.clone() }, false)), "full metadata missing (#148)");
        done.content_read = rawgraph_core::CONTENT_VERSION - 1;
        assert!(wants(&entry(5, done, false)), "measured by older maths");
    }

    #[test]
    fn the_project_counts_cover_every_present_image_including_those_waiting_for_the_scan() {
        let mut measured = all_read();
        measured.set_content(&ContentStats::default());
        let mut old = measured.clone();
        old.content_read = rawgraph_core::CONTENT_VERSION - 1;
        let mut ai = measured.clone();
        ai.ai_read = AI_CONTENT_VERSION;
        let images = vec![
            entry(1, measured.clone(), false),
            entry(2, all_read(), false),
            entry(3, CaptureInfo { scan_pending: true, ..Default::default() }, false),
            entry(4, measured.clone(), true),
            entry(5, old, false),
            entry(6, ai, false),
            // #148: measured, but only the header was read: not done until the full metadata is there.
            entry(7, CaptureInfo { header_only: true, ..measured }, false),
        ];
        let n = count(&images);
        assert_eq!(n, Counts { total: 6, done: 2, scan_waiting: 1 }, "the missing file is not counted, older maths and header-only are not done");
        assert_eq!(count(&[]), Counts::default());
    }

    #[test]
    fn the_status_line_counts_the_project_says_when_it_waits_and_hides_when_done() {
        let n = Counts { total: 3500, done: 1200, scan_waiting: 0 };
        let line = status_line(n, 0, true, true).unwrap();
        assert_eq!(line.text, "Analysing 1,200 / 3,500");
        assert!((line.frac - 1200.0 / 3500.0).abs() < 1e-6);
        // Nothing queued while the scan runs: the pass waits for it.
        assert_eq!(status_line(n, 0, false, false).unwrap().text, "Analysis waits for the folder scan: 1,200 / 3,500");
        let waiting = Counts { scan_waiting: 300, ..n };
        assert_eq!(status_line(waiting, 0, false, true).unwrap().text, "Analysis waits for the folder scan: 1,200 / 3,500", "headers of some images not read yet");
        assert_eq!(status_line(waiting, 0, true, false).unwrap().text, "Analysing 1,200 / 3,500", "measuring wins");
        assert_eq!(status_line(Counts { total: 10, done: 8, ..Counts::default() }, 1, true, true).unwrap().text, "Analysing 8 / 10 (1 unreadable)");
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
        pass.submit(vec![(ImageId(1), PathBuf::from("/nonexistent/rawgraph/a.jpg"), Work::Content), (ImageId(2), PathBuf::from("/nonexistent/rawgraph/b.jpg"), Work::Content)]);
        assert_eq!(pass.remaining(), 2);
        pass.reprioritise(&ids(&[2, 1]), 0..1);
        let started = Instant::now();
        while pass.remaining() > 0 && started.elapsed() < Duration::from_secs(10) {
            assert!(pass.take_outcomes().iter().all(|o| o.done.stats.is_none()), "nothing could be measured");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(pass.remaining(), 0);
        assert!(pass.failed.contains(&ImageId(1)) && pass.failed.contains(&ImageId(2)));
        // A reset forgets the failures (another project).
        pass.reset(Some("q".into()));
        assert!(pass.failed.is_empty());
    }

    // ---- #148: one file open for the content values and the full metadata ----

    fn all_read() -> CaptureInfo {
        CaptureInfo { focal_read: true, angles_read: true, extra_read: true, layout_read: true, ..Default::default() }
    }

    fn header_only() -> CaptureInfo {
        CaptureInfo { header_only: true, captured_unix_ms: Some(1_000), iso: Some(400.0), ..all_read() }
    }

    fn measured(mut c: CaptureInfo) -> CaptureInfo {
        c.set_content(&ContentStats::default());
        c
    }

    /// The record the full read gives for every file in these tests.
    fn full_record() -> CaptureInfo {
        CaptureInfo { captured_unix_ms: Some(1_000), iso: Some(400.0), as_shot_kelvin: Some(5200.0), as_shot_tint: Some(4.0), baseline_exposure: Some(0.5), roll_deg: Some(1.5), width: Some(64), height: Some(48), raw: Some(true), ..all_read() }
    }

    /// Counts every file open of the fake readers: (decodes, decodes asked for the full record, metadata reads).
    #[derive(Default)]
    struct Opens {
        decodes: AtomicU64,
        with_capture: AtomicU64,
        reads: AtomicU64,
    }

    fn fake_readers(opens: &Arc<Opens>) -> (Arc<LoadFn>, Arc<ReadFn>) {
        let (a, b) = (opens.clone(), opens.clone());
        let load = move |path: &Path, with_capture: bool| -> Result<(ImageBuf, CaptureInfo), String> {
            if path.to_string_lossy().contains("broken") {
                return Err("cannot decode".into());
            }
            a.decodes.fetch_add(1, Ordering::SeqCst);
            if with_capture {
                a.with_capture.fetch_add(1, Ordering::SeqCst);
            }
            let mut img = ImageBuf::new(16, 16);
            img.data_mut().iter_mut().for_each(|v| *v = 0.18);
            // A plain decode does not look for the angles (like `rawgraph_io::load`).
            let capture = if with_capture { full_record() } else { CaptureInfo { angles_read: false, ..full_record() } };
            Ok((img, capture))
        };
        let read = move |_: &Path| -> Option<CaptureInfo> {
            b.reads.fetch_add(1, Ordering::SeqCst);
            Some(full_record())
        };
        let load: Arc<LoadFn> = Arc::new(load);
        let read: Arc<ReadFn> = Arc::new(read);
        (load, read)
    }

    #[test]
    fn work_follows_what_the_record_lacks_and_old_records_are_scheduled_once() {
        let pending = CaptureInfo { scan_pending: true, ..Default::default() };
        assert_eq!(work_for(&entry(1, header_only(), false)), Some(Work::Both), "header-only, never measured: one open for both");
        assert_eq!(work_for(&entry(2, all_read(), false)), Some(Work::Content));
        assert_eq!(work_for(&entry(3, measured(header_only()), false)), Some(Work::Metadata), "measured already: the metadata alone, no decode");
        // A record saved before the #141 flags existed, measured after #143: the full read only.
        let old = measured(CaptureInfo { focal_read: true, angles_read: true, extra_read: true, ..Default::default() });
        assert_eq!(work_for(&entry(4, old.clone(), false)), Some(Work::Metadata));
        assert_eq!(work_for(&entry(5, measured(all_read()), false)), None);
        assert_eq!(work_for(&entry(6, pending, false)), None, "the folder scan reads the header first");
        assert_eq!(work_for(&entry(7, header_only(), true)), None, "missing file");
        // One job per image, whatever it needs; failed images are left out.
        let images = vec![entry(1, header_only(), false), entry(4, old, false), entry(5, measured(all_read()), false), entry(8, all_read(), false)];
        let jobs = plan(&images, &HashSet::from([ImageId(8)]));
        assert_eq!(jobs.iter().map(|j| (j.0, j.2)).collect::<Vec<_>>(), vec![(ImageId(1), Work::Both), (ImageId(4), Work::Metadata)]);
    }

    #[test]
    fn a_header_only_image_gets_content_values_and_its_full_record_from_one_open() {
        let opens = Arc::new(Opens::default());
        let (load, read) = fake_readers(&opens);
        let (load, read) = (load.as_ref(), read.as_ref());
        let path = Path::new("/photos/1.cr3");
        let done = run_job(path, Work::Both, load, read);
        assert!(done.stats.is_some());
        assert_eq!(done.meta, Meta::Read(Some(full_record())));
        assert_eq!((opens.decodes.load(Ordering::SeqCst), opens.with_capture.load(Ordering::SeqCst), opens.reads.load(Ordering::SeqCst)), (1, 1, 0), "one open, no separate metadata read");
        // Content only: a plain decode. Metadata only: no decode.
        assert_eq!(run_job(path, Work::Content, load, read).meta, Meta::NotRead);
        assert!(run_job(path, Work::Metadata, load, read).stats.is_none());
        assert_eq!((opens.decodes.load(Ordering::SeqCst), opens.with_capture.load(Ordering::SeqCst), opens.reads.load(Ordering::SeqCst)), (2, 1, 1));
        // A file the decoder cannot develop still gets its metadata settled.
        let broken = run_job(Path::new("/photos/broken.cr3"), Work::Both, load, read);
        assert_eq!((broken.stats.is_none(), broken.meta.clone()), (true, Meta::Read(Some(full_record()))));
        assert!(unfinished(Work::Both, &broken), "the content values are missing: not tried again this session");
        assert!(!unfinished(Work::Metadata, &Done { stats: None, meta: Meta::Read(None) }), "a failed metadata read settles the record");
        assert!(unfinished(Work::Metadata, &Done { stats: None, meta: Meta::NotRead }), "lost to a panic");
    }

    #[test]
    fn storing_merges_the_full_record_and_the_content_values_and_keeps_user_values() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("a.cr3");
        std::fs::write(&file, b"x").expect("scratch file");
        let mut p = Project::default();
        let id = p.add_files_pending(std::slice::from_ref(&file))[0].1;
        let path = p.image(id).expect("entry").path.clone();
        p.finish_capture(id, Some(header_only()));
        p.image_mut(id).expect("entry").rating = 4;
        p.image_mut(id).expect("entry").capture.ai_read = AI_CONTENT_VERSION;
        assert_eq!(work_for(p.image(id).expect("entry")), Some(Work::Both));
        let stats = ContentStats { brightness: 42.0, ..ContentStats::default() };
        let stored = store(&mut p, id, &path, &Done { stats: Some(stats), meta: Meta::Read(Some(full_record())) });
        let e = p.image(id).expect("entry");
        assert!(stored.content);
        assert_eq!(stored.capture.as_ref(), Some(e), "the provider gets the entry with both");
        let c = &e.capture;
        assert!(!c.header_only && !c.needs_content() && !needs_full_read(c));
        assert_eq!((c.as_shot_kelvin, c.baseline_exposure, c.roll_deg, c.brightness), (Some(5200.0), Some(0.5), Some(1.5), Some(42.0)));
        assert_eq!((e.rating, c.ai_read), (4, AI_CONTENT_VERSION), "library state and AI values survive");
        assert_eq!(work_for(e), None, "nothing left to do: not scheduled again");
        // A record for a file that moved meanwhile is not taken; the same record twice changes nothing.
        let again = store(&mut p, id, Path::new("/elsewhere/a.cr3"), &Done { stats: None, meta: Meta::Read(Some(CaptureInfo { iso: Some(1.0), ..full_record() })) });
        assert_eq!(again, Stored::default());
        assert_eq!(p.image(id).expect("entry").capture.iso, Some(400.0));
        // A failed read settles an old record: not scheduled again.
        let old = measured(CaptureInfo { focal_read: true, angles_read: true, extra_read: true, iso: Some(200.0), ..Default::default() });
        p.image_mut(id).expect("entry").capture = old;
        assert_eq!(work_for(p.image(id).expect("entry")), Some(Work::Metadata));
        let settled = store(&mut p, id, &path, &Done { stats: None, meta: Meta::Read(None) });
        assert!(settled.capture.is_some());
        assert_eq!(work_for(p.image(id).expect("entry")), None);
        assert_eq!(p.image(id).expect("entry").capture.iso, Some(200.0), "what the record had is kept");
    }

    #[test]
    fn the_pass_reads_each_file_once_and_counts_both_kinds_of_work() {
        let opens = Arc::new(Opens::default());
        let (load, read) = fake_readers(&opens);
        let mut pass = Pass::with_readers(load, read);
        pass.reset(Some("p".into()));
        let old = measured(CaptureInfo { focal_read: true, angles_read: true, extra_read: true, ..Default::default() });
        let images = vec![entry(1, header_only(), false), entry(2, all_read(), false), entry(3, old, false), entry(4, measured(all_read()), false)];
        // Progress counts both kinds: 4 images, 1 finished (content and metadata), 3 to go.
        assert_eq!(count(&images), Counts { total: 4, done: 1, scan_waiting: 0 });
        pass.submit(plan(&images, &HashSet::new()));
        assert_eq!(pass.remaining(), 3);
        let started = Instant::now();
        let mut outcomes = Vec::new();
        while pass.remaining() > 0 && started.elapsed() < Duration::from_secs(10) {
            outcomes.extend(pass.take_outcomes());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(outcomes.len(), 3);
        assert_eq!((opens.decodes.load(Ordering::SeqCst), opens.with_capture.load(Ordering::SeqCst), opens.reads.load(Ordering::SeqCst)), (2, 1, 1), "one open per image");
        let by_id = |n: u64| outcomes.iter().find(|o| o.id == ImageId(n)).map(|o| (o.done.stats.is_some(), o.done.meta.clone()));
        assert_eq!(by_id(1), Some((true, Meta::Read(Some(full_record())))));
        assert_eq!(by_id(2), Some((true, Meta::NotRead)));
        assert_eq!(by_id(3), Some((false, Meta::Read(Some(full_record())))));
        assert!(pass.failed.is_empty());
    }
}
