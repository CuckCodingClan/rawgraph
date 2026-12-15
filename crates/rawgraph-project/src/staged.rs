//! Directory-only catalog discovery, followed by independently scheduled file work.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rawgraph_core::{CaptureInfo, ImageId};

use crate::{ids, modified_ms, util, Flag, FolderFingerprint, ImageEntry, Project, ScanReport};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listing {
    Counting(usize),
    Count(usize),
}

/// When [`Project::list_catalog_streaming`] closes a batch: after `files` files or after `every`,
/// whichever comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchRule {
    pub files: usize,
    pub every: Duration,
}

impl Default for BatchRule {
    /// 200 files or 100 ms: the first rows show within about a tenth of a second.
    fn default() -> Self {
        Self { files: 200, every: Duration::from_millis(100) }
    }
}

/// State of one streamed walk.
struct Walk {
    /// Found since the last batch.
    pending: Vec<(PathBuf, std::fs::Metadata)>,
    /// New files that may be relinks, decided when the walk ended.
    held: Vec<(PathBuf, std::fs::Metadata)>,
    /// Path keys of every file found (a catalog image listed here is not missing).
    keys: HashSet<String>,
    /// (path below the folder, size, time) of every file found: the folder's fingerprint.
    fingerprint: Vec<(PathBuf, u64, Option<std::time::SystemTime>)>,
    count: usize,
    last: Instant,
    stopped: bool,
    /// The folder was recorded in the project's folder list.
    noted: bool,
    /// Only new, changed and re-found files reach `emit` ([`Project::list_catalog_delta`]).
    delta: bool,
}

/// Size and modification time of a file as a listing saw it (ms since the Unix epoch, like the catalog).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    pub mtime_ms: Option<i64>,
}

pub struct CatalogScan {
    pub entries: Vec<ImageEntry>,
    pub report: ScanReport,
    pub hashes: Vec<HashJob>,
    /// Images whose capture data is still to be read from the header (`needs_header_read`).
    pub metadata: Vec<ImageId>,
    candidates: HashMap<(u64, String), Vec<ImageId>>,
    /// Fingerprint of the folder as the streamed listing saw it (complete listings without read
    /// errors only; [`Project::list_catalog_streaming`]). Saves a second walk of a folder never scanned.
    pub listed: Option<FolderFingerprint>,
    /// Catalog images of the folder the delta listing did not find ([`Project::list_catalog_delta`],
    /// complete listings without read errors only): flagged missing in the scanned project.
    pub gone: Vec<ImageId>,
}

impl CatalogScan {
    fn empty() -> Self {
        Self { entries: Vec::new(), report: ScanReport::default(), hashes: Vec::new(), metadata: Vec::new(), candidates: HashMap::new(), listed: None, gone: Vec::new() }
    }

    /// Takes the work of files `ready` turns down (still being written) out of the scan: their hash
    /// jobs and header reads. Their entries stay in the project, pending, so a later listing of the
    /// folder queues them again. `ready` gets the file's stamp as the listing saw it (for a file waiting
    /// only for its header read: as the catalog has it). Returns how many jobs were held back.
    pub fn hold_back(&mut self, project: &Project, ready: &mut dyn FnMut(&Path, FileStamp) -> bool) -> usize {
        let before = self.hashes.len() + self.metadata.len();
        self.hashes.retain(|j| ready(&j.path, FileStamp { size: j.size, mtime_ms: j.mtime }));
        self.metadata.retain(|id| project.image(*id).is_none_or(|e| ready(&e.path, FileStamp { size: e.file_size, mtime_ms: e.modified_unix_ms })));
        before - (self.hashes.len() + self.metadata.len())
    }
}

pub struct HashJob {
    pub path: PathBuf,
    pub id: Option<ImageId>,
    size: u64,
    mtime: Option<i64>,
    previous: Option<(u64, String, CaptureInfo)>,
}

impl HashJob {
    /// Size and time of the file when it was listed.
    pub fn stamp(&self) -> FileStamp {
        FileStamp { size: self.size, mtime_ms: self.mtime }
    }
}

/// Job indices in visible-first order. Reprioritizing never queues a job twice.
pub struct HashQueue {
    remaining: HashSet<usize>,
    natural: VecDeque<usize>,
    priority: VecDeque<usize>,
    by_id: HashMap<ImageId, usize>,
}

