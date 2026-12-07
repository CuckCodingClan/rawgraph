//! File > Import ratings and keywords from XMP… (port of the egui `xmp_import.rs` and its window/banner).
//! Ratings, reject marks, colour labels and keywords come from XMP sidecars (`.xmp` next to the image) and from
//! packets embedded in the image files. The files are only read; the results are applied to the project on the
//! UI thread. Reading runs on a worker thread (`rawgraph-xmp`, a small pool) with progress and Cancel.
//!
//! The decision table, target picking and the apply rules are pure and tested below (the egui app's copies live
//! in its binary crate, so they are ported rather than shared); the glue at the end drives `XmpUi`
//! (ui/library_dialogs.slint): the dialog, its summary and the "n images have ratings in XMP" banner, which a
//! quiet background look fills after a project is opened or its image list changed.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rawgraph_core::ImageId;
use rawgraph_project::{parse_xmp_culling, xmp_sidecar_path, Flag, ImageEntry, Project, XmpCulling};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{LibRow, MainWindow, Shared, XmpUi};

/// Sidecars bigger than this are not XMP.
const MAX_SIDECAR_BYTES: u64 = 4 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XmpOptions {
    pub sidecars: bool,
    pub embedded: bool,
    /// Leave the rating, flag and label of images that already carry one here alone. Keywords are always
    /// merged (a union), whatever this says.
    pub only_unrated: bool,
    /// Also read the keywords (`dc:subject`, `lr:hierarchicalSubject`) and add them to the images (a union
    /// with what the image has; nothing is removed).
    pub merge_keywords: bool,
}

impl Default for XmpOptions {
    fn default() -> Self {
        Self { sidecars: true, embedded: true, only_unrated: true, merge_keywords: true }
    }
}

/// What one source (sidecar or embedded packet) gave for one image.
#[derive(Clone, Debug, PartialEq)]
pub enum SourceRead {
    /// There is no such source for the image.
    Absent,
    /// The source was read; it may carry nothing useful.
    Read(XmpCulling),
    /// The source exists but cannot be read or parsed.
    Broken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Sidecar,
    Embedded,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    Use(XmpCulling, Origin),
    /// No usable rating or label anywhere.
    NoXmp,
    /// A source existed but was broken and nothing else helped.
    Error,
}

fn has_culling(c: &XmpCulling) -> bool {
    c.rating.is_some() || c.label.is_some()
}

/// The decision table. Rating and colour label: the sidecar wins whenever it carries one, the embedded packet
/// is the fallback. Keywords (with `merge_keywords`): the union of what every source that was read carries. A
/// broken source only counts as an error when nothing else gave data.
pub fn decide(opts: &XmpOptions, sidecar: &SourceRead, embedded: &SourceRead) -> Decision {
    let mut broken = false;
    let mut chosen: Option<(XmpCulling, Origin)> = None;
    let mut keywords: Vec<String> = Vec::new();
    let mut keywords_from: Option<Origin> = None;
    for (enabled, source, origin) in [(opts.sidecars, sidecar, Origin::Sidecar), (opts.embedded, embedded, Origin::Embedded)] {
        if !enabled {
            continue;
        }
        match source {
            SourceRead::Read(c) => {
                if chosen.is_none() && has_culling(c) {
                    chosen = Some((XmpCulling { rating: c.rating, label: c.label.clone(), keywords: Vec::new() }, origin));
                }
                if opts.merge_keywords && !c.keywords.is_empty() {
                    keywords.extend(c.keywords.iter().cloned());
                    keywords_from.get_or_insert(origin);
                }
            }
            SourceRead::Broken => broken = true,
            SourceRead::Absent => {}
        }
    }
    if !keywords.is_empty() {
        let merged = rawgraph_core::keywords::normalize_keywords(&keywords);
        match &mut chosen {
            Some((c, _)) => c.keywords = merged,
            None => chosen = keywords_from.map(|o| (XmpCulling { keywords: merged, ..Default::default() }, o)),
        }
    }
    match chosen {
        Some((c, origin)) => Decision::Use(c, origin),
        None if broken => Decision::Error,
        None => Decision::NoXmp,
    }
}

/// An image to look at.
#[derive(Clone, Debug)]
pub struct Target {
    pub id: ImageId,
    pub path: PathBuf,
}

/// Images that are looked at: not missing. With `only_unrated` and no keyword merge, images that carry a
/// rating, flag or label are left out (there would be nothing to apply); when keywords are merged they are read
/// too and only their rating, flag and label are kept (see [`apply`]).
/// Returns `(targets, skipped because already rated)`.
pub fn pick_targets<'a>(entries: impl IntoIterator<Item = &'a ImageEntry>, opts: &XmpOptions) -> (Vec<Target>, usize) {
    let mut skipped = 0;
    let mut out = Vec::new();
    for e in entries {
        if e.missing {
            continue;
        }
        if opts.only_unrated && !opts.merge_keywords && (e.rating != 0 || e.flag != Flag::None || e.color_label.is_some()) {
            skipped += 1;
            continue;
        }
        out.push(Target { id: e.id, path: e.path.clone() });
    }
    (out, skipped)
}

fn read_sidecar(path: &Path) -> SourceRead {
    let Some(sidecar) = xmp_sidecar_path(path) else { return SourceRead::Absent };
    if !std::fs::metadata(&sidecar).is_ok_and(|m| m.len() <= MAX_SIDECAR_BYTES) {
        return SourceRead::Broken;
    }
    match std::fs::read(&sidecar) {
        Ok(bytes) => match parse_xmp_culling(&String::from_utf8_lossy(&bytes)) {
            Ok(c) => SourceRead::Read(c),
            Err(_) => SourceRead::Broken,
        },
        Err(_) => SourceRead::Broken,
    }
}

