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
//!    b. then, folder by folder, hashing in visible-first order (`Progress::prioritize`), results
//!    streamed in small batches (`Reply::Hashed`; renamed files are relinked there). The hash threads
//!    run at low priority, and only two of them while gallery thumbnails are waiting;
//!    c. deferred capture metadata, streamed the same way (`Reply::Metadata`);
//!    d. `Reply::Finished` with the folders that may be remembered as scanned.
//!
//! The UI merges every batch with `Project::merge_scanned` / `merge_capture` (edits made
//! meanwhile are kept).
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rawgraph_core::ImageId;
use rawgraph_project::staged::{BatchRule, CatalogScan, HashQueue, Listing};
use rawgraph_project::{fingerprint_folder, FolderFingerprint, ImageEntry, Project};

pub type Folder = (PathBuf, bool);
type Known = HashMap<(String, Folder), FolderFingerprint>;
/// A folder to scan with its fingerprint; `None` for a folder never scanned (not walked by the check).
pub type ToScan = (Folder, Option<FolderFingerprint>);

/// Results of a running scan are published at most this often (the first one at once).
const BATCH: Duration = Duration::from_millis(150);
/// Metadata and hash-only changes mark the project dirty (and refresh the filters) at most this often.
const DIRTY_EVERY: Duration = Duration::from_secs(2);
/// Hash threads allowed while gallery thumbnails wait for a decode (both read the same disk).
const HASH_THREADS_BESIDE_THUMBS: usize = 2;

enum Request {
    Check { project: String, folders: Vec<Folder> },
    Scan { project: Box<Project>, folders: Vec<ToScan> },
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

/// What a check reports, in the order of `folders`. Folders never scanned (that exist) are reported at
/// once, without a walk: their listing is the walk, so a new Source folder shows its files without
/// waiting for the other folders to be walked. Only when every folder is known are they fingerprinted
/// (a directory walk each) and the changed ones reported.
fn check_folders(known: &Mutex<Known>, project: &str, folders: Vec<Folder>, supported: &dyn Fn(&Path) -> bool) -> Vec<ToScan> {
    let unknown: Vec<ToScan> = {
        let known = lock(known);
        folders.iter().filter(|f| !known.contains_key(&(project.to_owned(), (*f).clone())) && f.0.is_dir()).map(|f| (f.clone(), None)).collect()
    };
    if !unknown.is_empty() {
        return unknown;
    }
    let measured = folders
        .into_iter()
        .filter_map(|f| {
            let fp = fingerprint_folder(&f.0, f.1, supported).ok()?;
            Some((f, fp))
        })
        .collect();
    changed_folders(&lock(known), project, measured).into_iter().map(|(f, fp)| (f, Some(fp))).collect()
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
    /// Gallery thumbnails wait for a decode: hashing keeps to two threads (UI thread, every tick).
    thumbs_waiting: AtomicBool,
    /// Folders the user added while the scan runs (a new Source): listed before the hashing goes on.
    extra: Mutex<Vec<Folder>>,
    has_extra: AtomicBool,
}

impl Progress {
    /// A scan was queued (UI thread): the bar shows at once.
    fn begin(&self) {
        self.done.store(0, Ordering::Relaxed);
        self.total.store(0, Ordering::Relaxed);
        self.cancel.store(false, Ordering::Relaxed);
        self.listing.store(true, Ordering::Relaxed);
        self.listed.store(0, Ordering::Relaxed);
        *lock(&self.wanted) = (0, Vec::new());
        lock(&self.extra).clear();
        self.has_extra.store(false, Ordering::Relaxed);
        self.active.store(true, Ordering::Relaxed);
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
            if !extra.contains(&f) {
                extra.push(f);
            }
        }
        self.has_extra.store(!extra.is_empty(), Ordering::Relaxed);
    }

    /// Folders added while the scan runs; empties the list.
    fn take_extra(&self) -> Vec<Folder> {
        let mut extra = lock(&self.extra);
        self.has_extra.store(false, Ordering::Relaxed);
        std::mem::take(&mut *extra)
    }

