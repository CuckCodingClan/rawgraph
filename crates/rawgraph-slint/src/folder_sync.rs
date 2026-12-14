//! Background source-folder sync, staged (`rawgraph_project::staged`): the
//! user sees the files first, the slow work follows in the background.
//! 1. `check`: the worker fingerprints the folders (names, sizes, mtimes; no file is opened) and
//!    reports which ones changed since they were last scanned. The UI sends only folder paths,
//!    so the periodic check costs the UI nothing even for a large project.
//! 2. `scan`, only for changed folders (the UI sends a snapshot of the project):
//!    a. listing: the directory is read, no file is opened. The entries (hash and metadata still
//!    pending) are sent at once (`Reply::Listed`) and merged into the live project, so tiles
//!    and the viewer work immediately;
//!    b. hashing in visible-first order (`Progress::prioritize`), results streamed in small
//!    batches (`Reply::Hashed`; renamed files are relinked there);
//!    c. deferred capture metadata, streamed the same way (`Reply::Metadata`), in two passes (#145):
//!    the capture data of files never read comes first from the file header only
//!    (`rawgraph_io::read_header_capture`, many reads in flight, before the hashing, because the
//!    timeline and sorting wait for it), the full read (white balance, size, camera angles) follows
//!    after the hashing on two low-priority threads;
//!    d. `Reply::Finished` with the folders that may be remembered as scanned.
//!
//! The UI merges every batch with `Project::merge_scanned` / `merge_capture` (edits made
//! meanwhile are kept).
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rawgraph_core::{CaptureInfo, ImageId};
use rawgraph_project::staged::{needs_metadata, CatalogScan, HashQueue, Listing};
use rawgraph_project::{fingerprint_folder, FolderFingerprint, ImageEntry, Project};

pub type Folder = (PathBuf, bool);
type Known = HashMap<(String, Folder), FolderFingerprint>;

/// Results of a running scan are published at most this often (the first one at once).
const BATCH: Duration = Duration::from_millis(150);
/// Metadata and hash-only changes mark the project dirty (and refresh the filters) at most this often.
const DIRTY_EVERY: Duration = Duration::from_secs(2);
/// Header reads in flight (#145). Each read is a few hundred kilobytes and mostly waits for the network,
/// so a network drive gets more of them than a local disk.
const HEADER_THREADS_NETWORK: usize = 8;
const HEADER_THREADS_LOCAL: usize = 4;
/// Full metadata reads (the RAW decoder) after the header pass, at low priority.
const FULL_THREADS: usize = 2;

/// What the running scan is doing (status bar).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Hashing (and listing, see `Progress::listing`).
    Indexing,
    /// Capture data from the file headers.
    Capture,
    /// The full metadata read.
    Details,
}

impl Stage {
    /// Status bar text in front of the counts.
    pub fn verb(self) -> &'static str {
        match self {
            Stage::Indexing => "Indexing",
            Stage::Capture => "Reading capture data",
            Stage::Details => "Reading metadata",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Stage::Capture,
            2 => Stage::Details,
            _ => Stage::Indexing,
        }
    }
}

enum Request {
    Check { project: String, folders: Vec<Folder> },
    Scan { project: Box<Project>, folders: Vec<(Folder, FolderFingerprint)> },
    /// Hash and read the metadata of single files added by hand (dropped or chosen).
    Index { project: Box<Project>, ids: Vec<ImageId> },
}

/// Entries of one stage of a scan, for the project `project` (uuid).
pub struct Batch {
    pub project: String,
    pub entries: Vec<ImageEntry>,
}

pub enum Reply {
    /// These folders differ from their last scan (or were never scanned).
    Changed { project: String, folders: Vec<(Folder, FolderFingerprint)> },
    /// A folder was listed: its files, hash and metadata still pending.
    Listed(Batch),
    /// Files whose content hash is known now (relinked files included).
    Hashed(Batch),
    /// Files whose capture metadata is known now.
    Metadata(Batch),
    /// The scan ended (finished or cancelled).
    Finished(Box<ScanResult>),
}

pub struct ScanResult {
    /// Uuid of the project the scan was made for.
    pub project: String,
    pub added: usize,
    pub relinked: usize,
    pub updated: usize,
    pub failed: usize,
    /// Folders scanned cleanly and unchanged meanwhile. They become "known" only when the UI applied
    /// this result (`Worker::accept`); a discarded result leaves them unknown so the next check rescans.
    pub confirmed: Vec<(Folder, FolderFingerprint)>,
    /// Entries whose `missing` flag changed (the files were checked at the end of the scan).
    pub missing: Vec<ImageEntry>,
    /// What Library > Last scan report shows (counts and the files that could not be read).
    pub report: LastScan,
}

/// The report of one finished scan, kept by the worker for Library > Last scan report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LastScan {
    pub added: usize,
    pub unchanged: usize,
    pub relinked: usize,
    pub updated: usize,
    pub cancelled: bool,
    /// File and why it could not be read.
    pub failed: Vec<(PathBuf, String)>,
}

/// Which folders need a scan: unknown ones and those whose fingerprint differs.
pub fn changed_folders(known: &Known, project: &str, measured: Vec<(Folder, FolderFingerprint)>) -> Vec<(Folder, FolderFingerprint)> {
    measured.into_iter().filter(|(f, fp)| known.get(&(project.to_owned(), f.clone())) != Some(fp)).collect()
}

