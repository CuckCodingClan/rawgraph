//! Background source-folder sync, staged (`rawgraph_project::staged`): the
//! user sees the files first, the slow work follows in the background.
//! 1. `check`: folders never scanned are reported at once (their listing is the only walk they get);
//!    once every folder is known, the worker fingerprints them (names, sizes, mtimes; no file is
//!    opened) and reports which ones changed since they were last scanned. The UI sends only folder
//!    paths, in priority order (the viewed Source's folder, the other Sources, the project folders).
//! 2. `scan`, only for changed folders (the UI sends a snapshot of the project):
//!    a. listing of EVERY folder first, in that order: the directories are read, no file is opened.
//!    The entries (hash and metadata still pending) are streamed while a folder is read, in small
//!    batches (`Reply::Listed`, 200 files or 100 ms) and merged into the live project, so the count,
//!    tiles and the viewer work within a fraction of a second, even for a folder on a network drive;
//!    b. the capture data of every listed file never read, from the file header only (#145,
//!    `rawgraph_io::read_header_capture`, many reads in flight, visible-first, streamed as
//!    `Reply::Metadata`), for all listed folders before any of them is hashed, because the timeline
//!    and sorting wait for it;
//!    c. then, folder by folder, hashing in visible-first order (`Progress::prioritize`), results
//!    streamed in small batches (`Reply::Hashed`; renamed files are relinked there). The hash threads
//!    run at low priority, and only two of them while gallery thumbnails are waiting;
//!    d. once every folder is hashed, the header read of files the hashing found still unread (relinked
//!    or added meanwhile). A folder added meanwhile (a new Source) interrupts b to d: it is listed and
//!    its capture data read before the work goes on;
//!    e. `Reply::Finished` with the folders that may be remembered as scanned.
//!
//! The scan never runs the full metadata read (white balance, baseline exposure, camera angles, developed
//! size; `rawgraph_project::staged::needs_full_read`): the content analysis (`content_pass`) does it from the
//! same file open as its small decode, so every file is opened once in the background (#148).
//!
//! The UI merges every batch with `Project::merge_scanned` / `merge_capture` (edits made
//! meanwhile are kept).
//!
//! Changes after the first scan (#149) come from `folder_watch` (OS notifications, per-folder polling): the
//! changed folders get a delta listing (`Project::list_catalog_delta`: only new, changed and re-found files are
//! sent and queued, removed ones are flagged missing), also while a scan runs: it is taken in like a folder
//! added meanwhile. Files still being written (`settle`) are listed at once but get no header read or hash
//! until their size and time stayed the same for 1.5 s; the UI lists their folder again meanwhile
//! (`Reply::Held`). A header read or hash that fails on such a file is retried the same way.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rawgraph_core::{CaptureInfo, ImageId};
use rawgraph_project::staged::{needs_header_read, BatchRule, CatalogScan, FileStamp, HashQueue, Listing};
use rawgraph_project::{fingerprint_folder, FolderFingerprint, ImageEntry, Project};

use crate::settle::{self, Settle};

pub type Folder = (PathBuf, bool);
type Known = HashMap<(String, Folder), FolderFingerprint>;
/// A folder to scan with its fingerprint; `None` for a folder never scanned (not walked by the check).
pub type ToScan = (Folder, Option<FolderFingerprint>);

/// Results of a running scan are published at most this often (the first one at once).
const BATCH: Duration = Duration::from_millis(150);
/// Metadata and hash-only changes mark the project dirty (and refresh the filters) at most this often.
const DIRTY_EVERY: Duration = Duration::from_secs(2);
/// Header reads in flight (#145). Each read is a few hundred kilobytes and mostly waits for the network,
/// so a network drive gets more of them than a local disk.
const HEADER_THREADS_NETWORK: usize = 8;
const HEADER_THREADS_LOCAL: usize = 4;

/// What the running scan is doing (status bar).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Hashing (and listing, see `Progress::listing`).
    Indexing,
    /// Capture data from the file headers.
    Capture,
}

impl Stage {
    /// Status bar text in front of the counts.
    pub fn verb(self) -> &'static str {
        match self {
            Stage::Indexing => "Indexing",
            Stage::Capture => "Reading capture data",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Stage::Capture,
            _ => Stage::Indexing,
        }
    }
}
/// Hash threads allowed while gallery thumbnails wait for a decode (both read the same disk).
const HASH_THREADS_BESIDE_THUMBS: usize = 2;
/// A folder with files still being written is listed again this often until they settled.
const HELD_RETRY: Duration = Duration::from_millis(500);