impl HashQueue {
    pub fn new(jobs: &[HashJob]) -> Self {
        Self {
            remaining: (0..jobs.len()).collect(),
            natural: (0..jobs.len()).collect(),
            priority: VecDeque::new(),
            by_id: jobs.iter().enumerate().filter_map(|(i, job)| Some((job.id?, i))).collect(),
        }
    }

    /// The same order for a plain list of images (index i = `ids[i]`), e.g. the capture metadata reads.
    pub fn for_ids(ids: &[ImageId]) -> Self {
        Self {
            remaining: (0..ids.len()).collect(),
            natural: (0..ids.len()).collect(),
            priority: VecDeque::new(),
            by_id: ids.iter().enumerate().map(|(i, id)| (*id, i)).collect(),
        }
    }

    pub fn prioritize(&mut self, wanted: &[ImageId]) {
        self.priority = wanted.iter().filter_map(|id| self.by_id.get(id).copied()).collect();
    }

    pub fn take(&mut self) -> Option<usize> {
        while let Some(i) = self.priority.pop_front().or_else(|| self.natural.pop_front()) {
            if self.remaining.remove(&i) {
                return Some(i);
            }
        }
        None
    }

    /// Jobs not taken yet.
    pub fn remaining(&self) -> usize {
        self.remaining.len()
    }

    /// The job of image `id` is still waiting (not taken yet).
    pub fn queued(&self, id: ImageId) -> bool {
        self.by_id.get(&id).is_some_and(|i| self.remaining.contains(i))
    }

    /// Drops the waiting job of image `id` (its file is still being written; a later listing queues it again).
    pub fn skip(&mut self, id: ImageId) {
        if let Some(i) = self.by_id.get(&id) {
            self.remaining.remove(i);
        }
    }
}

impl Project {
    /// Publishes the count before sorting and assembling the catalog. No file
    /// contents are opened here. Only new paths that may be relinks have their
    /// identity deferred; no provisional ID can escape into the graph.
    pub fn list_catalog(
        &mut self,
        folder: &Path,
        recursive: bool,
        is_supported: &(dyn Fn(&Path) -> bool + Sync),
        notify: &mut dyn FnMut(Listing) -> bool,
    ) -> CatalogScan {
        let mut scan = CatalogScan::empty();
        let folder = match std::path::absolute(folder) {
            Ok(path) => path,
            Err(e) => {
                scan.report.failed.push((folder.to_owned(), e.to_string()));
                return scan;
            }
        };
        let mut cancelled = false;
        let mut files = crate::collect_files_with(&folder, recursive, is_supported, &mut scan.report.failed, &mut |n| {
            cancelled = !notify(Listing::Counting(n));
            !cancelled
        });
        if cancelled || !notify(Listing::Count(files.len())) {
            scan.report.cancelled = true;
            return scan;
        }
        if folder.is_dir() {
            self.note_folder(&folder, recursive);
        }
        util::sort_under(&folder, &mut files);
        let keys: HashSet<_> = files.iter().map(|(path, _)| util::path_key(path)).collect();
        let by_path: HashMap<_, _> = self.images.iter().map(|e| (util::path_key(&e.path), e.id)).collect();
        let new_sizes: HashSet<_> = files.iter().filter(|(p, _)| !by_path.contains_key(&util::path_key(p))).map(|(_, m)| m.len()).collect();
        let candidate_sizes = self.relink_candidates(&mut scan, &new_sizes, &keys);
        let mut entries = Vec::new();
        for file in files {
            if let Some((path, meta)) = self.list_file(&mut scan, &by_path, file, &|size| candidate_sizes.contains(&size), &mut entries, false) {
                scan.hashes.push(HashJob { size: meta.len(), mtime: modified_ms(&meta), path, id: None, previous: None });
            }
        }
        scan.entries = entries;
        scan
    }