/// "Source folders updated: 3 new, 1 renamed or moved"; empty when nothing changed.
pub fn summary(r: &ScanResult) -> String {
    let mut parts = Vec::new();
    if r.added > 0 {
        parts.push(format!("{} new", r.added));
    }
    if r.relinked > 0 {
        parts.push(format!("{} renamed or moved", r.relinked));
    }
    if r.updated > 0 {
        parts.push(format!("{} changed", r.updated));
    }
    if r.failed > 0 {
        parts.push(format!("{} unreadable", r.failed));
    }
    if parts.is_empty() { String::new() } else { format!("Source folders updated: {}", parts.join(", ")) }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Progress of the running scan, shared between the worker and the UI (status bar). The worker
/// writes counters, the UI reads them every tick and may ask for a cancel or name the images it
/// wants hashed first.
#[derive(Default)]
pub struct Progress {
    active: AtomicBool,
    done: AtomicUsize,
    total: AtomicUsize,
    cancel: AtomicBool,
    /// The folder is being listed (`listed` files so far); `done`/`total` are not meaningful yet.
    listing: AtomicBool,
    listed: AtomicUsize,
    folder: Mutex<String>,
    /// (version, images) the UI wants hashed first (the gallery's visible rows, the viewed image).
    wanted: Mutex<(u64, Vec<ImageId>)>,
    /// `Stage` as a number: what `done` / `total` count.
    stage: AtomicU8,
}

impl Progress {
    /// A scan was queued (UI thread): the bar shows at once.
    fn begin(&self) {
        self.done.store(0, Ordering::Relaxed);
        self.total.store(0, Ordering::Relaxed);
        self.cancel.store(false, Ordering::Relaxed);
        self.listing.store(true, Ordering::Relaxed);
        self.listed.store(0, Ordering::Relaxed);
        self.stage.store(0, Ordering::Relaxed);
        *lock(&self.wanted) = (0, Vec::new());
        self.active.store(true, Ordering::Relaxed);
    }

    fn set_stage(&self, stage: Stage) {
        self.stage.store(stage as u8, Ordering::Relaxed);
    }

    /// What the counts of [`Progress::snapshot`] are about.
    pub fn stage(&self) -> Stage {
        Stage::from_u8(self.stage.load(Ordering::Relaxed))
    }

    /// The scan ended.
    fn end(&self) {
        self.active.store(false, Ordering::Relaxed);
        self.listing.store(false, Ordering::Relaxed);
    }

    fn set(&self, done: usize, total: usize) {
        self.done.store(done, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    fn start_listing(&self, folder: &Path) {
        let name = folder.file_name().map_or_else(|| folder.display().to_string(), |n| n.to_string_lossy().into_owned());
        *lock(&self.folder) = name;
        self.listed.store(0, Ordering::Relaxed);
        self.listing.store(true, Ordering::Relaxed);
    }

    fn start_indexing(&self) {
        self.listing.store(false, Ordering::Relaxed);
        self.set_stage(Stage::Indexing);
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// `(files done, files in total)` while a scan runs; the total is 0 until the folder is listed.
    pub fn snapshot(&self) -> Option<(usize, usize)> {
        self.active.load(Ordering::Relaxed).then(|| (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed)))
    }

    /// `(folder name, files found so far)` while a folder is being listed.
    pub fn listing(&self) -> Option<(String, usize)> {
        (self.active.load(Ordering::Relaxed) && self.listing.load(Ordering::Relaxed)).then(|| (lock(&self.folder).clone(), self.listed.load(Ordering::Relaxed)))
    }

    /// The images to hash first, most wanted first (UI thread, every tick; cheap when unchanged).
    pub fn prioritize(&self, wanted: &[ImageId]) {
        let mut w = lock(&self.wanted);
        if w.1 != wanted {
            w.0 += 1;
            w.1 = wanted.to_vec();
        }
    }

    /// The wanted list when it changed since version `seen`.
    fn wanted_since(&self, seen: u64) -> Option<(u64, Vec<ImageId>)> {
        let w = lock(&self.wanted);
        (w.0 != seen).then(|| (w.0, w.1.clone()))
    }

    /// Stops the running scan after the file in progress. What was listed stays in the project
    /// (files not hashed yet stay pending); the folders are not scanned again until their content
    /// changes or the project is opened again.
    pub fn cancel(&self) {
        if self.active.load(Ordering::Relaxed) {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn cancelling(&self) -> bool {
        self.active.load(Ordering::Relaxed) && self.is_cancelled()
    }
}

fn publish(send: &mut dyn FnMut(Reply) -> bool, progress: &Progress, project: &str, batch: &mut Vec<ImageEntry>, metadata: bool) {
    if batch.is_empty() {
        return;
    }
    let b = Batch { project: project.to_owned(), entries: std::mem::take(batch) };
    // A closed channel (the UI is gone) ends the scan like a cancel.
    if !send(if metadata { Reply::Metadata(b) } else { Reply::Hashed(b) }) {
        progress.cancel();
    }
}

fn due(last: Option<Instant>) -> bool {
    last.is_none_or(|t| t.elapsed() >= BATCH)
}

/// Capture data from the file header, the full read where the header reader has nothing (other
/// containers, damaged headers); `None` when neither can read the file.
fn header_or_full(path: &Path) -> Option<CaptureInfo> {
    rawgraph_io::read_header_capture(path).or_else(|_| rawgraph_io::read_capture_info(path)).ok()
}

fn full_read(path: &Path) -> Option<CaptureInfo> {
    rawgraph_io::read_capture_info(path).ok()
}

/// How one metadata pass runs: threads, their priority and the reader.
struct Pass<'a> {
    threads: usize,
    low_priority: bool,
    read: &'a (dyn Fn(&Path) -> Option<CaptureInfo> + Sync),
}

/// Reads the capture data of `jobs` on `pass.threads` threads in visible-first order (the UI's wanted
/// list, re-read before every file), merges each result with `Project::finish_capture` (content
/// values and library state are kept) and streams the entries in batches (`BATCH`).
/// Stops after the files in progress on a cancel. Returns how many results arrived.
fn read_captures(project: &mut Project, jobs: &[(ImageId, PathBuf)], pass: &Pass, progress: &Progress, uuid: &str, send: &mut dyn FnMut(Reply) -> bool) -> usize {
    let total = jobs.len();
    let mut done = 0usize;
    progress.set(0, total);
    if total == 0 {
        return 0;
    }
    let ids: Vec<ImageId> = jobs.iter().map(|j| j.0).collect();
    let shared = Mutex::new((HashQueue::for_ids(&ids), 0u64));
    let threads = pass.threads.clamp(1, 16).min(total);
    let (tx, rx) = mpsc::channel::<(usize, Option<CaptureInfo>)>();
    let mut batch: Vec<ImageEntry> = Vec::new();
    let mut last: Option<Instant> = None;
    let (read, low) = (pass.read, pass.low_priority);
    std::thread::scope(|s| {
        for _ in 0..threads {
            let tx = tx.clone();
            let shared = &shared;
            s.spawn(move || {
                if low {
                    crate::idle_preview::lower_priority();
                }
                loop {
                    if progress.is_cancelled() {
                        break;
                    }
                    let next = {
                        let mut guard = lock(shared);
                        if let Some((version, wanted)) = progress.wanted_since(guard.1) {
                            guard.1 = version;
                            guard.0.prioritize(&wanted);
                        }
                        guard.0.take()
                    };
                    let Some(i) = next else { break };
                    let Some((_, path)) = jobs.get(i) else { break };
                    if tx.send((i, read(path))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for (i, result) in rx {
            done += 1;
            if let Some(entry) = jobs.get(i).and_then(|(id, _)| project.finish_capture(*id, result)) {
                batch.push(entry);
            }
            progress.set(done, total);
            if due(last) && !batch.is_empty() {
                publish(send, progress, uuid, &mut batch, true);
                last = Some(Instant::now());
            }
        }
    });
    publish(send, progress, uuid, &mut batch, true);
    done
}

/// `ids` (in order, each once) with their paths, keeping only those `keep` accepts.
fn metadata_jobs(project: &Project, ids: impl IntoIterator<Item = ImageId>, keep: impl Fn(&CaptureInfo) -> bool) -> Vec<(ImageId, PathBuf)> {
    let mut seen = HashSet::new();
    ids.into_iter()
        .filter(|id| seen.insert(*id))
        .filter_map(|id| project.image(id).filter(|e| keep(&e.capture)).map(|e| (id, e.path.clone())))
        .collect()
}

/// Header reads in flight for these files: more on a network drive (latency-bound), fewer locally.
fn header_threads(jobs: &[(ImageId, PathBuf)]) -> usize {
    let network = jobs.first().is_some_and(|(_, p)| rawgraph_project::on_network_drive(p));
    if network { HEADER_THREADS_NETWORK } else { HEADER_THREADS_LOCAL }
}

/// Capture data from the file headers for every file of `ids` never read (`scan_pending`); see the module
/// documentation (stage c, first pass).
fn header_pass(project: &mut Project, ids: impl IntoIterator<Item = ImageId>, progress: &Progress, uuid: &str, send: &mut dyn FnMut(Reply) -> bool) {
    let jobs = metadata_jobs(project, ids, |c| c.scan_pending);
    if jobs.is_empty() {
        return;
    }
    progress.set_stage(Stage::Capture);
    let pass = Pass { threads: header_threads(&jobs), low_priority: false, read: &header_or_full };
    read_captures(project, &jobs, &pass, progress, uuid, send);
}

/// Phases 2 and 3 of one listed folder: the capture data from the file headers of files never read
/// (many reads in flight), the hashes (visible-first, several threads), then the full metadata read
/// of the files that need it (low priority). Returns `(done, total)` of the hashing of this folder.
fn index(project: &mut Project, scan: &mut CatalogScan, uuid: &str, progress: &Progress, send: &mut dyn FnMut(Reply) -> bool, base: (usize, usize)) -> (usize, usize) {
    // Capture times first (#145): the timeline, sorting and grouping wait for them, the hashes only
    // feed the thumbnail cache and relinking. A header read costs about what a hash costs.
    let early: Vec<ImageId> = scan.hashes.iter().filter_map(|j| j.id).chain(scan.metadata.iter().copied()).collect();
    header_pass(project, early, progress, uuid, send);
    if progress.is_cancelled() {
        return (0, 0);
    }
    progress.set_stage(Stage::Indexing);
    let jobs = scan.hashes.len();
    let total = jobs;
    let mut done = 0usize;
    progress.set(base.0, base.1 + total);
    let mut batch: Vec<ImageEntry> = Vec::new();
    let mut last: Option<Instant> = None;
    if jobs > 0 {
        let paths: Vec<PathBuf> = scan.hashes.iter().map(|j| j.path.clone()).collect();
        let shared = Mutex::new((HashQueue::new(&scan.hashes), 0u64));
        let threads = project.scan_threads().clamp(1, 8).min(jobs);
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|s| {
            for _ in 0..threads {
                let tx = tx.clone();
                let (shared, paths) = (&shared, &paths);
                s.spawn(move || loop {
                    if progress.is_cancelled() {
                        break;
                    }
                    let next = {
                        let mut guard = lock(shared);
                        if let Some((version, wanted)) = progress.wanted_since(guard.1) {
                            guard.1 = version;
                            guard.0.prioritize(&wanted);
                        }
                        guard.0.take()
                    };
                    let Some(i) = next else { break };
                    if tx.send((i, rawgraph_project::content_hash(&paths[i]))).is_err() {
                        break;
                    }
                });
            }
            drop(tx);
            for (i, result) in rx {
                done += 1;
                if let Some(entry) = scan.finish_hash(project, i, result) {
                    batch.push(entry);
                }
                progress.set(base.0 + done, base.1 + total);
                if due(last) && !batch.is_empty() {
                    publish(send, progress, uuid, &mut batch, false);
                    last = Some(Instant::now());
                }
            }
        });
        publish(send, progress, uuid, &mut batch, false);
    }
    if progress.is_cancelled() {
        return (done, total);
    }
    // The full read (white balance, developed size, camera angles, maker-note lens names) of every file
    // that needs it, header-read ones included, on few low-priority threads: the viewer, the thumbnails
    // and the content pass keep the cores and the network. Files the header pass did not reach (relinked
    // or added during the hashing) get their capture data here too.
    let ids = std::mem::take(&mut scan.metadata);
    // Files that became known during the hashing (relinked, or new after all) and were never read get
    // their capture data from the header first, like the others.
    header_pass(project, ids.iter().copied(), progress, uuid, send);
    if progress.is_cancelled() {
        return (done, total);
    }
    let jobs = metadata_jobs(project, ids, needs_metadata);
    if !jobs.is_empty() {
        progress.set_stage(Stage::Details);
        let pass = Pass { threads: FULL_THREADS, low_priority: true, read: &full_read };
        read_captures(project, &jobs, &pass, progress, uuid, send);
    }
    (done, total)
}

/// Hash and metadata of single files added by hand (their entries are in the project already,
/// pending). Same stages, batches and merging as a folder scan, without listing a folder.
fn index_files(mut project: Project, ids: &[ImageId], progress: &Progress, send: &mut dyn FnMut(Reply) -> bool) -> ScanResult {
    let uuid = project.uuid().to_owned();
    progress.start_indexing();
    let mut scan = project.index_pending(ids);
    let mut failed = 0;
    let mut report = LastScan::default();
    if !scan.hashes.is_empty() || !scan.metadata.is_empty() {
        index(&mut project, &mut scan, &uuid, progress, send, (0, 0));
        failed = scan.report.failed.len();
        report.failed = scan.report.failed.clone();
    }
    report.cancelled = progress.is_cancelled();
    ScanResult { project: uuid, added: 0, relinked: 0, updated: 0, failed, confirmed: Vec::new(), missing: Vec::new(), report }
}

fn scan(mut project: Project, folders: Vec<(Folder, FolderFingerprint)>, progress: &Progress, send: &mut dyn FnMut(Reply) -> bool) -> ScanResult {
    let uuid = project.uuid().to_owned();
    let (mut added, mut relinked, mut updated, mut failed) = (0, 0, 0, 0);
    let mut confirmed = Vec::new();
    let mut last = LastScan::default();
    // Files of the folders finished so far, so one bar covers all folders of the request.
    let (mut done_before, mut total_before) = (0usize, 0usize);
    for ((folder, recursive), fp) in folders {
        if progress.is_cancelled() {
            // Cancelled: the remaining folders count as seen, or the next check would start them again.
            confirmed.push(((folder, recursive), fp));
            continue;
        }
        progress.start_listing(&folder);
        let mut scan = project.list_catalog(&folder, recursive, &rawgraph_io::is_supported, &mut |event| {
            let (Listing::Counting(n) | Listing::Count(n)) = event;
            progress.listed.store(n, Ordering::Relaxed);
            !progress.is_cancelled()
        });
        progress.start_indexing();
        if !scan.report.cancelled {
            let entries = std::mem::take(&mut scan.entries);
            let alive = entries.is_empty() || send(Reply::Listed(Batch { project: uuid.clone(), entries }));
            if alive {
                let (done, total) = index(&mut project, &mut scan, &uuid, progress, &mut *send, (done_before, total_before));
                done_before += done;
                total_before += total;
            } else {
                progress.cancel();
            }
        }
        let report = &scan.report;
        added += report.added.len();
        relinked += report.relinked.len();
        updated += report.updated.len();
        failed += report.failed.len();
        last.unchanged += report.unchanged;
        last.cancelled |= report.cancelled;
        last.failed.extend(report.failed.iter().cloned());
        // Only a clean (or user-cancelled) scan of a folder that did not change meanwhile is
        // remembered; otherwise the next check scans it again.
        let still = fingerprint_folder(&folder, recursive, &rawgraph_io::is_supported).ok();
        // (They are marked known only when the UI applies the result: `Worker::accept`.)
        if (report.failed.is_empty() || report.cancelled || progress.is_cancelled()) && still.as_ref() == Some(&fp) {
            confirmed.push(((folder, recursive), fp));
        }
    }
    let was: Vec<bool> = project.images().iter().map(|e| e.missing).collect();
    project.refresh_missing();
    let missing = project.images().iter().zip(was).filter(|(e, was)| e.missing != *was).map(|(e, _)| e.clone()).collect();
    let report = LastScan { added, relinked, updated, cancelled: last.cancelled || progress.is_cancelled(), ..last };
    ScanResult { project: uuid, added, relinked, updated, failed, confirmed, missing, report }
}

pub struct Worker {
    tx: Sender<Request>,
    rx: Receiver<Reply>,
    /// Files added by hand (dropped or chosen) that still need their hash and metadata; started
    /// as soon as the worker is free (`start_queued`).
    pub queued: Vec<ImageId>,
    /// A request is out; the next one waits (folders dropped meanwhile are picked up then).
    pub busy: bool,
    /// The folder list of the last check: a different list (a folder dropped or chosen) is checked at once.
    pub last: Vec<Folder>,
    /// Fingerprints of folders as they were when last scanned completely and applied.
    known: Arc<Mutex<Known>>,
    /// Counters of the running scan (status bar) and its cancel flag.
    pub progress: Arc<Progress>,
    /// Scan uuid -> id in the live project, for the entries of the running scan merged so far.
    pub listed: HashMap<String, ImageId>,
    /// Scan results changed the project but it was not marked dirty yet (hash-only changes are throttled).
    unsaved: bool,
    last_dirty: Option<Instant>,
    /// Report of the last finished scan (Library > Last scan report); `None` until one finished.
    pub last_report: Option<LastScan>,
}

impl Worker {
    pub fn new() -> Self {
        let (tx, requests) = mpsc::channel::<Request>();
        let (replies, rx) = mpsc::channel::<Reply>();
        let known = Arc::new(Mutex::new(Known::new()));
        let shared = Arc::clone(&known);
        let progress = Arc::new(Progress::default());
        let thread_progress = progress.clone();
        std::thread::Builder::new()
            .name("rawgraph-folder-sync".into())
            .spawn(move || {
                while let Ok(request) = requests.recv() {
                    let sent = match request {
                        Request::Check { project, folders } => {
                            let measured = folders
                                .into_iter()
                                .filter_map(|f| {
                                    let fp = fingerprint_folder(&f.0, f.1, &rawgraph_io::is_supported).ok()?;
                                    Some((f, fp))
                                })
                                .collect();
                            replies.send(Reply::Changed { folders: changed_folders(&lock(&shared), &project, measured), project }).is_ok()
                        }
                        Request::Scan { project, folders } => {
                            let result = scan(*project, folders, &thread_progress, &mut |r| replies.send(r).is_ok());
                            replies.send(Reply::Finished(Box::new(result))).is_ok()
                        }
                        Request::Index { project, ids } => {
                            let result = index_files(*project, &ids, &thread_progress, &mut |r| replies.send(r).is_ok());
                            replies.send(Reply::Finished(Box::new(result))).is_ok()
                        }
                    };
                    if !sent {
                        break;
                    }
                }
            })
            .expect("spawn folder sync thread");
        Self { tx, rx, queued: Vec::new(), busy: false, last: Vec::new(), known, progress, listed: HashMap::new(), unsaved: false, last_dirty: None, last_report: None }
    }

    /// Asks which of `folders` changed (cheap for the UI: only paths are sent).
    pub fn check(&mut self, project: &str, folders: Vec<Folder>) {
        if self.busy || folders.is_empty() {
            return;
        }
        self.last.clone_from(&folders);
        self.busy = self.tx.send(Request::Check { project: project.to_owned(), folders }).is_ok();
    }

    /// Scans the changed folders of a snapshot.
    pub fn scan(&mut self, project: &Project, folders: Vec<(Folder, FolderFingerprint)>) {
        self.progress.begin();
        self.listed.clear();
        self.busy = self.tx.send(Request::Scan { project: Box::new(project.clone()), folders }).is_ok();
        if !self.busy {
            self.progress.end();
        }
    }

    /// Queues files added by hand for hashing and metadata reading in the background.
    pub fn queue_files(&mut self, ids: &[ImageId]) {
        for id in ids {
            if !self.queued.contains(id) {
                self.queued.push(*id);
            }
        }
    }

    /// Starts the queued files when the worker is free (UI thread; sends a snapshot of the project).
    pub fn start_queued(&mut self, project: &Project) {
        if self.busy || self.queued.is_empty() {
            return;
        }
        let ids = std::mem::take(&mut self.queued);
        self.progress.begin();
        self.listed.clear();
        self.busy = self.tx.send(Request::Index { project: Box::new(project.clone()), ids }).is_ok();
        if !self.busy {
            self.progress.end();
        }
    }

    /// Called by the UI for a finished scan. Only when the result belongs to the project that is
    /// open (`live`) its folders are remembered; otherwise nothing is marked and false is returned.
    pub fn accept(&self, live: Option<&str>, result: &ScanResult) -> bool {
        let uuid = result.project.as_str();
        if live != Some(uuid) {
            return false;
        }
        let mut known = lock(&self.known);
        for (folder, fp) in &result.confirmed {
            known.insert((uuid.to_owned(), folder.clone()), fp.clone());
        }
        true
    }

    /// Everything the worker sent since the last call (bounded, the rest comes next tick).
    pub fn drain(&mut self) -> Vec<Reply> {
        let mut out = Vec::new();
        while out.len() < 256 {
            let Ok(reply) = self.rx.try_recv() else { break };
            match &reply {
                Reply::Changed { .. } => self.busy = false,
                Reply::Finished(result) => {
                    self.busy = false;
                    self.progress.end();
                    self.last_report = Some(result.report.clone());
                }
                _ => {}
            }
            out.push(reply);
        }
        out
    }

    /// Whether the project should be marked dirty now. `force`: the change is visible (new, moved,
    /// metadata); otherwise (a hash arrived) at most every few seconds, so Live Save does not
    /// write the whole project over and over while thousands of files are indexed.
    pub fn dirty_due(&mut self, changed: bool, force: bool) -> bool {
        self.unsaved |= changed;
        let due = self.unsaved && (force || self.last_dirty.is_none_or(|t| t.elapsed() >= DIRTY_EVERY));
        if due {
            self.unsaved = false;
            self.last_dirty = Some(Instant::now());
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(project: &Project, added: usize, relinked: usize, updated: usize, failed: usize) -> ScanResult {
        ScanResult { project: project.uuid().to_owned(), added, relinked, updated, failed, confirmed: Vec::new(), missing: Vec::new(), report: LastScan::default() }
    }

    fn fake_folder(n: usize) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp dir");
        for i in 0..n {
            std::fs::write(dir.path().join(format!("p{i}.jpg")), format!("fake picture {i}")).expect("write fake file");
        }
        dir
    }

    fn fingerprint(dir: &Path) -> FolderFingerprint {
        let Some(fp) = fingerprint_folder(dir, false, &rawgraph_io::is_supported).ok() else { panic!("fingerprint of the scratch folder") };
        fp
    }

    #[test]
    fn only_unknown_or_changed_folders_are_scanned() {
        let dir = std::env::temp_dir();
        let a: Folder = (dir.join("a"), false);
        let b: Folder = (dir.join("b"), true);
        let fp = |n: u64| FolderFingerprint::from_entries(vec![(PathBuf::from("x.jpg"), n, None)]);
        let mut known = Known::new();
        known.insert(("p".to_owned(), a.clone()), fp(1));
        let changed = changed_folders(&known, "p", vec![(a.clone(), fp(1)), (b.clone(), fp(1))]);
        assert_eq!(changed.iter().map(|c| &c.0).collect::<Vec<_>>(), vec![&b], "a is unchanged, b was never scanned");
        assert_eq!(changed_folders(&known, "p", vec![(a.clone(), fp(2))]).len(), 1, "a changed");
        assert_eq!(changed_folders(&known, "other project", vec![(a, fp(1))]).len(), 1, "fingerprints are per project");
    }

    #[test]
    fn progress_counts_only_while_a_scan_runs_and_cancel_needs_a_scan() {
        let p = Progress::default();
        assert_eq!(p.snapshot(), None);
        p.cancel();
        p.begin();
        assert!(!p.is_cancelled(), "a cancel without a scan is ignored");
        assert_eq!(p.snapshot(), Some((0, 0)));
        assert_eq!(p.listing().map(|l| l.1), Some(0), "a new scan starts by listing");
        p.start_indexing();
        assert_eq!(p.listing(), None);
        p.set(3, 10);
        assert_eq!(p.snapshot(), Some((3, 10)));
        p.cancel();
        assert!(p.cancelling());
        p.end();
        assert_eq!(p.snapshot(), None);
        assert!(!p.cancelling());
        p.begin();
        assert!(!p.is_cancelled(), "a new scan starts without the old cancel");
    }

    #[test]
    fn wanted_list_changes_only_bump_the_version_when_different() {
        let p = Progress::default();
        assert!(p.wanted_since(0).is_none());
        p.prioritize(&[ImageId(3), ImageId(1)]);
        let (version, wanted) = p.wanted_since(0).expect("first list");
        assert_eq!(wanted, [ImageId(3), ImageId(1)]);
        p.prioritize(&[ImageId(3), ImageId(1)]);
        assert!(p.wanted_since(version).is_none(), "the same list is not news");
        p.prioritize(&[ImageId(2)]);
        assert!(p.wanted_since(version).is_some());
    }

    #[test]
    fn a_cancelled_scan_adds_nothing_and_is_not_repeated_until_the_folder_changes() {
        let dir = std::env::temp_dir().join(format!("rawgraph-sync-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let folder: Folder = (dir.clone(), false);
        let fp = fingerprint(&dir);
        let progress = Progress::default();
        progress.begin();
        progress.cancel();
        let project = Project::default();
        let r = scan(project.clone(), vec![(folder.clone(), fp.clone())], &progress, &mut |_| true);
        assert_eq!(r.added, 0);
        assert_eq!(r.confirmed, vec![(folder, fp)], "remembered once applied, so the next check does not start it again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_are_listed_before_any_is_hashed_and_wanted_ones_are_hashed_first() {
        let dir = fake_folder(5);
        let folder: Folder = (dir.path().to_owned(), false);
        let mut project = Project::default();
        project.set_scan_threads(1);
        let progress = Progress::default();
        progress.begin();
        let mut replies: Vec<Reply> = Vec::new();
        let finished = scan(project, vec![(folder, fingerprint(dir.path()))], &progress, &mut |r| {
            if let Reply::Listed(b) = &r {
                assert!(replies.is_empty(), "the listing comes first");
                assert!(b.entries.iter().all(|e| e.content_hash.is_empty() && e.capture.scan_pending), "tiles first: nothing hashed yet");
                progress.prioritize(&[b.entries[4].id]);
            }
            replies.push(r);
            true
        });
        let Some(Reply::Listed(listed)) = replies.first() else { panic!("the listing is sent first") };
        assert_eq!(listed.entries.len(), 5);
        let first_hashed = replies.iter().find_map(|r| if let Reply::Hashed(b) = r { Some(b) } else { None }).expect("hash batch");
        assert_eq!(first_hashed.entries[0].id, listed.entries[4].id, "the wanted image is hashed first");
        let hashed: usize = replies.iter().map(|r| if let Reply::Hashed(b) = r { b.entries.len() } else { 0 }).sum();
        assert_eq!(hashed, 5);
        // #145: the capture data comes before the hashes (these fake files have no header and fail the
        // full read too: settled as "read, nothing found"), and nothing is read twice.
        let first_metadata = replies.iter().position(|r| matches!(r, Reply::Metadata(_))).expect("metadata batch");
        let first_hashed = replies.iter().position(|r| matches!(r, Reply::Hashed(_))).expect("hash batch");
        assert!(first_metadata < first_hashed, "capture data before the hashes");
        let captured: usize = replies.iter().map(|r| if let Reply::Metadata(b) = r { b.entries.iter().filter(|e| !e.capture.scan_pending).count() } else { 0 }).sum();
        assert_eq!(captured, 5);
        assert_eq!(finished.added, 5);
        assert_eq!(finished.confirmed.len(), 1);
    }

    #[test]
    fn a_closed_channel_after_the_listing_stops_the_scan_but_keeps_the_listing() {
        let dir = fake_folder(3);
        let folder: Folder = (dir.path().to_owned(), false);
        let progress = Progress::default();
        progress.begin();
        let mut replies: Vec<Reply> = Vec::new();
        scan(Project::default(), vec![(folder, fingerprint(dir.path()))], &progress, &mut |r| {
            replies.push(r);
            false
        });
        assert!(matches!(replies.as_slice(), [Reply::Listed(b)] if b.entries.len() == 3), "nothing after the listing");
        assert!(progress.cancelling());
    }

    /// A project with `n` pending entries named `p-<i>.cr3` (the test readers never open them).
    fn pending_project(n: u64) -> (Project, Vec<(ImageId, PathBuf)>) {
        let mut project = Project::default();
        let dir = tempfile::tempdir().expect("temp dir");
        let files: Vec<PathBuf> = (0..n).map(|i| dir.path().join(format!("p-{i}.cr3"))).collect();
        for f in &files {
            std::fs::write(f, b"x").expect("scratch file");
        }
        let added = project.add_files_pending(&files);
        (project, added.into_iter().map(|(p, id)| (id, p)).collect())
    }

    fn header_reader(path: &Path) -> Option<CaptureInfo> {
        let n: i64 = path.file_stem()?.to_str()?.rsplit('-').next()?.parse().ok()?;
        Some(CaptureInfo { captured_unix_ms: Some(n), header_only: true, focal_read: true, angles_read: true, extra_read: true, layout_read: true, ..Default::default() })
    }

    #[test]
    fn capture_reads_fan_out_visible_first_and_stream_every_result_once() {
        let (mut project, jobs) = pending_project(40);
        let progress = Progress::default();
        progress.begin();
        // The UI wants the last two first.
        let wanted = [jobs[39].0, jobs[38].0];
        progress.prioritize(&wanted);
        let mut batches: Vec<Vec<ImageEntry>> = Vec::new();
        let pass = Pass { threads: 1, low_priority: false, read: &header_reader };
        let uuid = project.uuid().to_owned();
        let n = read_captures(&mut project, &jobs, &pass, &progress, &uuid, &mut |r| {
            if let Reply::Metadata(b) = r {
                batches.push(b.entries);
            }
            true
        });
        assert_eq!(n, 40);
        let order: Vec<ImageId> = batches.iter().flatten().map(|e| e.id).collect();
        assert_eq!(order.get(..2), Some(&wanted[..]), "one thread: the wanted images come first, in the UI's order");
        let unique: HashSet<ImageId> = order.iter().copied().collect();
        assert_eq!((order.len(), unique.len()), (40, 40), "every file exactly once");
        assert!(batches.first().is_some_and(|b| b.len() == 1), "the first result is published at once");
        assert_eq!(progress.snapshot(), Some((40, 40)));
        for (id, path) in &jobs {
            let c = &project.image(*id).expect("entry").capture;
            assert_eq!(c.captured_unix_ms, header_reader(path).and_then(|h| h.captured_unix_ms));
            assert!(!c.scan_pending && c.header_only && needs_metadata(c), "the full read is still due");
        }
    }

    #[test]
    fn many_threads_read_everything_and_a_cancel_stops_early() {
        let (mut project, jobs) = pending_project(64);
        let progress = Progress::default();
        progress.begin();
        let uuid = project.uuid().to_owned();
        let pass = Pass { threads: 8, low_priority: false, read: &header_reader };
        let mut seen = 0usize;
        assert_eq!(read_captures(&mut project, &jobs, &pass, &progress, &uuid, &mut |r| {
            if let Reply::Metadata(b) = r {
                seen += b.entries.len();
            }
            true
        }), 64);
        assert_eq!(seen, 64);
        // A closed channel cancels: the threads stop after the files in progress.
        let (mut project, jobs) = pending_project(64);
        let slow = |p: &Path| {
            std::thread::sleep(Duration::from_millis(5));
            header_reader(p)
        };
        let pass = Pass { threads: 2, low_priority: false, read: &slow };
        let n = read_captures(&mut project, &jobs, &pass, &progress, &uuid, &mut |_| false);
        assert!(progress.is_cancelled());
        assert!(n < 64, "stopped early ({n})");
    }

    #[test]
    fn header_pass_reads_only_never_read_files_and_the_full_pass_only_what_needs_it() {
        let (mut project, jobs) = pending_project(3);
        let (a, b, c) = (jobs[0].0, jobs[1].0, jobs[2].0);
        let done = CaptureInfo { focal_read: true, angles_read: true, extra_read: true, layout_read: true, ..Default::default() };
        project.image_mut(b).expect("b").capture = done.clone();
        project.image_mut(c).expect("c").capture = CaptureInfo { header_only: true, ..done };
        let ids = [a, b, c, a];
        let header: Vec<ImageId> = metadata_jobs(&project, ids, |cap| cap.scan_pending).into_iter().map(|j| j.0).collect();
        assert_eq!(header, [a], "only the never-read file, once");
        let full: Vec<ImageId> = metadata_jobs(&project, ids, needs_metadata).into_iter().map(|j| j.0).collect();
        assert_eq!(full, [a, c], "pending and header-only files get the full read, finished ones not");
    }

    #[test]
    fn stages_name_the_status_bar_text() {
        let p = Progress::default();
        p.begin();
        assert_eq!(p.stage(), Stage::Indexing);
        p.set_stage(Stage::Capture);
        assert_eq!(p.stage().verb(), "Reading capture data");
        p.set_stage(Stage::Details);
        assert_eq!(p.stage(), Stage::Details);
        p.begin();
        assert_eq!(p.stage(), Stage::Indexing, "a new scan starts over");
    }

    #[test]
    fn hash_only_changes_mark_the_project_dirty_rarely_and_visible_ones_at_once() {
        let mut w = Worker::new();
        assert!(!w.dirty_due(false, false), "nothing changed");
        assert!(w.dirty_due(true, false), "the first one is not throttled");
        assert!(!w.dirty_due(true, false), "then at most every few seconds");
        assert!(w.dirty_due(false, true), "a visible change flushes the pending one at once");
        assert!(!w.dirty_due(false, true), "and is not repeated");
    }

    #[test]
    fn summary_names_what_changed_and_is_empty_otherwise() {
        let p = Project::default();
        assert_eq!(summary(&result(&p, 0, 0, 0, 0)), "");
        assert_eq!(summary(&result(&p, 3, 1, 0, 0)), "Source folders updated: 3 new, 1 renamed or moved");
        assert_eq!(summary(&result(&p, 0, 0, 2, 1)), "Source folders updated: 2 changed, 1 unreadable");
    }

    #[test]
    fn discarded_scan_result_does_not_mark_the_folder_known() {
        let worker = Worker::new();
        let folder: Folder = (std::env::temp_dir().join("f"), false);
        let fp = FolderFingerprint::from_entries(vec![(PathBuf::from("x.jpg"), 1, None)]);
        let project = Project::default();
        let uuid = project.uuid().to_owned();
        let result = ScanResult { confirmed: vec![(folder.clone(), fp.clone())], ..result(&project, 1, 0, 0, 0) };
        let measured = || vec![(folder.clone(), fp.clone())];
        assert!(!worker.accept(Some("another project"), &result), "result for a project that is not open is dropped");
        assert!(!worker.accept(None, &result));
        assert_eq!(changed_folders(&lock(&worker.known), &uuid, measured()).len(), 1, "still unknown, next check rescans");
        assert!(worker.accept(Some(&uuid), &result));
        assert!(changed_folders(&lock(&worker.known), &uuid, measured()).is_empty(), "applied result marks it known");
    }
}