enum Request {
    Check { project: String, folders: Vec<Folder> },
    /// `folders` are listed completely, `delta` folders only for what is new to the snapshot.
    Scan { project: Box<Project>, folders: Vec<ToScan>, delta: Vec<Folder> },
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
    Changed { project: String, folders: Vec<ToScan> },
    /// Files found while a folder is read (a small batch): hash and metadata still pending.
    Listed(Batch),
    /// Files whose content hash is known now (relinked files included).
    Hashed(Batch),
    /// Files whose capture metadata is known now.
    Metadata(Batch),
    /// These files are still being written: listed, but not read yet. Their folder is listed again shortly.
    Held { project: String, files: Vec<PathBuf> },
    /// Catalog files a delta listing no longer found: flagged missing (relinking works as before).
    Gone(Batch),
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
#[cfg(test)]
pub fn changed_folders(known: &Known, project: &str, measured: Vec<(Folder, FolderFingerprint)>) -> Vec<(Folder, FolderFingerprint)> {
    measured.into_iter().filter(|(f, fp)| known.get(&(project.to_owned(), f.clone())) != Some(fp)).collect()
}

/// What a check reports, in the order of `folders`: the folders never scanned (that exist), at once and
/// without a walk (their listing is the walk). Known folders are not walked here: their changes come from
/// `folder_watch` (notifications and per-folder polling), so one slow folder never delays the others.
fn check_folders(known: &Mutex<Known>, project: &str, folders: Vec<Folder>) -> Vec<ToScan> {
    let known = lock(known);
    folders.into_iter().filter(|f| !known.contains_key(&(project.to_owned(), f.clone())) && f.0.is_dir()).map(|f| (f, None)).collect()
}

/// The folders to keep in sync, most urgent first: the folder of the viewed Source, then the folders of
/// the other Sources in the graph, then the project's other folders. Duplicates are dropped.
pub fn prioritized_folders(viewed: Option<Folder>, sources: Vec<Folder>, project: Vec<Folder>) -> Vec<Folder> {
    let mut out: Vec<Folder> = Vec::new();
    for f in viewed.into_iter().chain(sources).chain(project) {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// The same folders, whatever their order (a new priority alone is no reason for an early check).
pub fn same_folders(a: &[Folder], b: &[Folder]) -> bool {
    a.len() == b.len() && a.iter().all(|f| b.contains(f))
}

/// Hash thread `worker` may take a file now: the first two always, the others only while no gallery
/// thumbnail waits for a decode.
fn may_hash(worker: usize, thumbs_waiting: bool) -> bool {
    worker < HASH_THREADS_BESIDE_THUMBS || !thumbs_waiting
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
    /// Gallery thumbnails wait for a decode: hashing keeps to two threads (UI thread, every tick).
    thumbs_waiting: AtomicBool,
    /// Folders the user added while the scan runs (a new Source): listed before the hashing goes on.
    /// Second list: known folders that changed (`folder_watch`), listed for what is new (delta).
    extra: Mutex<(Vec<Folder>, Vec<Folder>)>,
    has_extra: AtomicBool,
    /// `Progress::quiet` in milliseconds.
    quiet_ms: std::sync::atomic::AtomicU64,
    /// Files whose read was put off because they are still being written (sent as `Reply::Held`).
    held: Mutex<Vec<PathBuf>>,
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
        *lock(&self.extra) = (Vec::new(), Vec::new());
        self.has_extra.store(false, Ordering::Relaxed);
        self.active.store(true, Ordering::Relaxed);
    }

    /// The counts are about `stage` now (the listing is over: the status bar shows the counts).
    fn set_stage(&self, stage: Stage) {
        self.listing.store(false, Ordering::Relaxed);
        self.stage.store(stage as u8, Ordering::Relaxed);
    }

    /// What the counts of [`Progress::snapshot`] are about.
    pub fn stage(&self) -> Stage {
        Stage::from_u8(self.stage.load(Ordering::Relaxed))
    }

    /// Whether gallery thumbnails are waiting for a decode (UI thread, every tick).
    pub fn set_thumbs_waiting(&self, waiting: bool) {
        self.thumbs_waiting.store(waiting, Ordering::Relaxed);
    }

    fn thumbs_waiting(&self) -> bool {
        self.thumbs_waiting.load(Ordering::Relaxed)
    }

    /// Asks the running scan to list `folders` as soon as possible (before hashing on).
    fn push_extra(&self, folders: Vec<Folder>) {
        let mut extra = lock(&self.extra);
        for f in folders {
            if !extra.0.contains(&f) {
                extra.0.push(f);
            }
        }
        self.has_extra.store(!extra.0.is_empty() || !extra.1.is_empty(), Ordering::Relaxed);
    }

    /// Asks the running scan to list what is new in the known `folders` as soon as possible.
    fn push_delta(&self, folders: Vec<Folder>) {
        let mut extra = lock(&self.extra);
        for f in folders {
            if !extra.1.contains(&f) {
                extra.1.push(f);
            }
        }
        self.has_extra.store(!extra.0.is_empty() || !extra.1.is_empty(), Ordering::Relaxed);
    }

    /// Folders added (first) and folders changed (second) while the scan runs; empties both lists.
    fn take_extra(&self) -> (Vec<Folder>, Vec<Folder>) {
        let mut extra = lock(&self.extra);
        self.has_extra.store(false, Ordering::Relaxed);
        std::mem::take(&mut *extra)
    }

    /// Folders are waiting to be listed: the hashing stops after the files in progress.
    fn extra_waiting(&self) -> bool {
        self.has_extra.load(Ordering::Relaxed)
    }

    /// How long a file must stay unchanged (`settle`); a read that failed on a file changed since its listing
    /// or younger than this is retried later instead of failing.
    fn set_quiet(&self, quiet: Duration) {
        self.quiet_ms.store(u64::try_from(quiet.as_millis()).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    fn quiet(&self) -> Duration {
        Duration::from_millis(self.quiet_ms.load(Ordering::Relaxed))
    }

    /// A read of `path` failed while the file was still being written, or its read is put off: retried later.
    fn hold(&self, path: &Path) {
        lock(&self.held).push(path.to_path_buf());
    }

    /// Whether a read of `path` (listed with `listed`) that failed is to be retried later: the file is
    /// still being written. Otherwise the failure stands.
    fn retry_later(&self, path: &Path, listed: FileStamp) -> bool {
        let quiet = self.quiet();
        if quiet.is_zero() || !settle::still_written(path, listed, quiet) {
            return false;
        }
        self.hold(path);
        true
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
        self.set_stage(Stage::Indexing);
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// The running stage should stop after the files in progress: a cancel, or folders added
    /// meanwhile wait to be listed (their unfinished jobs are kept and go on afterwards).
    fn should_stop(&self) -> bool {
        self.is_cancelled() || self.extra_waiting()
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

/// Sends the files put off so far (`Progress::hold`) as `Reply::Held`.
fn send_held(progress: &Progress, uuid: &str, send: &mut dyn FnMut(Reply) -> bool) {
    let files = std::mem::take(&mut *lock(&progress.held));
    if !files.is_empty() && !send(Reply::Held { project: uuid.to_owned(), files }) {
        progress.cancel();
    }
}

/// Takes the work of the files of `scan` that are still being written out of it (`CatalogScan::hold_back`):
/// they stay listed, pending, and their folder is listed again once they may have settled.
fn hold_unsettled(project: &Project, scan: &mut CatalogScan, settle: &mut Settle, progress: &Progress) {
    let (now, now_ms) = (Instant::now(), settle::now_ms());
    scan.hold_back(project, &mut |path, stamp| {
        let ready = settle.ready(path, stamp, now, now_ms);
        if !ready {
            progress.hold(path);
        }
        ready
    });
}

/// Capture data from the file header, the full read where the header reader has nothing (other
/// containers, damaged headers); `None` when neither can read the file. (The full read here is the
/// only read such a file gets from the scan; it is not `header_only`, so the content analysis does not
/// read its metadata again.)
fn header_or_full(path: &Path) -> Option<CaptureInfo> {
    rawgraph_io::read_header_capture(path).or_else(|_| rawgraph_io::read_capture_info(path)).ok()
}

/// How one metadata pass runs: threads and the reader.
struct Pass<'a> {
    threads: usize,
    read: &'a (dyn Fn(&Path) -> Option<CaptureInfo> + Sync),
}

/// Reads the capture data of `jobs` on `pass.threads` threads in visible-first order (the UI's wanted
/// list, re-read before every file), merges each result with `Project::finish_capture` (content
/// values and library state are kept) and streams the entries in batches (`BATCH`).
/// Stops after the files in progress on a cancel or when folders added meanwhile wait to be listed (the
/// files not reached keep their pending state). Returns how many results arrived.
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
    let read = pass.read;
    std::thread::scope(|s| {
        for _ in 0..threads {
            let tx = tx.clone();
            let shared = &shared;
            s.spawn(move || {
                loop {
                    if progress.should_stop() {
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
            let Some((id, path)) = jobs.get(i) else { continue };
            // A file still being written (a copy that went on after the listing): left pending, read again
            // once it settled, instead of being settled as "nothing found".
            let unsettled = result.is_none()
                && project.image(*id).is_some_and(|e| progress.retry_later(path, FileStamp { size: e.file_size, mtime_ms: e.modified_unix_ms }));
            if !unsettled {
                if let Some(entry) = project.finish_capture(*id, result) {
                    batch.push(entry);
                }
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
/// documentation (stage b). Files already read are skipped, so running it again after an interruption
/// only reads what is left.
fn header_pass(project: &mut Project, ids: impl IntoIterator<Item = ImageId>, progress: &Progress, uuid: &str, send: &mut dyn FnMut(Reply) -> bool) {
    let jobs = metadata_jobs(project, ids, needs_header_read);
    if jobs.is_empty() {
        return;
    }
    progress.set_stage(Stage::Capture);
    let pass = Pass { threads: header_threads(&jobs), read: &header_or_full };
    read_captures(project, &jobs, &pass, progress, uuid, send);
}

/// The images of `scan` known so far (hash jobs of known files, files waiting for their header read).
fn known_ids(scan: &CatalogScan) -> impl Iterator<Item = ImageId> + '_ {
    scan.hashes.iter().filter_map(|j| j.id).chain(scan.metadata.iter().copied())
}

/// The hashing of one listed folder (stage c): visible-first, several low-priority threads, two while
/// gallery thumbnails wait. Files the hashing finds still unread (relinked or added meanwhile) collect in
/// `scan.metadata` (their header read runs once for all folders, stage d). Returns `(done, total)` of the
/// hashes of this folder. Stops early (unfinished
/// jobs stay in `queue`) when the scan is cancelled or folders added meanwhile are waiting to be listed;
/// `finished` tells.
fn index(project: &mut Project, scan: &mut CatalogScan, queue: &mut HashQueue, uuid: &str, progress: &Progress, send: &mut dyn FnMut(Reply) -> bool, base: (usize, usize)) -> Indexed {
    progress.set_stage(Stage::Indexing);
    let jobs = queue.remaining();
    let total = jobs;
    let mut done = 0usize;
    progress.set(base.0, base.1 + total);
    let mut batch: Vec<ImageEntry> = Vec::new();
    let mut last: Option<Instant> = None;
    let stop = || progress.should_stop();
    if jobs > 0 {
        let paths: Vec<PathBuf> = scan.hashes.iter().map(|j| j.path.clone()).collect();
        let shared = Mutex::new((queue, 0u64));
        let threads = project.scan_threads().clamp(1, 8).min(jobs);
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|s| {
            for worker in 0..threads {
                let tx = tx.clone();
                let (shared, paths, stop) = (&shared, &paths, &stop);
                s.spawn(move || {
                    // Thumbnails, the viewer and the UI always win.
                    crate::idle_preview::lower_priority();
                    loop {
                        if stop() {
                            break;
                        }
                        let throttled = !may_hash(worker, progress.thumbs_waiting());
                        let next = {
                            let mut guard = lock(shared);
                            if guard.0.remaining() == 0 {
                                break;
                            }
                            if throttled {
                                None
                            } else {
                                if let Some((version, wanted)) = progress.wanted_since(guard.1) {
                                    guard.1 = version;
                                    guard.0.prioritize(&wanted);
                                }
                                guard.0.take()
                            }
                        };
                        let Some(i) = next else {
                            std::thread::sleep(Duration::from_millis(50));
                            continue;
                        };
                        if tx.send((i, rawgraph_project::content_hash(&paths[i]))).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(tx);
            for (i, result) in rx {
                done += 1;
                // A hash of another size than listed, or a read error, on a file still being written: retried
                // once it settled (its entry stays pending), not reported as unreadable.
                let job = &scan.hashes[i];
                let bad = !matches!(&result, Ok((_, size)) if *size == job.stamp().size);
                if bad && progress.retry_later(&job.path, job.stamp()) {
                    progress.set(base.0 + done, base.1 + total);
                    continue;
                }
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
        if lock(&shared).0.remaining() > 0 {
            return Indexed { done, total, finished: false };
        }
    }
    // Every hash of the folder ran; its files still unread wait in `scan.metadata` (stage d).
    Indexed { done, total, finished: true }
}

/// What `index` got through.
struct Indexed {
    done: usize,
    total: usize,
    /// Every hash job ran (false: cancelled, or stopped for folders to list).
    finished: bool,
}

/// Hash and capture data of single files added by hand (their entries are in the project already,
/// pending). Same stages, batches and merging as a folder scan, without listing a folder.
fn index_files(mut project: Project, ids: &[ImageId], progress: &Progress, send: &mut dyn FnMut(Reply) -> bool) -> ScanResult {
    let uuid = project.uuid().to_owned();
    progress.start_indexing();
    let mut scan = project.index_pending(ids);
    let mut failed = 0;
    let mut report = LastScan::default();
    if !scan.hashes.is_empty() || !scan.metadata.is_empty() {
        // The same stages as a folder scan: capture data from the headers, hashes, the header read of
        // files the hashing found unread. The full read is the content analysis' (#148).
        let early: Vec<ImageId> = known_ids(&scan).collect();
        header_pass(&mut project, early, progress, &uuid, send);
        if !progress.is_cancelled() {
            let mut queue = HashQueue::new(&scan.hashes);
            index(&mut project, &mut scan, &mut queue, &uuid, progress, send, (0, 0));
        }
        if !progress.is_cancelled() {
            let ids = std::mem::take(&mut scan.metadata);
            header_pass(&mut project, ids, progress, &uuid, send);
        }
        failed = scan.report.failed.len();
        report.failed = scan.report.failed.clone();
    }
    send_held(progress, &uuid, send);
    report.cancelled = progress.is_cancelled();
    ScanResult { project: uuid, added: 0, relinked: 0, updated: 0, failed, confirmed: Vec::new(), missing: Vec::new(), report }
}

/// One folder of a running scan.
struct FolderScan {
    folder: Folder,
    /// What the check measured, or what the listing saw (a folder never scanned).
    fingerprint: Option<FolderFingerprint>,
    scan: CatalogScan,
    queue: HashQueue,
    /// The capture data of the folder's known files was read from the headers (stage b).
    headers_read: bool,
    /// Every hash job of the folder ran.
    indexed: bool,
    /// Listed for what is new only (a known folder that changed, `Project::list_catalog_delta`).
    delta: bool,
}

/// Phase 1 for one folder: reads the directory and streams what it finds (`Reply::Listed`, small
/// batches). No file is opened. `delta`: only what is new to the project is sent (a known folder).
fn list(project: &mut Project, folder: &Folder, delta: bool, uuid: &str, progress: &Progress, send: &mut dyn FnMut(Reply) -> bool) -> CatalogScan {
    progress.start_listing(&folder.0);
    let mut notify = |event: Listing| {
        let (Listing::Counting(n) | Listing::Count(n)) = event;
        progress.listed.store(n, Ordering::Relaxed);
        !progress.is_cancelled()
    };
    let mut emit = |entries: Vec<ImageEntry>| {
        // A closed channel (the UI is gone) ends the scan like a cancel.
        if !send(Reply::Listed(Batch { project: uuid.to_owned(), entries })) {
            progress.cancel();
        }
        !progress.is_cancelled()
    };
    if delta {
        project.list_catalog_delta(&folder.0, folder.1, &rawgraph_io::is_supported, BatchRule::default(), &mut notify, &mut emit)
    } else {
        project.list_catalog_streaming(&folder.0, folder.1, &rawgraph_io::is_supported, BatchRule::default(), &mut notify, &mut emit)
    }
}

/// Lists one folder of a running scan (full or delta), takes the work of files still being written out of
/// it, drops hash jobs another folder scan of the same files still has queued, and reports what is gone.
#[allow(clippy::too_many_arguments)]
fn list_folder(project: &mut Project, scans: &[FolderScan], folder: Folder, fp: Option<FolderFingerprint>, delta: bool, settle: &mut Settle, progress: &Progress, send: &mut dyn FnMut(Reply) -> bool) -> FolderScan {
    let uuid = project.uuid().to_owned();
    let mut scan = list(project, &folder, delta, &uuid, progress, &mut *send);
    hold_unsettled(project, &mut scan, settle, progress);
    // A file listed again before its first job ran keeps that job (no double hash).
    scan.hashes.retain(|j| j.id.is_none_or(|id| !scans.iter().any(|f| !f.indexed && f.queue.queued(id))));
    if !scan.gone.is_empty() {
        let entries: Vec<ImageEntry> = scan.gone.iter().filter_map(|id| project.image(*id).cloned()).collect();
        if !send(Reply::Gone(Batch { project: uuid.clone(), entries })) {
            progress.cancel();
        }
    }
    send_held(progress, &uuid, send);
    let fingerprint = if delta { scan.listed.clone() } else { fp.or_else(|| scan.listed.clone()) };
    let queue = HashQueue::new(&scan.hashes);
    let cancelled = scan.report.cancelled;
    FolderScan { folder, fingerprint, headers_read: cancelled, indexed: cancelled, scan, queue, delta }
}

/// Hash jobs left in the folders other than `except` (for one progress bar over all).
fn pending_elsewhere(folders: &[FolderScan], except: usize) -> usize {
    folders.iter().enumerate().filter(|(i, f)| *i != except && !f.indexed).map(|(_, f)| f.queue.remaining()).sum()
}

/// Phase 1 for every folder of the request (and those added meanwhile), then the capture data from the
/// file headers of every listed folder, then the hashing folder by folder, then the header read of files
/// the hashing found unread. A folder added meanwhile (a new Source) is listed as soon as the running stage
/// stopped; its capture data is read before the work goes on. No full metadata read (#148). `delta` folders
/// (known folders that changed, and those reported while the scan runs) are listed for what is new only;
/// files still being written (`settle`) are listed but not read yet (#149).
fn scan(mut project: Project, folders: Vec<ToScan>, delta: Vec<Folder>, settle: &mut Settle, progress: &Progress, send: &mut dyn FnMut(Reply) -> bool) -> ScanResult {
    let uuid = project.uuid().to_owned();
    // (folder, fingerprint from the check, delta listing)
    let mut todo: std::collections::VecDeque<(Folder, Option<FolderFingerprint>, bool)> = folders.into_iter().map(|(f, fp)| (f, fp, false)).collect();
    todo.extend(delta.into_iter().map(|f| (f, None, true)));
    let mut scans: Vec<FolderScan> = Vec::new();
    // Folders not listed because of a cancel: they count as seen, or the next check would start them again.
    let mut skipped: Vec<(Folder, FolderFingerprint)> = Vec::new();
    // Files of the folders hashed so far, so one bar covers all folders of the request.
    let (mut done_before, mut total_before) = (0usize, 0usize);
    // Files the hashing found unread (relinked or added meanwhile): their header read (stage d).
    let mut details: Vec<ImageId> = Vec::new();
    loop {
        let (added, changed) = progress.take_extra();
        for extra in added {
            if !scans.iter().any(|f| f.folder == extra) && !todo.iter().any(|t| t.0 == extra) {
                todo.push_back((extra, None, false));
            }
        }
        // A changed folder is listed again even when this scan listed it already (that is the point); first
        // in line, since the user is waiting for those files.
        for f in changed.into_iter().rev() {
            if !todo.iter().any(|t| t.0 == f) {
                todo.push_front((f, None, true));
            }
        }
        while let Some((folder, fp, is_delta)) = todo.pop_front() {
            if progress.is_cancelled() {
                if !is_delta {
                    if let Some(fp) = fp.or_else(|| fingerprint_folder(&folder.0, folder.1, &rawgraph_io::is_supported).ok()) {
                        skipped.push((folder, fp));
                    }
                }
                continue;
            }
            let listed = list_folder(&mut project, &scans, folder, fp, is_delta, settle, progress, &mut *send);
            scans.push(listed);
        }
        if progress.is_cancelled() {
            break;
        }
        progress.start_indexing();
        // Capture times first (#145), for every listed folder before any is hashed: the timeline, sorting
        // and grouping wait for them, the hashes only feed the thumbnail cache and relinking. One bar over
        // all folders; files read before an interruption are not read again.
        let unread: Vec<ImageId> = scans.iter().filter(|f| !f.headers_read).flat_map(|f| known_ids(&f.scan)).collect();
        header_pass(&mut project, unread, progress, &uuid, &mut *send);
        if progress.should_stop() {
            continue;
        }
        for f in &mut scans {
            f.headers_read = true;
        }
        // Folders listed for a change first: the user is waiting for exactly those files.
        if let Some(i) = scans.iter().position(|f| !f.indexed && f.delta).or_else(|| scans.iter().position(|f| !f.indexed)) {
            let others = pending_elsewhere(&scans, i);
            let f = &mut scans[i];
            let r = index(&mut project, &mut f.scan, &mut f.queue, &uuid, progress, &mut *send, (done_before, total_before + others));
            done_before += r.done;
            // An interrupted folder counts again with what is left when it goes on.
            total_before += if r.finished { r.total } else { r.done };
            f.indexed = r.finished;
            continue;
        }
        // Every folder is hashed: the header read of what the hashing found unread (files not reached
        // before an interruption are still unread and are read when the scan goes on).
        for f in &mut scans {
            details.append(&mut f.scan.metadata);
        }
        header_pass(&mut project, details.iter().copied(), progress, &uuid, &mut *send);
        if progress.extra_waiting() {
            continue;
        }
        break;
    }
    let (mut added, mut relinked, mut updated, mut failed) = (0, 0, 0, 0);
    let mut confirmed = skipped;
    let mut last = LastScan::default();
    for f in &scans {
        let report = &f.scan.report;
        added += report.added.len();
        relinked += report.relinked.len();
        updated += report.updated.len();
        failed += report.failed.len();
        last.unchanged += report.unchanged;
        last.cancelled |= report.cancelled;
        last.failed.extend(report.failed.iter().cloned());
        // Only a clean (or user-cancelled) scan of a folder that did not change meanwhile is
        // remembered; otherwise the next check scans it again.
        // (They are marked known only when the UI applies the result: `Worker::accept`.)
        if f.delta {
            // A delta listing's own fingerprint (complete listings without read errors only) is the new
            // baseline of the folder's polling; no second walk.
            if let Some(fp) = f.fingerprint.clone().filter(|_| report.failed.is_empty() && !report.cancelled) {
                confirmed.push((f.folder.clone(), fp));
            }
            continue;
        }
        let (folder, recursive) = &f.folder;
        let still = fingerprint_folder(folder, *recursive, &rawgraph_io::is_supported).ok();
        let stopped = report.cancelled || progress.is_cancelled();
        // A folder never scanned whose listing was cancelled: remembered as it is now.
        let Some(fp) = f.fingerprint.clone().or_else(|| still.clone().filter(|_| stopped)) else { continue };
        if (report.failed.is_empty() || stopped) && still.as_ref() == Some(&fp) {
            confirmed.push((f.folder.clone(), fp));
        }
    }
    send_held(progress, &uuid, send);
    // Checking every catalog file is for full scans; a delta listing flagged its folder's missing files itself
    // (`Reply::Gone`), and must not stat thousands of files on a network drive for one new file.
    let missing = if scans.iter().any(|f| !f.delta) {
        let was: Vec<bool> = project.images().iter().map(|e| e.missing).collect();
        project.refresh_missing();
        project.images().iter().zip(was).filter(|(e, was)| e.missing != *was).map(|(e, _)| e.clone()).collect()
    } else {
        Vec::new()
    };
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
    /// The request out is a folder scan (folders added meanwhile can join it: `add_while_scanning`).
    scanning: bool,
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
    /// Known folders that changed (`folder_watch`) waiting for a delta listing: started as soon as the worker is
    /// free (`start_changed`); while a scan runs they join it at once instead.
    changed: Vec<Folder>,
    /// Folders with files still being written, and when to list them again.
    held: HashMap<Folder, Instant>,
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
                // Owned by this thread: which listed files are still being written.
                let mut settle = Settle::default();
                thread_progress.set_quiet(settle.quiet());
                while let Ok(request) = requests.recv() {
                    let sent = match request {
                        Request::Check { project, folders } => {
                            let folders = check_folders(&shared, &project, folders);
                            replies.send(Reply::Changed { folders, project }).is_ok()
                        }
                        Request::Scan { project, folders, delta } => {
                            let result = scan(*project, folders, delta, &mut settle, &thread_progress, &mut |r| replies.send(r).is_ok());
                            replies.send(Reply::Finished(Box::new(result))).is_ok()
                        }
                        Request::Index { project, ids } => {
                            let result = index_files(*project, &ids, &thread_progress, &mut |r| replies.send(r).is_ok());
                            replies.send(Reply::Finished(Box::new(result))).is_ok()
                        }
                    };
                    settle.prune(Instant::now());
                    if !sent {
                        break;
                    }
                }
            })
            .expect("spawn folder sync thread");
        Self {
            tx,
            rx,
            queued: Vec::new(),
            busy: false,
            scanning: false,
            last: Vec::new(),
            known,
            progress,
            listed: HashMap::new(),
            unsaved: false,
            last_dirty: None,
            last_report: None,
            changed: Vec::new(),
            held: HashMap::new(),
        }
    }

    /// The fingerprint of `folder` from its last scan in project `project` (the baseline of its polling).
    pub fn known_fingerprint(&self, project: &str, folder: &Folder) -> Option<FolderFingerprint> {
        lock(&self.known).get(&(project.to_owned(), folder.clone())).cloned()
    }

    /// Known folders whose content changed (`folder_watch`): a running scan lists what is new in them as soon
    /// as its current file batch ends; otherwise a delta scan starts as soon as the worker is free.
    pub fn changed(&mut self, folders: Vec<Folder>) {
        let folders: Vec<Folder> = folders.into_iter().filter(|f| self.last.contains(f)).collect();
        if folders.is_empty() {
            return;
        }
        if self.scanning {
            self.progress.push_delta(folders);
            return;
        }
        for f in folders {
            if !self.changed.contains(&f) {
                self.changed.push(f);
            }
        }
    }

    /// Folders with files still being written whose retry is due (UI timer): handled like changed folders.
    pub fn held_due(&mut self, now: Instant) -> Vec<Folder> {
        let due: Vec<Folder> = self.held.iter().filter(|(_, t)| **t <= now).map(|(f, _)| f.clone()).collect();
        for f in &due {
            self.held.remove(f);
        }
        due
    }

    /// Starts the delta listing of the changed folders when the worker is free (UI thread; sends a snapshot).
    pub fn start_changed(&mut self, project: &Project) {
        if self.busy || self.changed.is_empty() {
            return;
        }
        let delta = std::mem::take(&mut self.changed);
        self.start_scan(project, Vec::new(), delta);
    }

    /// Files still being written (`Reply::Held`): their folder is listed again shortly.
    fn hold(&mut self, files: &[PathBuf]) {
        let at = Instant::now() + HELD_RETRY;
        for path in files {
            let folder = self.last.iter().filter(|(dir, recursive)| path.parent() == Some(dir.as_path()) || (*recursive && path.starts_with(dir))).max_by_key(|(dir, _)| dir.components().count());
            if let Some(f) = folder {
                self.held.entry(f.clone()).or_insert(at);
            }
        }
    }

    /// Asks which of `folders` changed (cheap for the UI: only paths are sent).
    pub fn check(&mut self, project: &str, folders: Vec<Folder>) {
        if self.busy || folders.is_empty() {
            return;
        }
        self.last.clone_from(&folders);
        self.busy = self.tx.send(Request::Check { project: project.to_owned(), folders }).is_ok();
    }

    /// A folder list that changed while a scan runs (a Source got a folder): the folders the scan does
    /// not know are listed by it as soon as its hash threads stop, not after the whole scan. Folders it
    /// has seen already are ignored (the scan skips them), so this may be called with the full list.
    pub fn add_while_scanning(&mut self, folders: &[Folder]) {
        if !self.scanning {
            return;
        }
        let new: Vec<Folder> = folders.iter().filter(|f| !self.last.contains(f)).cloned().collect();
        if new.is_empty() {
            return;
        }
        self.last.extend(new.iter().cloned());
        self.progress.push_extra(new);
    }

    /// Scans the changed folders of a snapshot, in the given order (and what is waiting for a delta listing).
    pub fn scan(&mut self, project: &Project, folders: Vec<ToScan>) {
        let delta = std::mem::take(&mut self.changed);
        self.start_scan(project, folders, delta);
    }

    fn start_scan(&mut self, project: &Project, folders: Vec<ToScan>, delta: Vec<Folder>) {
        self.progress.begin();
        self.listed.clear();
        self.busy = self.tx.send(Request::Scan { project: Box::new(project.clone()), folders, delta }).is_ok();
        self.scanning = self.busy;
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
                Reply::Held { files, .. } => self.hold(files),
                Reply::Finished(result) => {
                    self.busy = false;
                    self.scanning = false;
                    // Folders handed to the scan after it took its last look: not lost, they run next.
                    let (added, changed) = self.progress.take_extra();
                    self.last.retain(|f| !added.contains(f));
                    for f in changed {
                        if !self.changed.contains(&f) {
                            self.changed.push(f);
                        }
                    }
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

    /// A full scan without the settle wait (the test files were all written a moment ago).
    fn scan(project: Project, folders: Vec<ToScan>, progress: &Progress, send: &mut dyn FnMut(Reply) -> bool) -> ScanResult {
        super::scan(project, folders, Vec::new(), &mut Settle::with_quiet(Duration::ZERO), progress, send)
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
        let r = scan(project.clone(), vec![(folder.clone(), Some(fp.clone()))], &progress, &mut |_| true);
        assert_eq!(r.added, 0);
        assert_eq!(r.confirmed, vec![(folder.clone(), fp.clone())], "remembered once applied, so the next check does not start it again");
        // The same for a folder never scanned (no fingerprint from the check).
        let r = scan(project, vec![(folder.clone(), None)], &progress, &mut |_| true);
        assert_eq!(r.confirmed, vec![(folder, fp)]);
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
        let finished = scan(project, vec![(folder, Some(fingerprint(dir.path())))], &progress, &mut |r| {
            if let Reply::Listed(b) = &r {
                assert!(replies.iter().all(|r| matches!(r, Reply::Listed(_))), "the listing comes first");
                assert!(b.entries.iter().all(|e| e.content_hash.is_empty() && e.capture.scan_pending), "tiles first: nothing hashed yet");
                if let Some(e) = b.entries.get(4) {
                    progress.prioritize(&[e.id]);
                }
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
        scan(Project::default(), vec![(folder, Some(fingerprint(dir.path())))], &progress, &mut |r| {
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
        let pass = Pass { threads: 1, read: &header_reader };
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
            assert!(!c.scan_pending && c.header_only && !needs_header_read(c), "the scan is done with it; the full read is the content analysis'");
        }
    }

    #[test]
    fn many_threads_read_everything_and_a_cancel_stops_early() {
        let (mut project, jobs) = pending_project(64);
        let progress = Progress::default();
        progress.begin();
        let uuid = project.uuid().to_owned();
        let pass = Pass { threads: 8, read: &header_reader };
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
        let pass = Pass { threads: 2, read: &slow };
        let n = read_captures(&mut project, &jobs, &pass, &progress, &uuid, &mut |_| false);
        assert!(progress.is_cancelled());
        assert!(n < 64, "stopped early ({n})");
    }

    #[test]
    fn the_scan_reads_headers_only_and_leaves_the_full_read_to_the_content_analysis() {
        let (mut project, jobs) = pending_project(3);
        let (a, b, c) = (jobs[0].0, jobs[1].0, jobs[2].0);
        let done = CaptureInfo { focal_read: true, angles_read: true, extra_read: true, layout_read: true, ..Default::default() };
        project.image_mut(b).expect("b").capture = done.clone();
        project.image_mut(c).expect("c").capture = CaptureInfo { header_only: true, ..done };
        let ids = [a, b, c, a];
        let header: Vec<ImageId> = metadata_jobs(&project, ids, needs_header_read).into_iter().map(|j| j.0).collect();
        assert_eq!(header, [a], "only the never-read file, once; the header-only file is not read again by the scan");
    }

    #[test]
    fn hashed_header_only_files_get_no_metadata_read_from_the_scan() {
        // #148: files hashed and header-read already, but still `header_only` (and an old record without the
        // #141 flags): before, the scan's stage 4 read all of them again ("Reading metadata"). Now nothing.
        let (mut project, jobs) = pending_project(2);
        let header = CaptureInfo { header_only: true, focal_read: true, angles_read: true, extra_read: true, layout_read: true, ..Default::default() };
        let old = CaptureInfo { focal_read: true, angles_read: true, extra_read: true, ..Default::default() };
        for ((id, _), capture) in jobs.iter().zip([header, old]) {
            let e = project.image_mut(*id).expect("entry");
            e.content_hash = "hash".into();
            e.capture = capture;
        }
        let progress = Progress::default();
        progress.begin();
        let ids: Vec<ImageId> = jobs.iter().map(|j| j.0).collect();
        let mut replies: Vec<Reply> = Vec::new();
        let result = index_files(project, &ids, &progress, &mut |r| {
            replies.push(r);
            true
        });
        assert!(replies.is_empty(), "no read at all");
        assert_eq!(progress.stage(), Stage::Indexing, "no metadata stage");
        assert_eq!(result.failed, 0);
    }

    #[test]
    fn stages_name_the_status_bar_text() {
        let p = Progress::default();
        p.begin();
        assert_eq!(p.stage(), Stage::Indexing);
        p.set_stage(Stage::Capture);
        assert_eq!(p.stage().verb(), "Reading capture data");
        assert_eq!(p.stage(), Stage::Capture);
        p.begin();
        assert_eq!(p.stage(), Stage::Indexing, "a new scan starts over");
        // #148: the scan never says "Reading metadata".
        assert!([Stage::Indexing, Stage::Capture].iter().all(|s| !s.verb().contains("metadata")));
    }

    fn listed_paths(replies: &[Reply]) -> Vec<PathBuf> {
        replies.iter().filter_map(|r| if let Reply::Listed(b) = r { Some(b) } else { None }).flat_map(|b| b.entries.iter().map(|e| e.path.clone())).collect()
    }

    #[test]
    fn every_folder_is_listed_before_any_file_is_hashed_in_request_order() {
        let (a, b) = (fake_folder(3), fake_folder(4));
        let progress = Progress::default();
        progress.begin();
        let mut replies: Vec<Reply> = Vec::new();
        // `b` first (the viewed Source), never scanned; `a` a known project folder that changed.
        let folders = vec![((b.path().to_owned(), false), None), ((a.path().to_owned(), false), Some(fingerprint(a.path())))];
        let finished = scan(Project::default(), folders, &progress, &mut |r| {
            replies.push(r);
            true
        });
        let last_listed = replies.iter().rposition(|r| matches!(r, Reply::Listed(_))).expect("listed");
        let first_hashed = replies.iter().position(|r| matches!(r, Reply::Hashed(_))).expect("hashed");
        assert!(last_listed < first_hashed, "both folders are listed before the first hash");
        // #145: the capture data of both folders is read before any folder is hashed.
        let captured_before: usize = replies[..first_hashed].iter().map(|r| if let Reply::Metadata(b) = r { b.entries.len() } else { 0 }).sum();
        assert_eq!(captured_before, 7, "capture data of every listed folder before the first hash");
        let paths = listed_paths(&replies);
        assert_eq!(paths.len(), 7);
        assert!(paths[..4].iter().all(|p| p.starts_with(b.path())), "the first folder of the request is listed first");
        assert_eq!(finished.added, 7);
        assert_eq!(finished.confirmed.len(), 2, "the folder never scanned is remembered with the listing's fingerprint");
    }

    #[test]
    fn a_folder_added_while_hashing_is_listed_before_the_hashing_goes_on() {
        let (a, b) = (fake_folder(6), fake_folder(2));
        let mut project = Project::default();
        project.set_scan_threads(1);
        let progress = Progress::default();
        progress.begin();
        let mut replies: Vec<Reply> = Vec::new();
        let added = (b.path().to_owned(), false);
        let finished = scan(project, vec![((a.path().to_owned(), false), None)], &progress, &mut |r| {
            // A Source gets a folder while the first hashes arrive.
            if matches!(r, Reply::Hashed(_)) && replies.iter().all(|r| !matches!(r, Reply::Hashed(_))) {
                progress.push_extra(vec![added.clone()]);
            }
            replies.push(r);
            true
        });
        let in_dir = |batch: &Batch, dir: &Path| batch.entries.iter().any(|e| e.path.starts_with(dir));
        let listed_b = replies.iter().position(|r| matches!(r, Reply::Listed(l) if in_dir(l, b.path()))).expect("b listed");
        // #145: b's capture data is read right after its listing, before any of its hashes.
        let captured_b = replies.iter().position(|r| matches!(r, Reply::Metadata(m) if in_dir(m, b.path()))).expect("b read");
        let first_hashed_b = replies.iter().position(|r| matches!(r, Reply::Hashed(h) if in_dir(h, b.path()))).expect("b hashed");
        assert!(listed_b < captured_b && captured_b < first_hashed_b, "b: listed, capture data, then hashes");
        // Hashes already running finish (and are published); whatever is left of a waits for b's listing
        // and capture data (a may be done already when the hash thread was faster than the request).
        let hashed_a = |rs: &[Reply]| -> usize { rs.iter().map(|r| if let Reply::Hashed(h) = r { h.entries.iter().filter(|e| e.path.starts_with(a.path())).count() } else { 0 }).sum() };
        let between = hashed_a(&replies[listed_b..captured_b]);
        assert_eq!(between, 0, "a does not go on between b's listing and b's capture data");
        assert_eq!(hashed_a(&replies), 6, "a is finished after the interruption");
        let hashed: usize = replies.iter().map(|r| if let Reply::Hashed(h) = r { h.entries.len() } else { 0 }).sum();
        assert_eq!(hashed, 8, "a is finished after the interruption, b too");
        assert_eq!(finished.added, 8);
    }

    #[test]
    fn the_viewed_source_comes_first_then_sources_then_project_folders() {
        let f = |name: &str| -> Folder { (PathBuf::from(name), false) };
        let order = prioritized_folders(Some(f("viewed")), vec![f("s1"), f("viewed"), f("s2")], vec![f("p1"), f("s1"), f("p2")]);
        assert_eq!(order, [f("viewed"), f("s1"), f("s2"), f("p1"), f("p2")]);
        assert_eq!(prioritized_folders(None, vec![f("s1")], vec![f("p1")]), [f("s1"), f("p1")]);
        assert!(same_folders(&order, &[f("p2"), f("p1"), f("s2"), f("s1"), f("viewed")]), "a new order alone is not a new list");
        assert!(!same_folders(&order, &[f("viewed")]));
    }

    #[test]
    fn folders_never_scanned_are_reported_at_once_and_known_ones_are_left_to_the_watch() {
        let (a, b) = (fake_folder(1), fake_folder(1));
        let known = Mutex::new(Known::new());
        let fa: Folder = (a.path().to_owned(), false);
        let fb: Folder = (b.path().to_owned(), false);
        let missing: Folder = (a.path().join("gone"), false);
        lock(&known).insert(("p".to_owned(), fa.clone()), fingerprint(a.path()));
        let out = check_folders(&known, "p", vec![fb.clone(), fa.clone(), missing]);
        assert_eq!(out, vec![(fb.clone(), None)], "only the unknown folder that exists");
        // #149: a known folder that changed is not found by walking every folder here any more (one slow
        // share delayed every other folder); `folder_watch` reports it.
        std::fs::write(a.path().join("new.jpg"), "new").expect("new file");
        assert!(check_folders(&known, "p", vec![fb, fa]).iter().all(|(f, _)| f.0 != a.path()), "no walk of known folders");
    }

    #[test]
    fn hashing_keeps_to_two_threads_while_thumbnails_wait() {
        assert!(may_hash(0, true) && may_hash(1, true));
        assert!(!may_hash(2, true) && !may_hash(7, true));
        assert!(may_hash(7, false));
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

    fn sent_paths(replies: &[Reply], kind: fn(&Reply) -> Option<&Batch>) -> Vec<PathBuf> {
        replies.iter().filter_map(kind).flat_map(|b| b.entries.iter().map(|e| e.path.clone())).collect()
    }

    fn listed(r: &Reply) -> Option<&Batch> {
        if let Reply::Listed(b) = r { Some(b) } else { None }
    }

    fn hashed(r: &Reply) -> Option<&Batch> {
        if let Reply::Hashed(b) = r { Some(b) } else { None }
    }

    #[test]
    fn a_changed_known_folder_is_listed_for_its_new_file_while_another_folder_is_hashed() {
        // #149: `big` is being hashed (the busy worker) when a file is copied into the known folder `known`;
        // the new file is listed and read before the hashing of `big` goes on, and nothing else of `known`
        // is sent again.
        let (big, known) = (fake_folder(6), fake_folder(3));
        let mut project = Project::default();
        project.set_scan_threads(1);
        project.scan_folder(known.path(), false, &rawgraph_io::is_supported, &|_: &Path| None);
        let new = known.path().join("new.jpg");
        let progress = Progress::default();
        progress.begin();
        let mut replies: Vec<Reply> = Vec::new();
        let changed: Folder = (known.path().to_owned(), false);
        let finished = scan(project, vec![((big.path().to_owned(), false), None)], &progress, &mut |r| {
            if matches!(r, Reply::Hashed(_)) && replies.iter().all(|r| !matches!(r, Reply::Hashed(_))) {
                std::fs::write(&new, "a new picture").expect("copy");
                progress.push_delta(vec![changed.clone()]);
            }
            replies.push(r);
            true
        });
        let from = |dir: &Path| move |p: &PathBuf| p.starts_with(dir);
        let listed_known: Vec<PathBuf> = sent_paths(&replies, listed).into_iter().filter(from(known.path())).collect();
        assert_eq!(listed_known, [new.clone()], "only the new file of the known folder is listed");
        let at = |path: &Path, kind: fn(&Reply) -> Option<&Batch>| replies.iter().position(|r| kind(r).is_some_and(|b| b.entries.iter().any(|e| e.path == path)));
        let listed_new = at(&new, listed).expect("new file listed");
        let hashed_new = at(&new, hashed).expect("new file hashed");
        let read_new = replies.iter().position(|r| matches!(r, Reply::Metadata(m) if m.entries.iter().any(|e| e.path == new))).expect("new file's header read");
        assert!(listed_new < read_new && read_new < hashed_new, "listed, header read, then hashed");
        // (Whether `big` still had hashes left when the change arrived depends on the hash thread's speed, as in
        // `a_folder_added_while_hashing_is_listed_before_the_hashing_goes_on`; either way nothing is lost.)
        let hashed_known: Vec<PathBuf> = sent_paths(&replies, hashed).into_iter().filter(from(known.path())).collect();
        assert_eq!(hashed_known, [new], "the known files are not hashed again");
        assert_eq!(sent_paths(&replies, hashed).iter().filter(|p| p.starts_with(big.path())).count(), 6, "big finished");
        assert_eq!(finished.added, 7);
        assert!(finished.confirmed.iter().any(|(f, _)| *f == changed), "the delta listing is the folder's new baseline");
    }

    #[test]
    fn a_file_still_being_written_is_listed_at_once_and_read_only_after_it_settled() {
        let dir = fake_folder(0);
        let folder: Folder = (dir.path().to_owned(), false);
        let mut project = Project::default();
        project.scan_folder(dir.path(), false, &rawgraph_io::is_supported, &|_: &Path| None);
        let copying = dir.path().join("copying.jpg");
        std::fs::write(&copying, "half a picture").expect("write");
        let mut settle = Settle::with_quiet(Duration::from_millis(800));
        let progress = Progress::default();
        progress.set_quiet(settle.quiet());
        progress.begin();
        let mut replies: Vec<Reply> = Vec::new();
        let first = super::scan(project.clone(), Vec::new(), vec![folder.clone()], &mut settle, &progress, &mut |r| {
            replies.push(r);
            true
        });
        assert_eq!(sent_paths(&replies, listed), [copying.clone()], "a pending tile at once");
        assert!(sent_paths(&replies, hashed).is_empty(), "not hashed while it may still be written");
        assert!(replies.iter().all(|r| !matches!(r, Reply::Metadata(_))), "its header is not read yet");
        assert!(replies.iter().any(|r| matches!(r, Reply::Held { files, .. } if files == &[copying.clone()])), "the UI lists it again");
        assert_eq!(first.failed, 0, "not reported as unreadable");
        // The UI merges the listing; the next delta listing (after the quiet time) finds it unchanged.
        let mut listed_ids = HashMap::new();
        let batch = replies.iter().find_map(listed).expect("listed batch");
        project.merge_scanned(&batch.entries, &mut listed_ids);
        std::thread::sleep(Duration::from_millis(900));
        replies.clear();
        progress.begin();
        super::scan(project, Vec::new(), vec![folder], &mut settle, &progress, &mut |r| {
            replies.push(r);
            true
        });
        assert!(sent_paths(&replies, listed).is_empty(), "already in the gallery");
        assert_eq!(sent_paths(&replies, hashed), [copying], "settled: hashed now");
        assert!(replies.iter().any(|r| matches!(r, Reply::Metadata(_))), "and its header read");
    }

    #[test]
    fn a_change_reported_while_busy_joins_the_scan_and_otherwise_waits_for_a_free_worker() {
        let mut w = Worker::new();
        let (a, b): (Folder, Folder) = ((PathBuf::from("/a"), false), (PathBuf::from("/b"), true));
        w.last = vec![a.clone(), b.clone()];
        w.changed(vec![(PathBuf::from("/unknown"), false)]);
        assert!(w.changed.is_empty(), "a folder never scanned is the check's");
        w.changed(vec![a.clone()]);
        assert_eq!(w.changed, [a.clone()], "idle: queued for a delta scan");
        // A scan runs (fake: no request out): the change goes into it at once.
        w.scanning = true;
        w.changed(vec![b.clone()]);
        assert!(w.progress.extra_waiting(), "the running scan stops its hashing for it");
        assert_eq!(w.progress.take_extra().1, [b], "listed for what is new");
        // Held files: their folder is due again shortly.
        w.hold(&[PathBuf::from("/b/sub/x.cr3"), PathBuf::from("/a/y.cr3"), PathBuf::from("/c/z.cr3")]);
        assert!(w.held_due(Instant::now()).is_empty(), "not at once");
        let mut due = w.held_due(Instant::now() + HELD_RETRY);
        due.sort();
        assert_eq!(due, [a, (PathBuf::from("/b"), true)], "the folders of the held files, once each");
    }
}