    /// Like [`Project::list_catalog`], but the files reach `emit` while the folder is still being read:
    /// a batch is closed after `rule.files` files or `rule.every`, whichever comes first, so the first
    /// entries and the running count appear long before a large folder (or one on a network drive) is
    /// read to the end. Batches are sorted by name inside themselves only; ids follow the walk.
    ///
    /// Relinks: a new file whose byte size equals the size of any hashed catalog image might be a
    /// renamed or moved catalog file. Whether it is can only be told once the whole folder is listed
    /// (which catalog files are gone), so such a file is held back until the walk ends; then it either
    /// waits for its hash as before (it may be a relink) or is listed like any new file. Exact byte-size
    /// collisions between different photos are rare, so nearly every file is listed at once, and the
    /// relink decision is the one [`Project::list_catalog`] makes.
    ///
    /// `emit` or `notify` returning false cancels: what was emitted stays in the project, pending.
    pub fn list_catalog_streaming(
        &mut self,
        folder: &Path,
        recursive: bool,
        is_supported: &(dyn Fn(&Path) -> bool + Sync),
        rule: BatchRule,
        notify: &mut dyn FnMut(Listing) -> bool,
        emit: &mut dyn FnMut(Vec<ImageEntry>) -> bool,
    ) -> CatalogScan {
        self.list_streaming(folder, recursive, is_supported, rule, notify, emit, false)
    }