fn read_embedded(path: &Path) -> SourceRead {
    match rawgraph_io::read_xmp_packet(path) {
        None => SourceRead::Absent,
        Some(packet) => match parse_xmp_culling(&packet) {
            Ok(c) => SourceRead::Read(c),
            Err(_) => SourceRead::Broken,
        },
    }
}

/// Reads what the options ask for and decides.
pub fn read_target(path: &Path, opts: &XmpOptions) -> Decision {
    let sidecar = if opts.sidecars { read_sidecar(path) } else { SourceRead::Absent };
    // The embedded packet is not even opened when the sidecar already says everything that is asked for: a
    // rating or label, and (when keywords are merged) keywords.
    if opts.sidecars && matches!(&sidecar, SourceRead::Read(c) if has_culling(c) && (!opts.merge_keywords || !c.keywords.is_empty())) {
        return decide(opts, &sidecar, &SourceRead::Absent);
    }
    let embedded = if opts.embedded { read_embedded(path) } else { SourceRead::Absent };
    decide(opts, &sidecar, &embedded)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct XmpSummary {
    pub changed: usize,
    /// Had XMP data that changes nothing here, plus the images skipped because they are rated already.
    pub unchanged: usize,
    pub skipped_rated: usize,
    pub without_xmp: usize,
    pub errors: usize,
    pub from_sidecar: usize,
    pub from_embedded: usize,
}

impl XmpSummary {
    /// The four counts of the dialog.
    pub fn rows(&self) -> [(&'static str, usize); 4] {
        [("Changed", self.changed), ("Unchanged", self.unchanged), ("Without XMP", self.without_xmp), ("Errors", self.errors)]
    }

    /// The small line under the counts.
    pub fn note(&self, elapsed_ms: Option<u128>) -> String {
        let mut notes = Vec::new();
        if self.skipped_rated > 0 {
            notes.push(format!("{} already rated here (skipped)", self.skipped_rated));
        }
        notes.push(format!("{} from sidecars, {} embedded", self.from_sidecar, self.from_embedded));
        if let Some(ms) = elapsed_ms {
            notes.push(format!("{ms} ms"));
        }
        notes.join("   |   ")
    }
}

/// What the worker found.
#[derive(Debug, Default)]
pub struct XmpFound {
    pub items: Vec<(ImageId, XmpCulling, Origin)>,
    pub without_xmp: usize,
    pub errors: usize,
    pub skipped_rated: usize,
    pub checked: usize,
    /// Rating, flag and label of images that carry one already are not touched.
    pub only_unrated: bool,
}

impl XmpFound {
    /// Images whose XMP carries a star rating (for the "n images have ratings" banner).
    pub fn rated_count(&self) -> usize {
        self.items.iter().filter(|(_, c, _)| matches!(c.rating, Some(1..=5))).count()
    }
}

/// Applies the found data to the project; returns the summary and the ids that changed.
pub fn apply(project: &mut Project, found: &XmpFound) -> (XmpSummary, Vec<ImageId>) {
    let mut s = XmpSummary { without_xmp: found.without_xmp, errors: found.errors, skipped_rated: found.skipped_rated, unchanged: found.skipped_rated, ..Default::default() };
    let mut changed = Vec::new();
    for (id, culling, origin) in &found.items {
        // Rating, flag and label only for images without any (when asked); keywords are always merged.
        let keep_culling = found.only_unrated && project.image(*id).is_some_and(|e| e.rating != 0 || e.flag != Flag::None || e.color_label.is_some());
        let culling_changed = !keep_culling && project.apply_xmp_culling(*id, culling);
        let keywords_changed = project.apply_xmp_keywords(*id, culling);
        if culling_changed || keywords_changed {
            s.changed += 1;
            changed.push(*id);
        } else {
            s.unchanged += 1;
        }
        match origin {
            Origin::Sidecar => s.from_sidecar += 1,
            Origin::Embedded => s.from_embedded += 1,
        }
    }
    (s, changed)
}

/// Number of files an XMP import reads at the same time. Reading is waiting for the disk or the network share,
/// not computing, so the number is fixed instead of following the CPU count, and the reads run on their own
/// threads: the render pool must not be held up by a slow share.
pub const XMP_READ_THREADS: usize = 8;

/// Reads every target with at most `threads` reads at a time. The result is in target order whatever finishes
/// first. After `cancel` is set no new file is started (those entries are `None`). `done` counts finished files.
fn read_all(targets: &[Target], threads: usize, cancel: &AtomicBool, done: &AtomicUsize, read: &(dyn Fn(&Path) -> Decision + Sync)) -> Vec<Option<(ImageId, Decision)>> {
    let next = AtomicUsize::new(0);
    let slots: Mutex<Vec<Option<(ImageId, Decision)>>> = Mutex::new(vec![None; targets.len()]);
    let work = || loop {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let i = next.fetch_add(1, Ordering::Relaxed);
        let Some(t) = targets.get(i) else { break };
        let decision = read(&t.path);
        done.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut s) = slots.lock() {
            s[i] = Some((t.id, decision));
        }
    };
    std::thread::scope(|scope| {
        let mut spawned = 0;
        for n in 0..threads.max(1).min(targets.len().max(1)) {
            if std::thread::Builder::new().name(format!("rawgraph-xmp-read-{n}")).spawn_scoped(scope, work).is_ok() {
                spawned += 1;
            }
        }
        // No thread could be started: read one after the other.
        if spawned == 0 {
            work();
        }
    });
    slots.into_inner().unwrap_or_default()
}

pub enum JobResult {
    Done(XmpFound),
    Cancelled,
}

/// A running read of XMP data on worker threads.
pub struct XmpJob {
    rx: Receiver<JobResult>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicUsize>,
    pub total: usize,
    pub started: Instant,
}

impl XmpJob {
    pub fn start(targets: Vec<Target>, skipped_rated: usize, opts: XmpOptions) -> Self {
        Self::start_with_cancel(targets, skipped_rated, opts, Arc::new(AtomicBool::new(false)))
    }

    /// Like [`XmpJob::start`] with the cancel flag supplied by the caller.
    pub fn start_with_cancel(targets: Vec<Target>, skipped_rated: usize, opts: XmpOptions, cancel: Arc<AtomicBool>) -> Self {
        let (tx, rx) = channel();
        let done = Arc::new(AtomicUsize::new(0));
        let total = targets.len();
        let (c2, d2) = (cancel.clone(), done.clone());
        let spawned = std::thread::Builder::new().name("rawgraph-xmp".into()).spawn(move || {
            let results = read_all(&targets, XMP_READ_THREADS, &c2, &d2, &|path| read_target(path, &opts));
            let reply = if c2.load(Ordering::Relaxed) {
                JobResult::Cancelled
            } else {
                let mut found = XmpFound { skipped_rated, checked: results.len(), only_unrated: opts.only_unrated, ..Default::default() };
                for (id, d) in results.into_iter().flatten() {
                    match d {
                        Decision::Use(c, origin) => found.items.push((id, c, origin)),
                        Decision::NoXmp => found.without_xmp += 1,
                        Decision::Error => found.errors += 1,
                    }
                }
                JobResult::Done(found)
            };
            let _ = tx.send(reply);
        });
        if spawned.is_err() {
            // The channel closes and `poll` reports the failure.
        }
        Self { rx, cancel, done, total, started: Instant::now() }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn progress(&self) -> usize {
        self.done.load(Ordering::Relaxed).min(self.total)
    }

    /// `Some(Err(()))` when the worker died without a result.
    pub fn poll(&self) -> Option<Result<JobResult, ()>> {
        match self.rx.try_recv() {
            Ok(r) => Some(Ok(r)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(())),
        }
    }
}

/// "Reading 12/340" and the bar fraction.
pub fn progress_text(done: usize, total: usize) -> (f32, String) {
    (if total == 0 { 0.0 } else { done as f32 / total as f32 }, format!("Reading {done}/{total}"))
}

/// The images the banner's Import still applies: those that were not rated meanwhile.
pub fn offer_items(found: &mut XmpFound, project: &Project) {
    found.items.retain(|(id, _, _)| project.image(*id).is_some_and(|e| e.rating == 0 && e.flag == Flag::None && e.color_label.is_none()));
}

/// Whether the quiet background look should start for the project in this state.
pub fn probe_due(probed: Option<&(String, usize)>, uuid: &str, images: usize, dismissed: &HashSet<String>, busy: bool) -> bool {
    !busy && images > 0 && !dismissed.contains(uuid) && probed.is_none_or(|(u, n)| u != uuid || *n != images)
}

/// A finished read may only be applied to the project it was started for (image ids repeat between projects).
pub fn same_project(started_for: &str, current: Option<&str>) -> bool {
    current == Some(started_for)
}

// ------------------------------------------------------------------ glue (UI thread)

struct Probe {
    job: XmpJob,
    uuid: String,
}

#[derive(Default)]
struct State {
    /// The import the dialog started, and the project (uuid) it reads for.
    job: Option<XmpJob>,
    job_uuid: String,
    /// The quiet look for the banner.
    probe: Option<Probe>,
    offer: Option<(String, XmpFound)>,
    dismissed: HashSet<String>,
    /// Project and image count the last quiet look was started for.
    probed: Option<(String, usize)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn options(ui: &MainWindow) -> XmpOptions {
    let g = ui.global::<XmpUi>();
    XmpOptions { sidecars: g.get_sidecars(), embedded: g.get_embedded(), only_unrated: g.get_only_unrated(), merge_keywords: g.get_merge_keywords() }
}

/// File > Import ratings and keywords from XMP…
pub fn open(ui: &MainWindow) {
    let g = ui.global::<XmpUi>();
    g.set_message("".into());
    g.set_has_summary(false);
    g.set_open(true);
}

fn show_message(ui: &MainWindow, text: &str) {
    ui.global::<XmpUi>().set_message(text.into());
}

fn start(ui: &MainWindow, ctx: &Shared) {
    if STATE.with(|s| s.borrow().job.is_some()) {
        return;
    }
    let Ok(c) = ctx.try_borrow() else { return };
    let Some(p) = c.app.project.as_ref() else { return show_message(ui, "No project is open.") };
    let g = ui.global::<XmpUi>();
    g.set_message("".into());
    g.set_has_summary(false);
    let opts = options(ui);
    let (targets, skipped) = pick_targets(p.images(), &opts);
    let job = XmpJob::start(targets, skipped, opts);
    let (frac, text) = progress_text(0, job.total);
    g.set_frac(frac);
    g.set_progress_text(text.into());
    g.set_running(true);
    let uuid = p.uuid().to_owned();
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.job = Some(job);
        s.job_uuid = uuid;
    });
}

/// Applies what a finished read found; returns the summary.
fn apply_found(ui: &MainWindow, c: &mut crate::Ctx, found: &XmpFound) -> Option<XmpSummary> {
    let p = c.app.project.as_mut()?;
    let (summary, changed) = apply(p, found);
    if !changed.is_empty() {
        // Keywords reach the graph (Metadata nodes) through the provider; Live Save writes them.
        c.provider.set_keywords(p.images().iter().filter(|e| changed.contains(&e.id)));
        c.app.touch();
        crate::request_render(c);
        // Ratings, flags and labels show in the tiles; a filter may now list other images.
        crate::refresh_gallery(ui, c);
        crate::panels::refresh(ui, &c.app, &mut c.panels);
    }
    eprintln!("XMP import: {} checked, {} changed, {} unchanged, {} without XMP, {} errors", found.checked, summary.changed, summary.unchanged, summary.without_xmp, summary.errors);
    let text = format!("XMP: {} changed, {} unchanged, {} without XMP, {} errors", summary.changed, summary.unchanged, summary.without_xmp, summary.errors);
    crate::graph_glue::say(ui, c, text);
    Some(summary)
}

fn show_summary(ui: &MainWindow, summary: &XmpSummary, elapsed_ms: Option<u128>) {
    let g = ui.global::<XmpUi>();
    let rows: Vec<LibRow> = summary.rows().into_iter().map(|(l, n)| LibRow { label: l.into(), value: n.to_string().into() }).collect();
    g.set_summary_rows(ModelRc::new(VecModel::from(rows)));
    g.set_summary_note(summary.note(elapsed_ms).into());
    g.set_has_summary(true);
}

fn banner_import(ui: &MainWindow, ctx: &Shared) {
    let Some((uuid, mut found)) = STATE.with(|s| s.borrow_mut().offer.take()) else { return };
    ui.global::<XmpUi>().set_banner_count(0);
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    if c.app.project.as_ref().map(|p| p.uuid()) != Some(uuid.as_str()) {
        return;
    }
    if let Some(p) = c.app.project.as_ref() {
        offer_items(&mut found, p);
    }
    apply_found(ui, &mut c, &found);
}

fn banner_dismiss(ui: &MainWindow, ctx: &Shared) {
    ui.global::<XmpUi>().set_banner_count(0);
    let uuid = STATE.with(|s| s.borrow_mut().offer.take().map(|(u, _)| u));
    let uuid = uuid.or_else(|| ctx.try_borrow().ok().and_then(|c| c.app.project.as_ref().map(|p| p.uuid().to_owned())));
    if let Some(u) = uuid {
        STATE.with(|s| s.borrow_mut().dismissed.insert(u));
    }
}

/// Polls the running import, the quiet look and the project change (100 ms timer).
fn tick(ui: &MainWindow, ctx: &Shared) {
    let g = ui.global::<XmpUi>();
    // The dialog's import.
    let finished = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let job = s.job.as_ref()?;
        match job.poll() {
            None => {
                let (frac, text) = progress_text(job.progress(), job.total);
                g.set_frac(frac);
                g.set_progress_text(text.into());
                None
            }
            Some(result) => {
                let elapsed = job.started.elapsed().as_millis();
                s.job = None;
                Some((result, elapsed))
            }
        }
    });
    if let Some((result, elapsed)) = finished {
        g.set_running(false);
        let started_for = STATE.with(|s| s.borrow().job_uuid.clone());
        match result {
            Ok(JobResult::Done(found)) => {
                if let Ok(mut c) = ctx.try_borrow_mut() {
                    if !same_project(&started_for, c.app.project.as_ref().map(|p| p.uuid())) {
                        show_message(ui, "The project was switched while the files were read. Nothing was changed.");
                    } else if let Some(summary) = apply_found(ui, &mut c, &found) {
                        show_summary(ui, &summary, Some(elapsed));
                    }
                }
            }
            Ok(JobResult::Cancelled) => {
                show_message(ui, "Cancelled. Nothing was changed.");
                if let Ok(mut c) = ctx.try_borrow_mut() {
                    crate::graph_glue::say(ui, &mut c, "XMP import cancelled; nothing was changed".to_owned());
                }
            }
            Err(()) => show_message(ui, "The XMP reader stopped unexpectedly."),
        }
    }
    // The quiet look for the banner.
    let (uuid, images, live) = match ctx.try_borrow() {
        Ok(c) => (c.app.project.as_ref().map(|p| p.uuid().to_owned()), c.app.project.as_ref().map_or(0, |p| p.images().len()), true),
        Err(_) => (None, 0, false),
    };
    if !live {
        return;
    }
    let probe_done = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let p = s.probe.as_ref()?;
        let result = p.job.poll()?;
        let uuid = p.uuid.clone();
        s.probe = None;
        Some((uuid, result))
    });
    if let Some((probed_for, Ok(JobResult::Done(found)))) = probe_done {
        let count = found.rated_count();
        if count > 0 && uuid.as_deref() == Some(probed_for.as_str()) {
            STATE.with(|s| s.borrow_mut().offer = Some((probed_for, found)));
        }
    }
    let shown = STATE.with(|s| {
        let mut s = s.borrow_mut();
        // The offer belongs to the project it was found for.
        if s.offer.as_ref().is_some_and(|(u, _)| uuid.as_deref() != Some(u.as_str())) {
            s.offer = None;
        }
        s.offer.as_ref().map_or(0, |(_, f)| f.rated_count())
    });
    let want = if g.get_open() { 0 } else { shown as i32 };
    if g.get_banner_count() != want {
        g.set_banner_count(want);
    }
    let Some(uuid) = uuid else { return };
    let due = STATE.with(|s| {
        let s = s.borrow();
        probe_due(s.probed.as_ref(), &uuid, images, &s.dismissed, s.probe.is_some() || s.job.is_some())
    });
    if !due {
        return;
    }
    STATE.with(|s| s.borrow_mut().probed = Some((uuid.clone(), images)));
    // The quiet look only counts ratings; keywords are merged by the dialog.
    let opts = XmpOptions { merge_keywords: false, ..Default::default() };
    let Ok(c) = ctx.try_borrow() else { return };
    let Some(p) = c.app.project.as_ref() else { return };
    let (targets, skipped) = pick_targets(p.images(), &opts);
    if targets.is_empty() {
        return;
    }
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.offer = None;
        s.probe = Some(Probe { job: XmpJob::start(targets, skipped, opts), uuid });
    });
}

