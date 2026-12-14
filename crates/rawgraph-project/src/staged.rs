//! Directory-only catalog discovery, followed by independently scheduled file work.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use rawgraph_core::{CaptureInfo, ImageId};

use crate::{ids, modified_ms, util, Flag, ImageEntry, Project, ScanReport};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listing {
    Counting(usize),
    Count(usize),
}

pub struct CatalogScan {
    pub entries: Vec<ImageEntry>,
    pub report: ScanReport,
    pub hashes: Vec<HashJob>,
    pub metadata: Vec<ImageId>,
    candidates: HashMap<(u64, String), Vec<ImageId>>,
}

pub struct HashJob {
    pub path: PathBuf,
    pub id: Option<ImageId>,
    size: u64,
    mtime: Option<i64>,
    previous: Option<(u64, String, CaptureInfo)>,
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
        let mut scan = CatalogScan {
            entries: Vec::new(), report: ScanReport::default(), hashes: Vec::new(),
            metadata: Vec::new(), candidates: HashMap::new(),
        };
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
        for (path, meta) in files {
            let size = meta.len();
            let mtime = modified_ms(&meta);
            let key = util::path_key(&path);
            if let Some(&id) = by_path.get(&key) {
                let e = self.image_mut(id).expect("listed catalog id");
                let same_stat = size == e.file_size && mtime.is_some() && mtime == e.modified_unix_ms;
                e.missing = false;
                if same_stat && !e.content_hash.is_empty() {
                    if needs_metadata(&e.capture) {
                        scan.metadata.push(id);
                    } else {
                        scan.report.unchanged += 1;
                    }
                } else {
                    let previous = (!e.content_hash.is_empty()).then(|| (e.file_size, std::mem::take(&mut e.content_hash), e.capture.clone()));
                    e.file_size = size;
                    e.modified_unix_ms = mtime;
                    e.capture = pending_capture();
                    scan.hashes.push(HashJob { path, id: Some(id), size, mtime, previous });
                }
                scan.entries.push(e.clone());
            } else if candidate_sizes.contains(&size) {
                scan.hashes.push(HashJob { path, id: None, size, mtime, previous: None });
            } else {
                let e = self.add_pending(path.clone(), size, mtime);
                scan.report.added.push(e.id);
                scan.hashes.push(HashJob { path, id: Some(e.id), size, mtime, previous: None });
                scan.entries.push(e);
            }
        }
        scan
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

    /// The background work still open for `ids` (run on a snapshot): a hash for entries without
    /// one, capture metadata for entries whose metadata is pending. Nothing for finished entries.
    pub fn index_pending(&self, ids: &[ImageId]) -> CatalogScan {
        let mut scan = CatalogScan {
            entries: Vec::new(), report: ScanReport::default(), hashes: Vec::new(),
            metadata: Vec::new(), candidates: HashMap::new(),
        };
        for &id in ids {
            let Some(e) = self.image(id) else { continue };
            if e.content_hash.is_empty() {
                scan.hashes.push(HashJob { path: e.path.clone(), id: Some(id), size: e.file_size, mtime: e.modified_unix_ms, previous: None });
            } else if needs_metadata(&e.capture) {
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
                if needs_metadata(&e.capture) {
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
        if needs_metadata(&e.capture) {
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

/// The metadata of a file has to be read (again) in the background: it was never read (`scan_pending`), or
/// the record was saved before the reader looked for the focal length, camera angles, extra EXIF fields or
/// orientation / size / GPS (`layout_read`, #141). One pass reads all of them, so an old project is re-read
/// once, not once per field. A read that fails sets every flag (`finish_capture`), so it is not repeated.
/// A record filled by the fast header reader only (`header_only`, #145) still needs the full read.
pub fn needs_metadata(c: &CaptureInfo) -> bool {
    c.scan_pending || c.header_only || !(c.focal_read && c.angles_read && c.extra_read && c.layout_read)
}

fn pending_capture() -> CaptureInfo {
    CaptureInfo { scan_pending: true, ..Default::default() }
}