    /// [`Project::list_catalog_streaming`] for a folder whose files the caller has already (a running
    /// app re-listing a folder that changed): only what is new reaches `emit` (new files, files whose
    /// size or time changed, catalog files found again after they were missing), so a new file in a
    /// folder of thousands costs one directory walk and one small batch, not the whole catalog again.
    /// A catalog file listed before but not hashed yet keeps its capture data (a header read for the
    /// same size and time stays valid) and gets a hash job again; a caller running other scans of the
    /// folder drops the jobs those still have queued.
    pub fn list_catalog_delta(
        &mut self,
        folder: &Path,
        recursive: bool,
        is_supported: &(dyn Fn(&Path) -> bool + Sync),
        rule: BatchRule,
        notify: &mut dyn FnMut(Listing) -> bool,
        emit: &mut dyn FnMut(Vec<ImageEntry>) -> bool,
    ) -> CatalogScan {
        self.list_streaming(folder, recursive, is_supported, rule, notify, emit, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn list_streaming(
        &mut self,
        folder: &Path,
        recursive: bool,
        is_supported: &(dyn Fn(&Path) -> bool + Sync),
        rule: BatchRule,
        notify: &mut dyn FnMut(Listing) -> bool,
        emit: &mut dyn FnMut(Vec<ImageEntry>) -> bool,
        delta: bool,
    ) -> CatalogScan {
        let mut scan = CatalogScan::empty();
        let folder = match std::path::absolute(folder) {
            Ok(path) => path,
            Err(e) => {
                scan.report.failed.push((folder.to_owned(), e.to_string()));
                return scan;
            }
        };
        let by_path: HashMap<_, _> = self.images.iter().map(|e| (util::path_key(&e.path), e.id)).collect();
        let hashed_sizes: HashSet<u64> = self.images.iter().filter(|e| !e.content_hash.is_empty()).map(|e| e.file_size).collect();
        let mut failed = Vec::new();
        let mut walk = Walk { pending: Vec::new(), held: Vec::new(), keys: HashSet::new(), fingerprint: Vec::new(), count: 0, last: Instant::now(), stopped: false, noted: false, delta };
        crate::walk_files(&folder, recursive, is_supported, &mut failed, &mut |found| {
            match found {
                Some((path, meta, symlink)) => {
                    // `fingerprint_folder` leaves symlinked files out; the fingerprints must agree.
                    if !symlink {
                        if let Ok(relative) = path.strip_prefix(&folder) {
                            walk.fingerprint.push((relative.to_path_buf(), meta.len(), meta.modified().ok()));
                        }
                    }
                    walk.keys.insert(util::path_key(&path));
                    walk.count += 1;
                    walk.pending.push((path, meta));
                }
                None => walk.stopped |= !notify(Listing::Counting(walk.count)),
            }
            if !walk.stopped && !walk.pending.is_empty() && (walk.pending.len() >= rule.files || walk.last.elapsed() >= rule.every) {
                walk.stopped = !self.flush_listed(&mut scan, &folder, recursive, &by_path, &hashed_sizes, &mut walk, emit);
            }
            !walk.stopped
        });
        scan.report.failed.extend(failed);
        if !walk.stopped && !walk.pending.is_empty() {
            walk.stopped = !self.flush_listed(&mut scan, &folder, recursive, &by_path, &hashed_sizes, &mut walk, emit);
        }
        if walk.stopped || !notify(Listing::Count(walk.count)) {
            scan.report.cancelled = true;
            return scan;
        }
        if !walk.noted && folder.is_dir() {
            self.note_folder(&folder, recursive);
        }
        // The held files: now that the whole folder is known, decide as `list_catalog` does.
        let new_sizes: HashSet<u64> = walk.held.iter().map(|(_, m)| m.len()).collect();
        let candidate_sizes = if new_sizes.is_empty() { HashSet::new() } else { self.relink_candidates(&mut scan, &new_sizes, &walk.keys) };
        let mut held = std::mem::take(&mut walk.held);
        util::sort_under(&folder, &mut held);
        let mut batch = Vec::new();
        for (path, meta) in held {
            let (size, mtime) = (meta.len(), modified_ms(&meta));
            if candidate_sizes.contains(&size) {
                scan.hashes.push(HashJob { path, id: None, size, mtime, previous: None });
            } else {
                batch.push(self.add_new(&mut scan, path, size, mtime));
            }
        }
        if !batch.is_empty() && !emit(batch) {
            scan.report.cancelled = true;
            return scan;
        }
        if scan.report.failed.is_empty() {
            if delta {
                self.mark_gone(&mut scan, &folder, recursive, &walk.keys);
            }
            scan.listed = Some(FolderFingerprint::from_entries(walk.fingerprint));
        }
        scan
    }

    /// Flags the catalog images of `folder` (below it when `recursive`) the listing did not find
    /// (`keys`) and that are gone from disk as missing, in `scan.gone`. Only those few are looked up.
    fn mark_gone(&mut self, scan: &mut CatalogScan, folder: &Path, recursive: bool, keys: &HashSet<String>) {
        for e in &mut self.images {
            let inside = if recursive { e.path.starts_with(folder) } else { e.path.parent() == Some(folder) };
            if inside && !e.missing && !keys.contains(&util::path_key(&e.path)) && std::fs::metadata(&e.path).is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound) {
                e.missing = true;
                scan.gone.push(e.id);
            }
        }
    }

    /// One batch of a streamed listing: sorted by name, put into the scan, handed to `emit`.
    #[allow(clippy::too_many_arguments)]
    fn flush_listed(
        &mut self,
        scan: &mut CatalogScan,
        folder: &Path,
        recursive: bool,
        by_path: &HashMap<String, ImageId>,
        hashed_sizes: &HashSet<u64>,
        walk: &mut Walk,
        emit: &mut dyn FnMut(Vec<ImageEntry>) -> bool,
    ) -> bool {
        if !walk.noted && folder.is_dir() {
            self.note_folder(folder, recursive);
            walk.noted = true;
        }
        let mut files = std::mem::take(&mut walk.pending);
        util::sort_under(folder, &mut files);
        let mut batch = Vec::with_capacity(files.len());
        for file in files {
            if let Some(held) = self.list_file(scan, by_path, file, &|size| hashed_sizes.contains(&size), &mut batch, walk.delta) {
                walk.held.push(held);
            }
        }
        walk.last = Instant::now();
        batch.is_empty() || emit(batch)
    }

    /// Catalog images that a new file of one of `new_sizes` could be a renamed copy of: hashed, not at a
    /// listed path (`keys`) and gone from disk. They become the scan's relink candidates; returns their sizes.
    fn relink_candidates(&self, scan: &mut CatalogScan, new_sizes: &HashSet<u64>, keys: &HashSet<String>) -> HashSet<u64> {
        let mut candidate_sizes = HashSet::new();
        for e in &self.images {
            if !e.content_hash.is_empty() && new_sizes.contains(&e.file_size) && !keys.contains(&util::path_key(&e.path))
                && std::fs::metadata(&e.path).is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
            {
                candidate_sizes.insert(e.file_size);
                scan.candidates.entry((e.file_size, e.content_hash.clone())).or_default().push(e.id);
            }
        }
        for ids in scan.candidates.values_mut() { ids.reverse(); }
        candidate_sizes
    }

    /// Puts one listed file into the scan. A catalog file (same path) is hashed again only when its size or
    /// time changed; a new file whose size `defer` names is returned untouched (its identity waits for its
    /// hash or the end of the listing); any other new file gets a pending entry. Listed entries go to `out`;
    /// with `delta` only those that are new to the caller (new, changed, found again after missing).
    fn list_file(
        &mut self,
        scan: &mut CatalogScan,
        by_path: &HashMap<String, ImageId>,
        (path, meta): (PathBuf, std::fs::Metadata),
        defer: &dyn Fn(u64) -> bool,
        out: &mut Vec<ImageEntry>,
        delta: bool,
    ) -> Option<(PathBuf, std::fs::Metadata)> {
        let size = meta.len();
        let mtime = modified_ms(&meta);
        let Some(&id) = by_path.get(&util::path_key(&path)) else {
            if defer(size) {
                return Some((path, meta));
            }
            out.push(self.add_new(scan, path, size, mtime));
            return None;
        };
        let e = self.image_mut(id).expect("listed catalog id");
        let same_stat = size == e.file_size && mtime.is_some() && mtime == e.modified_unix_ms;
        let found_again = std::mem::replace(&mut e.missing, false);
        if same_stat && !e.content_hash.is_empty() {
            if needs_header_read(&e.capture) {
                scan.metadata.push(id);
            } else {
                scan.report.unchanged += 1;
            }
        } else if delta && same_stat {
            // Listed before, hash still due (held back while it was written, or not reached yet): what was
            // read from its header for this size and time stays valid.
            scan.hashes.push(HashJob { path, id: Some(id), size, mtime, previous: None });
            if !found_again {
                return None;
            }
        } else {
            let previous = (!e.content_hash.is_empty()).then(|| (e.file_size, std::mem::take(&mut e.content_hash), e.capture.clone()));
            e.file_size = size;
            e.modified_unix_ms = mtime;
            e.capture = pending_capture();
            scan.hashes.push(HashJob { path, id: Some(id), size, mtime, previous });
            out.push(e.clone());
            return None;
        }
        if !delta || found_again {
            out.push(self.image(id).expect("listed catalog id").clone());
        }
        None
    }

    /// A new pending entry found by a listing, with its hash job.
    fn add_new(&mut self, scan: &mut CatalogScan, path: PathBuf, size: u64, mtime: Option<i64>) -> ImageEntry {
        let e = self.add_pending(path.clone(), size, mtime);
        scan.report.added.push(e.id);
        scan.hashes.push(HashJob { path, id: Some(e.id), size, mtime, previous: None });
        e
    }

    /// Records the file in the project catalog without reading it, for files dropped or chosen by
    /// hand (not found by a folder scan): a file already in the catalog keeps its entry, any other
    /// supported existing file gets a pending entry (hash and metadata follow in the background,
    /// see [`Project::index_pending`]). Returns (absolute path, id) of every accepted file.
    pub fn add_files_pending(&mut self, files: &[PathBuf]) -> Vec<(PathBuf, ImageId)> {
        let mut by_path: HashMap<String, ImageId> = self.images.iter().map(|e| (util::path_key(&e.path), e.id)).collect();
        let mut out = Vec::new();
        for file in files {
            let Ok(path) = std::path::absolute(file) else { continue };
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            if !meta.is_file() {
                continue;
            }
            let key = util::path_key(&path);
            let id = match by_path.get(&key) {
                Some(&id) => id,
                None => {
                    let e = self.add_pending(path.clone(), meta.len(), modified_ms(&meta));
                    by_path.insert(key, e.id);
                    e.id
                }
            };
            out.push((path, id));
        }
        out
    }

    /// The background work of the scan still open for `ids` (run on a snapshot): a hash for entries
    /// without one, the header read for entries never read. Nothing for finished entries (the full
    /// metadata read is the content analysis' job, see [`needs_full_read`]).
    pub fn index_pending(&self, ids: &[ImageId]) -> CatalogScan {
        let mut scan = CatalogScan::empty();
        for &id in ids {
            let Some(e) = self.image(id) else { continue };
            if e.content_hash.is_empty() {
                scan.hashes.push(HashJob { path: e.path.clone(), id: Some(id), size: e.file_size, mtime: e.modified_unix_ms, previous: None });
            } else if needs_header_read(&e.capture) {
                scan.metadata.push(id);
            }
        }
        scan
    }

    fn add_pending(&mut self, path: PathBuf, size: u64, mtime: Option<i64>) -> ImageEntry {
        let id = self.alloc_id();
        let e = ImageEntry {
            id, uuid: ids::new_uuid(), path, file_size: size, modified_unix_ms: mtime,
            content_hash: String::new(), capture: pending_capture(), rating: 0,
            flag: Flag::None, color_label: None, keywords: Vec::new(), missing: false,
        };
        self.images.push(e.clone());
        e
    }

    /// Stores the result of reading a file's metadata. `None` (the file could not be read) settles the
    /// entry as "looked, found nothing": every `*_read` flag is set, so the file is not read again at every
    /// scan, and what an earlier read found is kept (an old record that is read again keeps its values).
    pub fn finish_capture(&mut self, id: ImageId, capture: Option<CaptureInfo>) -> Option<ImageEntry> {
        let e = self.image_mut(id)?;
        let before = std::mem::take(&mut e.capture);
        e.capture = match capture {
            Some(mut read) => {
                read.keep_content_of(&before);
                read
            }
            None => {
                let mut kept = if before.scan_pending { CaptureInfo::default() } else { before };
                (kept.focal_read, kept.angles_read, kept.extra_read, kept.layout_read) = (true, true, true, true);
                // A failed full read after a header-only one keeps the header values and is not repeated.
                kept.header_only = false;
                kept
            }
        };
        e.capture.scan_pending = false;
        Some(e.clone())
    }
}

impl CatalogScan {
    pub fn finish_hash(&mut self, project: &mut Project, index: usize, result: std::io::Result<(String, u64)>) -> Option<ImageEntry> {
        let job = &self.hashes[index];
        let (hash, size) = match result {
            Ok((hash, size)) if size == job.size => (hash, size),
            bad => {
                self.report.failed.push((job.path.clone(), bad.err().map_or_else(|| "file size changed during scan".to_owned(), |e| e.to_string())));
                return None;
            }
        };
        if job.id.is_none() {
            if let Some(id) = self.candidates.get_mut(&(size, hash.clone())).and_then(Vec::pop) {
                let e = project.image_mut(id).expect("relink candidate");
                e.path.clone_from(&job.path);
                e.modified_unix_ms = job.mtime;
                e.missing = false;
                self.report.relinked.push(id);
                if needs_header_read(&e.capture) {
                    self.metadata.push(id);
                }
                return Some(e.clone());
            }
        }
        let id = match job.id {
            Some(id) => id,
            None => {
                let e = project.add_pending(job.path.clone(), size, job.mtime);
                self.report.added.push(e.id);
                e.id
            }
        };
        let e = project.image_mut(id).expect("pending scan id");
        if let Some((old_size, old_hash, capture)) = &job.previous {
            if *old_size == size && *old_hash == hash {
                self.report.unchanged += 1;
                e.capture.clone_from(capture);
            } else {
                self.report.updated.push(id);
            }
        }
        e.content_hash = hash;
        if needs_header_read(&e.capture) {
            self.metadata.push(id);
        }
        Some(e.clone())
    }
}

/// What [`Project::merge_scanned`] changed in the live project.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Merged {
    /// Images that were new to the project.
    pub added: Vec<ImageId>,
    /// Images whose file moved or whose content changed: thumbnails and decoded pictures are stale.
    pub moved: Vec<ImageId>,
    /// Other file facts that changed (hash arrived, size, time, missing flag).
    pub updated: Vec<ImageId>,
}

