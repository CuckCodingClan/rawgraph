//! Serial background source-folder checks; the UI only submits a snapshot when idle.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use rawgraph_project::{fingerprint_folder, FolderFingerprint, Project};

struct Request { project: Project, folders: Vec<(PathBuf, bool)> }
pub struct ResultSet { pub before: Project, pub scanned: Project, pub summary: String }

pub struct Worker { tx: Sender<Request>, rx: Receiver<ResultSet>, pub busy: bool }
impl Worker {
    pub fn new() -> Self {
        let (tx, requests) = mpsc::channel::<Request>();
        let (results, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut fingerprints: HashMap<(String, PathBuf, bool), FolderFingerprint> = HashMap::new();
            while let Ok(request) = requests.recv() {
                let before = request.project;
                let mut scanned = before.clone();
                let mut summary = String::new();
                for (folder, recursive) in request.folders {
                    let key = (before.uuid().to_owned(), folder.clone(), recursive);
                    let Ok(fp) = fingerprint_folder(&folder, recursive, &rawgraph_io::is_supported) else { continue };
                    if fingerprints.get(&key) == Some(&fp) { continue; }
                    let report = scanned.scan_folder_with(&folder, recursive, &rawgraph_io::is_supported,
                        &|path| rawgraph_io::read_capture_info(path).ok(), &mut |_| true);
                    if report.failed.is_empty() && !report.cancelled {
                        if let Ok(after) = fingerprint_folder(&folder, recursive, &rawgraph_io::is_supported) {
                            if after == fp { fingerprints.insert(key, fp); }
                        }
                    }
                    summary = format!("Updating {}: {} new, {} renamed", folder.display(), report.added.len(), report.relinked.len());
                }
                scanned.refresh_missing();
                if results.send(ResultSet { before, scanned, summary }).is_err() { break; }
            }
        });
        Self { tx, rx, busy: false }
    }
    pub fn submit(&mut self, project: &Project, folders: Vec<(PathBuf, bool)>) {
        if !self.busy && !folders.is_empty() {
            self.busy = self.tx.send(Request { project: project.clone(), folders }).is_ok();
        }
    }
    pub fn poll(&mut self) -> Option<ResultSet> {
        let result = self.rx.try_recv().ok()?;
        self.busy = false;
        Some(result)
    }
}