pub fn install(ui: &MainWindow, ctx: &Shared) -> slint::Timer {
    let g = ui.global::<XmpUi>();
    g.on_start({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                start(&ui, &c);
            }
        }
    });
    g.on_cancel(|| {
        STATE.with(|s| {
            if let Some(job) = s.borrow().job.as_ref() {
                job.cancel();
            }
        });
    });
    g.on_close({
        let w = ui.as_weak();
        move || {
            if let Some(ui) = w.upgrade() {
                if STATE.with(|s| s.borrow().job.is_none()) {
                    ui.global::<XmpUi>().set_open(false);
                }
            }
        }
    });
    g.on_banner_import({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                banner_import(&ui, &c);
            }
        }
    });
    g.on_banner_dismiss({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                banner_dismiss(&ui, &c);
            }
        }
    });
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), {
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                tick(&ui, &c);
            }
        }
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_project::ColorLabel;

    fn rating(r: i8) -> XmpCulling {
        XmpCulling { rating: Some(r), label: None, ..Default::default() }
    }

    const BOTH: XmpOptions = XmpOptions { sidecars: true, embedded: true, only_unrated: true, merge_keywords: true };

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rawgraph-slint-xmp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_sidecar_wins_over_the_embedded_packet() {
        let d = decide(&BOTH, &SourceRead::Read(rating(2)), &SourceRead::Read(rating(5)));
        assert_eq!(d, Decision::Use(rating(2), Origin::Sidecar));
        // Without a sidecar the embedded packet decides.
        assert_eq!(decide(&BOTH, &SourceRead::Absent, &SourceRead::Read(rating(5))), Decision::Use(rating(5), Origin::Embedded));
        // A sidecar that says nothing does not hide the embedded rating.
        let empty = SourceRead::Read(XmpCulling::default());
        assert_eq!(decide(&BOTH, &empty, &SourceRead::Read(rating(4))), Decision::Use(rating(4), Origin::Embedded));
        // Sidecar only / embedded only.
        let only_sidecar = XmpOptions { embedded: false, ..BOTH };
        assert_eq!(decide(&only_sidecar, &SourceRead::Absent, &SourceRead::Read(rating(5))), Decision::NoXmp);
        let only_embedded = XmpOptions { sidecars: false, ..BOTH };
        assert_eq!(decide(&only_embedded, &SourceRead::Read(rating(1)), &SourceRead::Read(rating(5))), Decision::Use(rating(5), Origin::Embedded));
    }

    #[test]
    fn broken_sources_are_errors_only_when_nothing_else_helps() {
        assert_eq!(decide(&BOTH, &SourceRead::Broken, &SourceRead::Read(rating(3))), Decision::Use(rating(3), Origin::Embedded));
        assert_eq!(decide(&BOTH, &SourceRead::Broken, &SourceRead::Absent), Decision::Error);
        assert_eq!(decide(&BOTH, &SourceRead::Absent, &SourceRead::Broken), Decision::Error);
        assert_eq!(decide(&BOTH, &SourceRead::Absent, &SourceRead::Absent), Decision::NoXmp);
        // A source that is switched off is never an error.
        let only_embedded = XmpOptions { sidecars: false, ..BOTH };
        assert_eq!(decide(&only_embedded, &SourceRead::Broken, &SourceRead::Absent), Decision::NoXmp);
    }

    fn with_keywords(rating: Option<i8>, keywords: &[&str]) -> XmpCulling {
        XmpCulling { rating, label: None, keywords: keywords.iter().map(|k| (*k).to_owned()).collect() }
    }

    #[test]
    fn keywords_of_both_sources_are_merged_while_the_rating_follows_the_sidecar() {
        let side = SourceRead::Read(with_keywords(Some(2), &["Food", "Reise|Graz"]));
        let emb = SourceRead::Read(with_keywords(Some(5), &["food", "Wedding"]));
        assert_eq!(decide(&BOTH, &side, &emb), Decision::Use(with_keywords(Some(2), &["Food", "Reise|Graz", "Wedding"]), Origin::Sidecar));
        // A sidecar with keywords only does not hide the rating of the embedded packet.
        let kw_only = SourceRead::Read(with_keywords(None, &["a"]));
        assert_eq!(decide(&BOTH, &kw_only, &emb), Decision::Use(with_keywords(Some(5), &["a", "food", "Wedding"]), Origin::Embedded));
        // Keywords alone are a result of their own.
        assert_eq!(decide(&BOTH, &kw_only, &SourceRead::Absent), Decision::Use(with_keywords(None, &["a"]), Origin::Sidecar));
        // Switched off: the same packets give no keywords (and nothing at all when there is no rating).
        let off = XmpOptions { merge_keywords: false, ..BOTH };
        assert_eq!(decide(&off, &side, &emb), Decision::Use(rating(2), Origin::Sidecar));
        assert_eq!(decide(&off, &kw_only, &SourceRead::Absent), Decision::NoXmp);
    }

    /// A project of PNGs written into `dir` (names in order), scanned.
    fn project_of(dir: &Path, names: &[&str]) -> Project {
        for n in names {
            rawgraph_io::save_srgb8(&dir.join(n), 8, 6, &[100u8; 8 * 6 * 3], 90, true).unwrap();
        }
        let mut p = Project::new();
        p.scan_folder(dir, false, &rawgraph_io::is_supported, &|_| None);
        p
    }

    fn id_of(p: &Project, name: &str) -> ImageId {
        p.images().iter().find(|e| e.file_name() == name).unwrap().id
    }

    #[test]
    fn only_unrated_skips_rated_and_missing_images() {
        let dir = scratch("targets");
        let mut p = project_of(&dir, &["a.png", "b.png", "c.png", "d.png"]);
        let (a, b, c, d) = (id_of(&p, "a.png"), id_of(&p, "b.png"), id_of(&p, "c.png"), id_of(&p, "d.png"));
        p.image_mut(b).unwrap().rating = 3;
        p.image_mut(c).unwrap().missing = true;
        p.image_mut(d).unwrap().flag = Flag::Pick;
        let ids = |t: &[Target]| t.iter().map(|t| t.id).collect::<Vec<_>>();
        let (t, skipped) = pick_targets(p.images(), &XmpOptions::default());
        assert_eq!((ids(&t), skipped), (vec![a, b, d], 0), "rated images are read for their keywords");
        let (t, skipped) = pick_targets(p.images(), &XmpOptions { merge_keywords: false, ..XmpOptions::default() });
        assert_eq!((ids(&t), skipped), (vec![a], 2), "without keywords there is nothing to do for them");
        let (t, skipped) = pick_targets(p.images(), &XmpOptions { only_unrated: false, ..BOTH });
        assert_eq!((ids(&t), skipped), (vec![a, b, d], 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    const SIDECAR_XML: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="RATING" xmp:Label="Red"/></rdf:RDF></x:xmpmeta>"#;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    /// A PNG at `path`, with `packet` embedded as an uncompressed iTXt chunk before IEND.
    fn png(path: &Path, packet: Option<&str>) {
        rawgraph_io::save_srgb8(path, 8, 8, &[100u8; 8 * 8 * 3], 90, true).unwrap();
        if let Some(p) = packet {
            let mut bytes = std::fs::read(path).unwrap();
            let iend = bytes.len() - 12;
            let mut data = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
            data.extend_from_slice(p.as_bytes());
            let mut chunk = Vec::new();
            chunk.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut body = b"iTXt".to_vec();
            body.extend_from_slice(&data);
            chunk.extend_from_slice(&body);
            chunk.extend_from_slice(&crc32(&body).to_be_bytes());
            bytes.splice(iend..iend, chunk);
            std::fs::write(path, bytes).unwrap();
        }
    }

    fn run(job: XmpJob) -> XmpFound {
        let t = Instant::now();
        while t.elapsed().as_secs() < 30 {
            match job.poll() {
                Some(Ok(JobResult::Done(f))) => return f,
                Some(_) => panic!("job did not finish normally"),
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        panic!("timeout");
    }

    #[test]
    fn real_files_sidecar_and_embedded_with_precedence() {
        let dir = scratch("real");
        let p = |n: &str| dir.join(n);
        // a: sidecar 2 + embedded 5 -> 2.  b: embedded 4 only.  c: no XMP.  d: broken sidecar, no packet.  e: sidecar Rating -1.
        png(&p("a.png"), Some(&SIDECAR_XML.replace("RATING", "5")));
        std::fs::write(p("a.xmp"), SIDECAR_XML.replace("RATING", "2")).unwrap();
        png(&p("b.png"), Some(&SIDECAR_XML.replace("RATING", "4")));
        png(&p("c.png"), None);
        png(&p("d.png"), None);
        std::fs::write(p("d.xmp"), "<<< not xml").unwrap();
        png(&p("e.png"), None);
        std::fs::write(p("e.xmp"), SIDECAR_XML.replace("RATING", "-1")).unwrap();
        let mut project = Project::new();
        project.scan_folder(&dir, false, &rawgraph_io::is_supported, &|_| None);
        let (targets, skipped) = pick_targets(project.images(), &XmpOptions::default());
        assert_eq!((targets.len(), skipped), (5, 0));
        let found = run(XmpJob::start(targets, skipped, XmpOptions::default()));
        assert_eq!((found.items.len(), found.without_xmp, found.errors), (3, 1, 1));
        let (summary, changed) = apply(&mut project, &found);
        assert_eq!((summary.changed, summary.unchanged, summary.without_xmp, summary.errors), (3, 0, 1, 1));
        assert_eq!((summary.from_sidecar, summary.from_embedded), (2, 1));
        assert_eq!(changed.len(), 3);
        let by = |n: &str| project.images().iter().find(|e| e.file_name() == n).unwrap();
        assert_eq!(by("a.png").rating, 2, "the sidecar wins");
        assert_eq!(by("a.png").color_label, Some(ColorLabel::Red));
        assert_eq!(by("b.png").rating, 4, "embedded when there is no sidecar");
        assert_eq!(by("e.png").flag, Flag::Reject);
        assert_eq!(by("c.png").rating, 0);
        // The image files and sidecars are untouched by the import (read only).
        assert!(std::fs::read_to_string(p("a.xmp")).unwrap().contains("Rating=\"2\""));
        // Second run: "only unrated" without keywords skips the three imported images ...
        let (targets, skipped) = pick_targets(project.images(), &XmpOptions { merge_keywords: false, ..XmpOptions::default() });
        assert_eq!((targets.len(), skipped), (2, 3));
        // ... with keywords it still reads them (only their rating, flag and label stay as they are).
        let (targets, skipped) = pick_targets(project.images(), &XmpOptions::default());
        assert_eq!((targets.len(), skipped), (5, 0));
        // Switching it off re-reads everything; nothing changes any more.
        let all = XmpOptions { only_unrated: false, ..BOTH };
        let (targets, skipped) = pick_targets(project.images(), &all);
        let found = run(XmpJob::start(targets, skipped, all));
        let (summary, _) = apply(&mut project, &found);
        assert_eq!((summary.changed, summary.unchanged), (0, 3));
        assert_eq!(found.rated_count(), 2, "a and b carry star ratings; e is a reject");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_rating_of_an_already_rated_image_is_kept_but_its_keywords_are_merged() {
        let dir = scratch("keep");
        let packet = SIDECAR_XML.replace("RATING", "5").replace(
            "xmp:Label=\"Red\"/>",
            "xmp:Label=\"Red\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:subject><rdf:Bag><rdf:li>Wörthersee</rdf:li></rdf:Bag></dc:subject></rdf:Description>",
        );
        let mut project = project_of(&dir, &["a.png"]);
        std::fs::write(dir.join("a.xmp"), &packet).unwrap();
        let a = id_of(&project, "a.png");
        project.image_mut(a).unwrap().rating = 2;
        let (targets, skipped) = pick_targets(project.images(), &BOTH);
        let found = run(XmpJob::start(targets, skipped, BOTH));
        let (summary, changed) = apply(&mut project, &found);
        assert_eq!((summary.changed, changed.len()), (1, 1));
        let e = project.image(a).unwrap();
        assert_eq!((e.rating, e.color_label), (2, None), "rating and label stay when asked");
        assert_eq!(e.keywords, vec!["Wörthersee".to_owned()]);
        // The same data again changes nothing.
        let (targets, skipped) = pick_targets(project.images(), &BOTH);
        let found = run(XmpJob::start(targets, skipped, BOTH));
        assert_eq!(apply(&mut project, &found).0.changed, 0);
        // Without "only unrated" the XMP rating replaces it.
        let all = XmpOptions { only_unrated: false, ..BOTH };
        let (targets, skipped) = pick_targets(project.images(), &all);
        let found = run(XmpJob::start(targets, skipped, all));
        apply(&mut project, &found);
        assert_eq!(project.image(a).unwrap().rating, 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_gives_no_result_to_apply() {
        let dir = scratch("cancel");
        let mut targets = Vec::new();
        for i in 0..40 {
            let path = dir.join(format!("{i}.png"));
            png(&path, Some(&SIDECAR_XML.replace("RATING", "3")));
            targets.push(Target { id: ImageId(i + 1), path });
        }
        let flag = Arc::new(AtomicBool::new(true));
        let job = XmpJob::start_with_cancel(targets, 0, BOTH, flag);
        let t = Instant::now();
        loop {
            match job.poll() {
                Some(Ok(JobResult::Cancelled)) => break,
                Some(Ok(JobResult::Done(_))) => panic!("cancelled before it started: must not report Done"),
                Some(Err(())) => panic!("worker died"),
                None if t.elapsed().as_secs() > 30 => panic!("timeout"),
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        assert_eq!(job.progress(), 0, "nothing was read after the cancel");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fake_targets(n: u64) -> Vec<Target> {
        (1..=n).map(|i| Target { id: ImageId(i), path: PathBuf::from(format!("/share/IMG_{i}.CR3")) }).collect()
    }

    /// A reader that takes a while (like a network share) and watches how many reads overlap.
    fn slow_reader<'a>(live: &'a AtomicUsize, peak: &'a AtomicUsize) -> impl Fn(&Path) -> Decision + Sync + 'a {
        move |path: &Path| {
            let now = live.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            // Later files finish first, so a wrong order would show.
            let n: u64 = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.trim_start_matches("IMG_").parse().ok()).unwrap_or(0);
            std::thread::sleep(Duration::from_millis(40u64.saturating_sub(n % 40)));
            live.fetch_sub(1, Ordering::SeqCst);
            match n % 3 {
                0 => Decision::NoXmp,
                1 => Decision::Use(rating((n % 5) as i8 + 1), Origin::Sidecar),
                _ => Decision::Error,
            }
        }
    }

    #[test]
    fn files_are_read_in_parallel_but_never_more_than_the_pool_size_and_in_order() {
        let targets = fake_targets(64);
        let (live, peak, done) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
        let reader = slow_reader(&live, &peak);
        let parallel = read_all(&targets, XMP_READ_THREADS, &AtomicBool::new(false), &done, &reader);
        let peak = peak.load(Ordering::SeqCst);
        assert!((2..=XMP_READ_THREADS).contains(&peak), "reads overlap but never exceed the pool size: {peak}");
        assert_eq!(done.load(Ordering::SeqCst), 64, "progress counts every file");
        // Identical to reading one after the other, in target order.
        let serial = read_all(&targets, 1, &AtomicBool::new(false), &AtomicUsize::new(0), &reader);
        assert_eq!(parallel, serial);
        assert_eq!(parallel.iter().flatten().map(|(id, _)| id.0).collect::<Vec<_>>(), (1..=64).collect::<Vec<_>>());
        // Nothing to read is fine too.
        assert!(read_all(&[], 4, &AtomicBool::new(false), &AtomicUsize::new(0), &reader).is_empty());
    }

    #[test]
    fn a_cancelled_read_starts_no_new_file() {
        let targets = fake_targets(50);
        let (live, peak, done) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
        let cancel = AtomicBool::new(false);
        let reader = slow_reader(&live, &peak);
        let results = read_all(&targets, 4, &cancel, &done, &|p: &Path| {
            cancel.store(true, Ordering::SeqCst);
            reader(p)
        });
        assert!(results.iter().filter(|r| r.is_some()).count() <= 4 + 1, "only the reads that were already running finish");
        assert_eq!(results.len(), 50);
    }

    #[test]
    fn errors_stay_per_file_in_a_parallel_read() {
        let dir = scratch("errors");
        let mut targets = Vec::new();
        for i in 0..40u64 {
            let path = dir.join(format!("{i}.png"));
            match i % 4 {
                0 => png(&path, Some(&SIDECAR_XML.replace("RATING", "3"))),
                1 => {
                    png(&path, None);
                    std::fs::write(path.with_extension("xmp"), "<<< broken").unwrap();
                }
                _ => png(&path, None),
            }
            targets.push(Target { id: ImageId(i + 1), path });
        }
        let found = run(XmpJob::start(targets, 0, BOTH));
        assert_eq!((found.items.len(), found.errors, found.without_xmp), (10, 10, 20));
        let ids: Vec<u64> = found.items.iter().map(|(id, _, _)| id.0).collect();
        assert_eq!(ids, (0..40u64).filter(|i| i % 4 == 0).map(|i| i + 1).collect::<Vec<_>>(), "found items stay in image order");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn imported_keywords_are_added_to_the_images_and_never_removed() {
        let dir = scratch("keywords");
        let packet = SIDECAR_XML.replace("RATING", "3").replace(
            "xmp:Label=\"Red\"/>",
            "xmp:Label=\"Red\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:lr=\"http://ns.adobe.com/lightroom/1.0/\"><dc:subject><rdf:Bag><rdf:li>Wörthersee</rdf:li><rdf:li>日本</rdf:li></rdf:Bag></dc:subject><lr:hierarchicalSubject><rdf:Bag><rdf:li>Reise|Österreich|Wörthersee</rdf:li></rdf:Bag></lr:hierarchicalSubject></rdf:Description>",
        );
        let mut project = project_of(&dir, &["a.png", "b.png"]);
        std::fs::write(dir.join("a.xmp"), &packet).unwrap();
        let a = id_of(&project, "a.png");
        project.set_keywords(a, &["Mine".to_owned()]);
        let all = XmpOptions { only_unrated: false, ..BOTH };
        let (targets, skipped) = pick_targets(project.images(), &all);
        let found = run(XmpJob::start(targets, skipped, all));
        let (summary, changed) = apply(&mut project, &found);
        assert_eq!((summary.changed, changed.len()), (1, 1));
        let kw = &project.image(a).unwrap().keywords;
        assert_eq!(kw, &vec!["Mine".to_owned(), "Reise|Österreich|Wörthersee".to_owned(), "日本".to_owned()], "added to the existing keyword, nothing removed");
        // Without "merge keywords" they are not read.
        let mut other = project_of(&dir, &["a.png", "b.png"]);
        let off = XmpOptions { merge_keywords: false, only_unrated: false, ..BOTH };
        let (targets, skipped) = pick_targets(other.images(), &off);
        let found = run(XmpJob::start(targets, skipped, off));
        apply(&mut other, &found);
        assert!(other.images().iter().all(|e| e.keywords.is_empty()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keywords_written_by_the_exporter_read_back_through_the_import() {
        let dir = scratch("roundtrip");
        let keywords: Vec<String> = vec!["Reise|Österreich|Wörthersee".into(), "Tom & <Jerry>".into(), "日本".into(), "Food".into()];
        let wanted = rawgraph_core::keywords::normalize_keywords(&keywords);
        let md = rawgraph_io::ExportMetadata { keywords: keywords.clone(), ..Default::default() };
        let options = rawgraph_io::SaveOptions { overwrite: true, metadata: Some(md), ..Default::default() };
        let rgb: Vec<u8> = (0..16 * 16).flat_map(|i| [i as u8, 90, 160]).collect();
        for name in ["k.jpg", "k.png", "k.tif"] {
            let path = dir.join(name);
            rawgraph_io::save_srgb8_with(&path, 16, 16, &rgb, &options).unwrap();
            match read_target(&path, &BOTH) {
                Decision::Use(c, Origin::Embedded) => assert_eq!(c.keywords, wanted, "{}", path.display()),
                other => panic!("{}: {other:?}", path.display()),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn summary_texts_and_progress() {
        let s = XmpSummary { changed: 3, unchanged: 2, skipped_rated: 2, without_xmp: 1, errors: 0, from_sidecar: 2, from_embedded: 1 };
        assert_eq!(s.rows(), [("Changed", 3), ("Unchanged", 2), ("Without XMP", 1), ("Errors", 0)]);
        assert_eq!(s.note(Some(12)), "2 already rated here (skipped)   |   2 from sidecars, 1 embedded   |   12 ms");
        assert_eq!(XmpSummary::default().note(None), "0 from sidecars, 0 embedded");
        assert_eq!(progress_text(5, 20), (0.25, "Reading 5/20".to_owned()));
        assert_eq!(progress_text(0, 0).0, 0.0);
    }

    #[test]
    fn the_banner_offer_drops_images_rated_meanwhile_and_the_look_is_due_once_per_state() {
        let dir = scratch("offer");
        let mut project = project_of(&dir, &["a.png", "b.png"]);
        let (a, b) = (id_of(&project, "a.png"), id_of(&project, "b.png"));
        let mut found = XmpFound { items: vec![(a, rating(4), Origin::Sidecar), (b, rating(5), Origin::Sidecar)], ..Default::default() };
        assert_eq!(found.rated_count(), 2);
        project.image_mut(b).unwrap().rating = 1;
        offer_items(&mut found, &project);
        assert_eq!(found.items.iter().map(|(id, _, _)| *id).collect::<Vec<_>>(), vec![a]);
        // The look: not for an empty project, a dismissed one, while busy, or twice for the same state.
        let none = HashSet::new();
        let dismissed: HashSet<String> = ["p".to_owned()].into();
        assert!(probe_due(None, "p", 3, &none, false));
        assert!(!probe_due(None, "p", 0, &none, false));
        assert!(!probe_due(None, "p", 3, &dismissed, false));
        assert!(!probe_due(None, "p", 3, &none, true));
        assert!(same_project("p", Some("p")) && !same_project("p", Some("q")) && !same_project("p", None));
        let seen = ("p".to_owned(), 3);
        assert!(!probe_due(Some(&seen), "p", 3, &none, false));
        assert!(probe_due(Some(&seen), "p", 4, &none, false), "the image list changed");
        assert!(probe_due(Some(&seen), "q", 3, &none, false), "another project");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
