//! Background source-folder sync. Two steps, both off the UI thread:
//! 1. `check`: the worker fingerprints the folders (names, sizes, mtimes; no file is opened) and
//!    reports which ones changed since they were last scanned. The UI sends only folder paths,
//!    so the periodic check costs the UI nothing even for a large project.
//! 2. `scan`: only for changed folders the UI sends a snapshot of the project; the worker scans
//!    it (hashes, metadata) and returns the result, which the UI merges with
//!    `Project::apply_scan_diff` (edits made meanwhile are kept).
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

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

fn scan(known: &mut Known, project: Project, folders: Vec<(Folder, FolderFingerprint)>) -> ScanResult {
    let mut scanned = project.clone();
    let (mut added, mut relinked, mut updated, mut failed) = (0, 0, 0, 0);
    for ((folder, recursive), fp) in folders {
        let report = scanned.scan_folder_with(&folder, recursive, &rawgraph_io::is_supported, &|path| rawgraph_io::read_capture_info(path).ok(), &mut |_| true);
        added += report.added.len();
        relinked += report.relinked.len();
        updated += report.updated.len();
        failed += report.failed.len();
        // Only a clean scan of a folder that did not change meanwhile is remembered; otherwise the
        // next check scans it again.
        let still = fingerprint_folder(&folder, recursive, &rawgraph_io::is_supported).ok();
        if report.failed.is_empty() && !report.cancelled && still.as_ref() == Some(&fp) {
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
}

impl Worker {
    pub fn new() -> Self {
        let (tx, requests) = mpsc::channel::<Request>();
        let (replies, rx) = mpsc::channel::<Reply>();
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
                        Request::Scan { project, folders } => Reply::Scanned(Box::new(scan(&mut known, *project, folders))),
                    };
                    if replies.send(reply).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn folder sync thread");
        Self { tx, rx, busy: false, last: Vec::new() }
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
        self.busy = self.tx.send(Request::Scan { project: Box::new(project.clone()), folders }).is_ok();
    }

    pub fn poll(&mut self) -> Option<Reply> {
        let reply = self.rx.try_recv().ok()?;
        self.busy = false;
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
    fn summary_names_what_changed_and_is_empty_otherwise() {
        let p = Project::default();
        let r = |added, relinked, updated, failed| ScanResult { before: p.clone(), scanned: p.clone(), added, relinked, updated, failed };
        assert_eq!(summary(&r(0, 0, 0, 0)), "");
        assert_eq!(summary(&r(3, 1, 0, 0)), "Source folders updated: 3 new, 1 renamed or moved");
        assert_eq!(summary(&r(0, 0, 2, 1)), "Source folders updated: 2 changed, 1 unreadable");
    }
}
