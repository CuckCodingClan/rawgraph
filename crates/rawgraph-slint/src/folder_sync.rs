//! Background source-folder sync. Two steps, both off the UI thread:
//! 1. `check`: the worker fingerprints the folders (names, sizes, mtimes; no file is opened) and
//!    reports which ones changed since they were last scanned. The UI sends only folder paths,
//!    so the periodic check costs the UI nothing even for a large project.
//! 2. `scan`: only for changed folders the UI sends a snapshot of the project; the worker scans
//!    it (hashes, metadata) and returns the result, which the UI merges with
//!    `Project::apply_scan_diff` (edits made meanwhile are kept).
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use rawgraph_project::{fingerprint_folder, FolderFingerprint, Project};

pub type Folder = (PathBuf, bool);
type Known = HashMap<(String, Folder), FolderFingerprint>;

enum Request {
    Check { project: String, folders: Vec<Folder> },
    Scan { project: Box<Project>, folders: Vec<(Folder, FolderFingerprint)> },
}

pub enum Reply {
    /// These folders differ from their last scan (or were never scanned).
    Changed { project: String, folders: Vec<(Folder, FolderFingerprint)> },
    /// A finished scan of a snapshot.
    Scanned(Box<ScanResult>),
}

pub struct ScanResult {
    pub before: Project,
    pub scanned: Project,
    pub added: usize,
    pub relinked: usize,
    pub updated: usize,
    pub failed: usize,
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

/// Progress of the running scan, shared between the worker and the UI (status bar). The worker
/// writes counters, the UI reads them every tick and may ask for a cancel; no locks, no allocation.
#[derive(Default)]
pub struct Progress {
    active: AtomicBool,
    done: AtomicUsize,
    total: AtomicUsize,
    cancel: AtomicBool,
}

impl Progress {
    /// A scan was queued (UI thread): the bar shows at once.
    fn begin(&self) {
        self.done.store(0, Ordering::Relaxed);
        self.total.store(0, Ordering::Relaxed);
        self.cancel.store(false, Ordering::Relaxed);
        self.active.store(true, Ordering::Relaxed);
    }

    /// The scan result was handed to the UI.
    fn end(&self) {
        self.active.store(false, Ordering::Relaxed);
    }