impl Merged {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.moved.is_empty() && self.updated.is_empty()
    }
}

impl Project {
    /// Index of the live entry a scan entry stands for. `listed` maps scan uuids to the live id
    /// they were given (ids can differ when the project allocated ids while the scan ran).
    fn locate(&self, entry: &ImageEntry, listed: &HashMap<String, ImageId>) -> Option<usize> {
        let id = listed.get(&entry.uuid).copied().unwrap_or(entry.id);
        self.images.binary_search_by_key(&id.0, |e| e.id.0).ok().filter(|&i| self.images[i].uuid == entry.uuid)
    }

    /// Merges entries a background scan produced on a snapshot of this project (catalog, hash
    /// results) into the live project. Only the file facts are taken (path, hash, size, time,
    /// capture, missing); rating, flag, label and keywords edited meanwhile are kept. A
    /// half-finished entry (empty hash) never replaces one that has a hash. Unknown entries are
    /// added and keep the scan's id when it is still free, otherwise get a fresh one. `listed`
    /// remembers every uuid of the scan: an entry that was merged before but is gone now was
    /// removed meanwhile and is not added again. Cost per entry is a binary search, so a catalog
    /// of tens of thousands of files is merged in one call.
    pub fn merge_scanned(&mut self, entries: &[ImageEntry], listed: &mut HashMap<String, ImageId>) -> Merged {
        let mut merged = Merged::default();
        let mut paths: Option<HashSet<String>> = None;
        for entry in entries {
            if let Some(i) = self.locate(entry, listed) {
                let live = &mut self.images[i];
                listed.insert(entry.uuid.clone(), live.id);
                // Content statistics are computed by the UI from the picture: a scan snapshot may predate them.
                let mut capture = entry.capture.clone();
                if live.content_hash == entry.content_hash || entry.content_hash.is_empty() {
                    capture.keep_content_of(&live.capture);
                }
                let same = live.path == entry.path && live.content_hash == entry.content_hash && live.file_size == entry.file_size
                    && live.modified_unix_ms == entry.modified_unix_ms && live.capture == capture && live.missing == entry.missing;
                if same || (!live.content_hash.is_empty() && entry.content_hash.is_empty()) {
                    continue;
                }
                if live.path != entry.path || (!live.content_hash.is_empty() && live.content_hash != entry.content_hash) {
                    merged.moved.push(live.id);
                } else {
                    merged.updated.push(live.id);
                }
                live.path.clone_from(&entry.path);
                live.content_hash.clone_from(&entry.content_hash);
                live.file_size = entry.file_size;
                live.modified_unix_ms = entry.modified_unix_ms;
                live.capture = capture;
                live.missing = entry.missing;
            } else if !listed.contains_key(&entry.uuid) {
                let known = paths.get_or_insert_with(|| self.images.iter().map(|e| util::path_key(&e.path)).collect());
                if !known.insert(util::path_key(&entry.path)) {
                    continue;
                }
                let mut new = entry.clone();
                if entry.id.0 < self.next_image_id {
                    new.id = self.alloc_id();
                } else {
                    self.next_image_id = entry.id.0 + 1;
                }
                listed.insert(new.uuid.clone(), new.id);
                merged.added.push(new.id);
                self.images.push(new);
            }
        }
        merged
    }