    /// Folders are waiting to be listed: the hashing stops after the files in progress.
    fn extra_waiting(&self) -> bool {
        self.has_extra.load(Ordering::Relaxed)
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

/// Phases 2 and 3 of one listed folder: hashes (visible-first, several low-priority threads, two while
/// gallery thumbnails wait), then the capture metadata of the files that need it. Returns `(done, total)`
/// of this folder. Stops early (unfinished jobs stay in `scan`) when the scan is cancelled or folders
/// added meanwhile are waiting to be listed; `finished` tells.
fn index(project: &mut Project, scan: &mut CatalogScan, queue: &mut HashQueue, uuid: &str, progress: &Progress, send: &mut dyn FnMut(Reply) -> bool, base: (usize, usize)) -> Indexed {
    let jobs = queue.remaining();
    // One hash and one metadata read per file; corrected once the metadata list is known.
    let mut total = jobs * 2 + scan.metadata.len();
    let mut done = 0usize;
    progress.set(base.0, base.1 + total);
    let mut batch: Vec<ImageEntry> = Vec::new();
    let mut last: Option<Instant> = None;
    let stop = || progress.is_cancelled() || progress.extra_waiting();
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
    if stop() {
        return Indexed { done, total, finished: false };
    }
    let ids = std::mem::take(&mut scan.metadata);
    total = done + ids.len();
    let count = ids.len();
    for (n, id) in ids.iter().copied().enumerate() {
        if stop() {
            scan.metadata = ids[n..].to_vec();
            publish(send, progress, uuid, &mut batch, true);
            return Indexed { done, total, finished: false };
        }
        let Some(path) = project.image(id).map(|e| e.path.clone()) else { continue };
        let result = rawgraph_io::read_capture_info(&path);
        if let Some(entry) = project.finish_capture(id, result.ok()) {
            batch.push(entry);
        }
        done += 1;
        progress.set(base.0 + done, base.1 + total);
        if n + 1 == count || due(last) {
            publish(send, progress, uuid, &mut batch, true);
            last = Some(Instant::now());
        }
    }
    publish(send, progress, uuid, &mut batch, true);
    Indexed { done, total, finished: true }
}

/// What `index` got through.
struct Indexed {
    done: usize,
    total: usize,
    /// Every hash and metadata job ran (false: cancelled, or stopped for folders to list).
    finished: bool,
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
        let mut queue = HashQueue::new(&scan.hashes);
        index(&mut project, &mut scan, &mut queue, &uuid, progress, send, (0, 0));
        failed = scan.report.failed.len();
        report.failed = scan.report.failed.clone();
    }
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
    /// Every hash and metadata job of the folder ran.
    indexed: bool,
}

/// Phase 1 for one folder: reads the directory and streams what it finds (`Reply::Listed`, small
/// batches). No file is opened.
fn list(project: &mut Project, folder: &Folder, uuid: &str, progress: &Progress, send: &mut dyn FnMut(Reply) -> bool) -> CatalogScan {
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
    project.list_catalog_streaming(&folder.0, folder.1, &rawgraph_io::is_supported, BatchRule::default(), &mut notify, &mut emit)
}

/// Hash and metadata jobs left in the folders other than `except` (for one progress bar over all).
fn pending_elsewhere(folders: &[FolderScan], except: usize) -> usize {
    folders.iter().enumerate().filter(|(i, f)| *i != except && !f.indexed).map(|(_, f)| f.queue.remaining() * 2 + f.scan.metadata.len()).sum()
}

/// Phase 1 for every folder of the request (and those added meanwhile), then phase 2 folder by folder.
/// A folder added while hashing runs (a new Source) is listed as soon as the hash threads stopped.
fn scan(mut project: Project, folders: Vec<ToScan>, progress: &Progress, send: &mut dyn FnMut(Reply) -> bool) -> ScanResult {
    let uuid = project.uuid().to_owned();
    let mut todo: std::collections::VecDeque<ToScan> = folders.into();
    let mut scans: Vec<FolderScan> = Vec::new();
    // Folders not listed because of a cancel: they count as seen, or the next check would start them again.
    let mut skipped: Vec<(Folder, FolderFingerprint)> = Vec::new();
    // Files of the folders indexed so far, so one bar covers all folders of the request.
    let (mut done_before, mut total_before) = (0usize, 0usize);
    loop {
        for extra in progress.take_extra() {
            if !scans.iter().any(|f| f.folder == extra) && !todo.iter().any(|t| t.0 == extra) {
                todo.push_back((extra, None));
            }
        }
        while let Some((folder, fp)) = todo.pop_front() {
            if progress.is_cancelled() {
                if let Some(fp) = fp.or_else(|| fingerprint_folder(&folder.0, folder.1, &rawgraph_io::is_supported).ok()) {
                    skipped.push((folder, fp));
                }
                continue;
            }
            let scan = list(&mut project, &folder, &uuid, progress, &mut *send);
            let fingerprint = fp.or_else(|| scan.listed.clone());
            let queue = HashQueue::new(&scan.hashes);
            scans.push(FolderScan { folder, fingerprint, indexed: scan.report.cancelled, scan, queue });
        }
        if progress.is_cancelled() {
            break;
        }
        progress.start_indexing();
        let Some(i) = scans.iter().position(|f| !f.indexed) else {
            if progress.extra_waiting() {
                continue;
            }
            break;
        };
        let others = pending_elsewhere(&scans, i);
        let f = &mut scans[i];
        let r = index(&mut project, &mut f.scan, &mut f.queue, &uuid, progress, &mut *send, (done_before, total_before + others));
        done_before += r.done;
        // An interrupted folder counts again with what is left when it goes on.
        total_before += if r.finished { r.total } else { r.done };
        f.indexed = r.finished;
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
        let (folder, recursive) = &f.folder;
        let still = fingerprint_folder(folder, *recursive, &rawgraph_io::is_supported).ok();
        let stopped = report.cancelled || progress.is_cancelled();
        // A folder never scanned whose listing was cancelled: remembered as it is now.
        let Some(fp) = f.fingerprint.clone().or_else(|| still.clone().filter(|_| stopped)) else { continue };
        if (report.failed.is_empty() || stopped) && still.as_ref() == Some(&fp) {
            confirmed.push((f.folder.clone(), fp));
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
                            let folders = check_folders(&shared, &project, folders, &rawgraph_io::is_supported);
                            replies.send(Reply::Changed { folders, project }).is_ok()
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
        Self { tx, rx, queued: Vec::new(), busy: false, scanning: false, last: Vec::new(), known, progress, listed: HashMap::new(), unsaved: false, last_dirty: None, last_report: None }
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

    /// Scans the changed folders of a snapshot, in the given order.
    pub fn scan(&mut self, project: &Project, folders: Vec<ToScan>) {
        self.progress.begin();
        self.listed.clear();
        self.busy = self.tx.send(Request::Scan { project: Box::new(project.clone()), folders }).is_ok();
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
                Reply::Finished(result) => {
                    self.busy = false;
                    self.scanning = false;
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
        let first_metadata = replies.iter().position(|r| matches!(r, Reply::Metadata(_))).expect("metadata batch");
        let last_hashed = replies.iter().rposition(|r| matches!(r, Reply::Hashed(_))).expect("hash batch");
        assert!(last_hashed < first_metadata, "metadata follows the hashes");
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
        let listed_b = replies.iter().position(|r| matches!(r, Reply::Listed(l) if l.entries.iter().any(|e| e.path.starts_with(b.path())))).expect("b listed");
        // Hashes already running finish (and are published); everything after them waits for b's listing.
        let first_metadata_a = replies.iter().position(|r| matches!(r, Reply::Metadata(m) if m.entries.iter().any(|e| e.path.starts_with(a.path())))).expect("a read");
        assert!(listed_b < first_metadata_a, "b did not wait for the rest of a");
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
    fn folders_never_scanned_are_reported_at_once_without_a_walk() {
        let (a, b) = (fake_folder(1), fake_folder(1));
        let known = Mutex::new(Known::new());
        let fa: Folder = (a.path().to_owned(), false);
        let fb: Folder = (b.path().to_owned(), false);
        let missing: Folder = (a.path().join("gone"), false);
        lock(&known).insert(("p".to_owned(), fa.clone()), fingerprint(a.path()));
        let walked = std::sync::atomic::AtomicUsize::new(0);
        let supported = |p: &Path| {
            walked.fetch_add(1, Ordering::Relaxed);
            rawgraph_io::is_supported(p)
        };
        let out = check_folders(&known, "p", vec![fb.clone(), fa.clone(), missing], &supported);
        assert_eq!(out, vec![(fb.clone(), None)], "only the unknown folder that exists, nothing walked");
        assert_eq!(walked.load(Ordering::Relaxed), 0);
        lock(&known).insert(("p".to_owned(), fb.clone()), fingerprint(b.path()));
        assert!(check_folders(&known, "p", vec![fb, fa], &supported).is_empty(), "all known and unchanged");
        assert!(walked.load(Ordering::Relaxed) > 0, "known folders are fingerprinted");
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
}