    fn set(&self, done: usize, total: usize) {
        self.done.store(done, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// `(files done, files in total)` while a scan runs; the total is 0 until the folder is listed.
    pub fn snapshot(&self) -> Option<(usize, usize)> {
        self.active.load(Ordering::Relaxed).then(|| (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed)))
    }

    /// Stops the running scan after the file in progress; what was scanned so far is kept. The
    /// folders are not scanned again until their content changes.
    pub fn cancel(&self) {
        if self.active.load(Ordering::Relaxed) {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn cancelling(&self) -> bool {
        self.active.load(Ordering::Relaxed) && self.is_cancelled()
    }
}

fn scan(known: &mut Known, project: Project, folders: Vec<(Folder, FolderFingerprint)>, progress: &Progress) -> ScanResult {
    let mut scanned = project.clone();
    let (mut added, mut relinked, mut updated, mut failed) = (0, 0, 0, 0);
    // Files of the folders finished so far, so one bar covers all folders of the request.
    let (mut done_before, mut total_before) = (0usize, 0usize);
    for ((folder, recursive), fp) in folders {
        if progress.is_cancelled() {
            // Cancelled: the remaining folders count as seen, or the next check would start them again.
            known.insert((project.uuid().to_owned(), (folder, recursive)), fp);
            continue;
        }
        let mut last = (0usize, 0usize);
        let report = scanned.scan_folder_with(&folder, recursive, &rawgraph_io::is_supported, &|path| rawgraph_io::read_capture_info(path).ok(), &mut |p: &rawgraph_project::ScanProgress| {
            last = (p.done, p.total);
            progress.set(done_before + p.done, total_before + p.total);
            !progress.is_cancelled()
        });
        done_before += last.0;
        total_before += last.1;
        added += report.added.len();
        relinked += report.relinked.len();
        updated += report.updated.len();
        failed += report.failed.len();
        // Only a clean (or user-cancelled) scan of a folder that did not change meanwhile is
        // remembered; otherwise the next check scans it again.
        let still = fingerprint_folder(&folder, recursive, &rawgraph_io::is_supported).ok();
        if (report.failed.is_empty() || report.cancelled) && still.as_ref() == Some(&fp) {
            known.insert((project.uuid().to_owned(), (folder, recursive)), fp);
        }
    }
    scanned.refresh_missing();
    ScanResult { before: project, scanned, added, relinked, updated, failed }
}

pub struct Worker {
    tx: Sender<Request>,
    rx: Receiver<Reply>,
    /// A request is out; the next one waits (folders dropped meanwhile are picked up then).
    pub busy: bool,
    /// The folder list of the last check: a different list (a folder dropped or chosen) is checked at once.
    pub last: Vec<Folder>,
    /// Counters of the running scan (status bar) and its cancel flag.
    pub progress: Arc<Progress>,
}

impl Worker {
    pub fn new() -> Self {
        let (tx, requests) = mpsc::channel::<Request>();
        let (replies, rx) = mpsc::channel::<Reply>();
        let progress = Arc::new(Progress::default());
        let thread_progress = progress.clone();
        std::thread::Builder::new()
            .name("rawgraph-folder-sync".into())
            .spawn(move || {
                // Fingerprints of folders as they were when last scanned completely.
                let mut known = Known::new();
                while let Ok(request) = requests.recv() {
                    let reply = match request {
                        Request::Check { project, folders } => {
                            let measured = folders
                                .into_iter()
                                .filter_map(|f| {
                                    let fp = fingerprint_folder(&f.0, f.1, &rawgraph_io::is_supported).ok()?;
                                    Some((f, fp))
                                })
                                .collect();
                            Reply::Changed { folders: changed_folders(&known, &project, measured), project }
                        }
                        Request::Scan { project, folders } => Reply::Scanned(Box::new(scan(&mut known, *project, folders, &thread_progress))),
                    };
                    if replies.send(reply).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn folder sync thread");
        Self { tx, rx, busy: false, last: Vec::new(), progress }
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
        self.busy = self.tx.send(Request::Scan { project: Box::new(project.clone()), folders }).is_ok();
        if !self.busy {
            self.progress.end();
        }
    }

    pub fn poll(&mut self) -> Option<Reply> {
        let reply = self.rx.try_recv().ok()?;
        self.busy = false;
        if matches!(reply, Reply::Scanned(_)) {
            self.progress.end();
        }
        Some(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_cancelled_scan_adds_nothing_and_is_not_repeated_until_the_folder_changes() {
        let dir = std::env::temp_dir().join(format!("rawgraph-sync-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let folder: Folder = (dir.clone(), false);
        let Some(fp) = fingerprint_folder(&dir, false, &rawgraph_io::is_supported).ok() else { panic!("fingerprint of the scratch folder") };
        let progress = Progress::default();
        progress.begin();
        progress.cancel();
        let project = Project::default();
        let mut known = Known::new();
        let r = scan(&mut known, project.clone(), vec![(folder.clone(), fp.clone())], &progress);
        assert_eq!(r.added, 0);
        assert!(changed_folders(&known, project.uuid(), vec![(folder, fp)]).is_empty(), "remembered, so the next check does not start it again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn summary_names_what_changed_and_is_empty_otherwise() {
        let p = Project::default();
        let r = |added, relinked, updated, failed| ScanResult { before: p.clone(), scanned: p.clone(), added, relinked, updated, failed };
        assert_eq!(summary(&r(0, 0, 0, 0)), "");
        assert_eq!(summary(&r(3, 1, 0, 0)), "Source folders updated: 3 new, 1 renamed or moved");
        assert_eq!(summary(&r(0, 0, 2, 1)), "Source folders updated: 2 changed, 1 unreadable");
    }
}