    /// Merges deferred capture metadata of a background scan; returns the ids that changed.
    pub fn merge_capture(&mut self, entries: &[ImageEntry], listed: &HashMap<String, ImageId>) -> Vec<ImageId> {
        let mut changed = Vec::new();
        for entry in entries {
            let Some(i) = self.locate(entry, listed) else { continue };
            let live = &mut self.images[i];
            // The metadata read knows nothing about the picture's content: computed statistics stay.
            let mut capture = entry.capture.clone();
            capture.keep_content_of(&live.capture);
            if live.capture != capture {
                live.capture = capture;
                changed.push(live.id);
            }
        }
        changed
    }

    /// Stores the content values measured on the neutral small decode of `id` (#143). The caller touches
    /// the app when this returns `true`; `false` = unknown image or nothing changed.
    pub fn set_content_stats(&mut self, id: ImageId, stats: &rawgraph_core::ContentStats) -> bool {
        let Some(e) = self.image_mut(id) else { return false };
        let mut next = e.capture.clone();
        next.set_content(stats);
        if next == e.capture {
            return false;
        }
        e.capture = next;
        true
    }

    /// Stores the AI values (persons, faces, closed eyes, sky, subject) of the source picture of `id`.
    /// Same contract as [`Project::set_content_stats`].
    pub fn set_ai_content(&mut self, id: ImageId, ai: &rawgraph_core::AiContent) -> bool {
        let Some(e) = self.image_mut(id) else { return false };
        let mut next = e.capture.clone();
        next.set_ai_content(ai);
        if next == e.capture {
            return false;
        }
        e.capture = next;
        true
    }
}

/// The folder scan has to read the capture data of the file (from its header, #145): it was never read.
pub fn needs_header_read(c: &CaptureInfo) -> bool {
    c.scan_pending
}

/// The full metadata read (white balance, baseline exposure, camera angles, developed size) is still due:
/// the record comes from the fast header reader only (`header_only`, #145), or it was saved before the reader
/// looked for the focal length, camera angles, extra EXIF fields or orientation / size / GPS (`layout_read`,
/// #141). One read fills all of them, so an old project is read again once, not once per field. A read that
/// fails sets every flag and clears `header_only` (`finish_capture`), so it is not repeated. Done by the
/// background content analysis from the same file open as its small decode (#148), never by the scan.
/// A record never read (`scan_pending`) has no flag set and needs it too, after the header read.
pub fn needs_full_read(c: &CaptureInfo) -> bool {
    c.header_only || !(c.focal_read && c.angles_read && c.extra_read && c.layout_read)
}

fn pending_capture() -> CaptureInfo {
    CaptureInfo { scan_pending: true, ..Default::default() }
}
