//! Watching the folders of the project for new, changed and removed files (#149), so a file copied into a
//! Source folder shows up about as fast as in the file manager:
//! - OS change notifications (`notify`: ReadDirectoryChangesW on Windows, inotify on Linux) for every Source
//!   folder, recursive when the Source includes subfolders, debounced (`Debounce`: 300 ms after the last
//!   event, at most 1 s after the first while events keep coming);
//! - polling as the fallback, because network shares may drop events and a watch can fail (share
//!   disconnected, too many handles): the viewed Source's folder every 2 s, the other Source folders every
//!   5 s, the project's older folders every 60 s (`Schedule`). Each walk runs on its own thread, so one slow
//!   folder delays no other, and none waits for the folder sync worker.
//!
//! The UI timer polls [`FolderWatch::changed`]; the folder sync lists the reported folders (only what is new,
//! `Project::list_catalog_delta`), also while a scan runs.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use notify::{RecursiveMode, Watcher};
use rawgraph_project::{fingerprint_folder, FolderFingerprint};

use crate::folder_sync::Folder;

/// Quiet time after the last notification of a folder before it is reported.
const QUIET: Duration = Duration::from_millis(300);
/// A folder with events that never stop (a long copy) is reported at least this often.
const MAX_WAIT: Duration = Duration::from_secs(1);
/// A watch that failed (or broke) is tried again after this long; the folder is polled meanwhile.
const REARM_AFTER: Duration = Duration::from_secs(30);

/// How urgent a folder is, which sets its polling interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    /// The folder of the Source being viewed.
    Viewed,
    /// The folder of another Source in the graph.
    Source,
    /// A folder of the project no Source uses any more.
    Project,
}

impl Tier {
    /// How often the folder is walked even without a notification.
    pub fn every(self) -> Duration {
        match self {
            Tier::Viewed => Duration::from_secs(2),
            Tier::Source => Duration::from_secs(5),
            Tier::Project => Duration::from_secs(60),
        }
    }

    /// Source folders get OS notifications; old project folders are only polled.
    fn watched(self) -> bool {
        self != Tier::Project
    }
}

/// Every folder once with its most urgent tier, in the order viewed, Sources, project.
pub fn tiers(viewed: Option<Folder>, sources: Vec<Folder>, project: Vec<Folder>) -> Vec<(Folder, Tier)> {
    let mut out: Vec<(Folder, Tier)> = Vec::new();
    let all = viewed.into_iter().map(|f| (f, Tier::Viewed)).chain(sources.into_iter().map(|f| (f, Tier::Source))).chain(project.into_iter().map(|f| (f, Tier::Project)));
    for (f, tier) in all {
        if !out.iter().any(|(o, _)| *o == f) {
            out.push((f, tier));
        }
    }
    out
}

/// The watched folder an event path belongs to: the deepest folder containing it (directly, or anywhere
/// below for a recursive one). Paths of unsupported files (sidecars, temp files) are ignored; a path without
/// an extension may be a folder and counts.
pub fn folder_of_event<'a>(folders: &'a [Folder], path: &Path, supported: &dyn Fn(&Path) -> bool) -> Option<&'a Folder> {
    if path.extension().is_some() && !supported(path) {
        return None;
    }
    folders
        .iter()
        .filter(|(dir, recursive)| path == dir || path.parent() == Some(dir.as_path()) || (*recursive && path.starts_with(dir)))
        .max_by_key(|(dir, _)| dir.components().count())
}

/// Trailing debounce of notifications per folder.
#[derive(Default)]
pub struct Debounce {
    /// Folder -> (first event of the burst, last event).
    pending: HashMap<Folder, (Instant, Instant)>,
}

impl Debounce {
    pub fn event(&mut self, folder: &Folder, now: Instant) {
        self.pending.entry(folder.clone()).and_modify(|(_, last)| *last = now).or_insert((now, now));
    }

    /// Folders quiet for `QUIET` since their last event, or waiting `MAX_WAIT` since their first.
    pub fn due(&mut self, now: Instant) -> Vec<Folder> {
        let ready: Vec<Folder> = self
            .pending
            .iter()
            .filter(|(_, (first, last))| now.duration_since(*last) >= QUIET || now.duration_since(*first) >= MAX_WAIT)
            .map(|(f, _)| f.clone())
            .collect();
        for f in &ready {
            self.pending.remove(f);
        }
        ready
    }

    fn forget(&mut self, keep: &dyn Fn(&Folder) -> bool) {
        self.pending.retain(|f, _| keep(f));
    }
}

/// When each folder is walked next. A folder whose walk is running is not due again until it ended.
#[derive(Default)]
pub struct Schedule {
    /// Folder -> (tier, next walk; `None` while its walk runs).
    folders: HashMap<Folder, (Tier, Option<Instant>)>,
}

impl Schedule {
    /// The folders to poll now. New folders are due at once; a folder that got more urgent is due no later
    /// than its new interval; folders no longer listed are dropped (a running walk's result is ignored).
    pub fn set(&mut self, folders: &[(Folder, Tier)], now: Instant) {
        self.folders.retain(|f, _| folders.iter().any(|(g, _)| g == f));
        for (f, tier) in folders {
            match self.folders.get_mut(f) {
                Some((t, next)) => {
                    if *tier < *t {
                        *next = next.map(|n| n.min(now + tier.every()));
                    }
                    *t = *tier;
                }
                None => {
                    self.folders.insert(f.clone(), (*tier, Some(now)));
                }
            }
        }
    }

    /// Folders whose walk is due; they count as walking until [`Schedule::walked`].
    pub fn due(&mut self, now: Instant) -> Vec<Folder> {
        let mut out = Vec::new();
        for (f, (_, next)) in &mut self.folders {
            if next.is_some_and(|n| n <= now) {
                *next = None;
                out.push(f.clone());
            }
        }
        out
    }

    /// The walk of `folder` ended: the next one is an interval later.
    pub fn walked(&mut self, folder: &Folder, now: Instant) {
        if let Some((tier, next)) = self.folders.get_mut(folder) {
            *next = Some(now + tier.every());
        }
    }

    pub fn contains(&self, folder: &Folder) -> bool {
        self.folders.contains_key(folder)
    }
}
