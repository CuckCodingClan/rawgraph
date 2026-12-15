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
        .filter(|(dir, recursive)| path == dir.as_path() || path.parent() == Some(dir.as_path()) || (*recursive && path.starts_with(dir)))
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

/// Whether a poll walk that found `fp` is a change worth a listing, and the fingerprint to compare the next
/// walk with. The first walk of a folder is compared with the fingerprint of its last scan (`base`); while
/// the folder was not scanned yet, nothing is reported (its first scan is under way) and no baseline is kept,
/// so a file added before that scan was remembered is not lost.
pub fn walk_changed(prev: Option<&FolderFingerprint>, base: Option<&FolderFingerprint>, fp: &FolderFingerprint) -> (bool, Option<FolderFingerprint>) {
    match prev.or(base) {
        Some(before) => (before != fp, Some(fp.clone())),
        None => (false, None),
    }
}

/// What the watch threads send to the UI side.
enum Msg {
    /// An OS notification (or a watch error with the paths it concerns).
    Fs(notify::Result<notify::Event>),
    /// A poll walk ended: the folder's fingerprint, or why it could not be read.
    Walked(Folder, Result<FolderFingerprint, String>),
    /// The OS watch of a folder could not be set up.
    WatchFailed(Folder, String),
}

/// The folders whose OS watch is wanted; owned by the watch thread (watching a folder on a network share
/// that went away can block for seconds, so never on the UI thread).
type ArmList = Vec<Folder>;

/// Keeps the OS watches of `wanted` folders: adds and removes watches when the list changes, retries
/// failed ones every `REARM_AFTER`. Runs until the UI side is gone.
fn watch_thread(arm: Receiver<ArmList>, events: Sender<Msg>) {
    let handler = {
        let events = events.clone();
        move |e: notify::Result<notify::Event>| {
            let _ = events.send(Msg::Fs(e));
        }
    };
    let mut watcher = match notify::recommended_watcher(handler) {
        Ok(w) => w,
        Err(e) => {
            // No notifications at all: every folder is polled.
            let _ = events.send(Msg::WatchFailed((PathBuf::new(), false), e.to_string()));
            return;
        }
    };
    let mut wanted: ArmList = Vec::new();
    let mut armed: HashSet<Folder> = HashSet::new();
    let mut failed: HashMap<Folder, Instant> = HashMap::new();
    loop {
        match arm.recv_timeout(REARM_AFTER) {
            Ok(list) => wanted = list,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        for f in armed.iter().filter(|f| !wanted.contains(f)).cloned().collect::<Vec<_>>() {
            let _ = watcher.unwatch(&f.0);
            armed.remove(&f);
        }
        failed.retain(|f, _| wanted.contains(f));
        let now = Instant::now();
        for f in &wanted {
            if armed.contains(f) || failed.get(f).is_some_and(|t| now.duration_since(*t) < REARM_AFTER) {
                continue;
            }
            let mode = if f.1 { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
            match watcher.watch(&f.0, mode) {
                Ok(()) => {
                    armed.insert(f.clone());
                    failed.remove(f);
                }
                Err(e) => {
                    failed.insert(f.clone(), now);
                    let _ = events.send(Msg::WatchFailed(f.clone(), e.to_string()));
                }
            }
        }
    }
}

/// One poll walk of `folder` on its own thread (a slow share delays only itself).
fn spawn_walk(folder: Folder, events: Sender<Msg>) {
    let spawned = std::thread::Builder::new().name("rawgraph-folder-poll".into()).spawn(move || {
        crate::idle_preview::lower_priority();
        let fp = fingerprint_folder(&folder.0, folder.1, &rawgraph_io::is_supported).map_err(|e| e.to_string());
        let _ = events.send(Msg::Walked(folder, fp));
    });
    if let Err(e) = spawned {
        eprintln!("rawgraph: folder poll thread: {e}");
    }
}

/// OS notifications and polling for the project's folders (UI thread side; see the module documentation).
pub struct FolderWatch {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    /// To the watch thread (started with the first folder list).
    arm: Option<Sender<ArmList>>,
    project: String,
    folders: Vec<(Folder, Tier)>,
    /// The watched list last sent to the watch thread.
    armed: ArmList,
    debounce: Debounce,
    schedule: Schedule,
    /// Fingerprint of each folder's last poll walk (or of its last scan, see `walk_changed`).
    seen: HashMap<Folder, FolderFingerprint>,
    /// Folders whose watch or walk failed and that were logged (once each per project).
    logged: HashSet<Folder>,
}

impl FolderWatch {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self { tx, rx, arm: None, project: String::new(), folders: Vec::new(), armed: Vec::new(), debounce: Debounce::default(), schedule: Schedule::default(), seen: HashMap::new(), logged: HashSet::new() }
    }

    /// The folders of project `project` with their tiers (every tick; cheap when nothing changed). The OS
    /// watches follow the Source folders; another project starts over.
    pub fn set(&mut self, project: &str, folders: Vec<(Folder, Tier)>) {
        if project != self.project {
            self.project = project.to_owned();
            self.seen.clear();
            self.logged.clear();
            self.debounce = Debounce::default();
            self.schedule = Schedule::default();
        }
        if folders != self.folders {
            self.schedule.set(&folders, Instant::now());
            self.seen.retain(|f, _| folders.iter().any(|(g, _)| g == f));
            self.debounce.forget(&|f: &Folder| folders.iter().any(|(g, _)| g == f));
            self.folders = folders;
        }
        let watched: ArmList = self.folders.iter().filter(|(_, t)| t.watched()).map(|(f, _)| f.clone()).collect();
        if watched != self.armed {
            self.armed.clone_from(&watched);
            if self.arm.is_none() {
                let (arm_tx, arm_rx) = mpsc::channel();
                let events = self.tx.clone();
                if std::thread::Builder::new().name("rawgraph-folder-watch".into()).spawn(move || watch_thread(arm_rx, events)).is_ok() {
                    self.arm = Some(arm_tx);
                }
            }
            if let Some(arm) = &self.arm {
                let _ = arm.send(watched);
            }
        }
    }

    /// The folders that changed (UI timer): notifications that settled, poll walks that differ. Starts the
    /// poll walks that are due. `base` gives a folder's fingerprint from its last scan.
    pub fn changed(&mut self, now: Instant, base: &dyn Fn(&Folder) -> Option<FolderFingerprint>) -> Vec<Folder> {
        let mut out: Vec<Folder> = Vec::new();
        let watched: Vec<Folder> = self.folders.iter().filter(|(_, t)| t.watched()).map(|(f, _)| f.clone()).collect();
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Fs(Ok(event)) => {
                    if matches!(event.kind, notify::EventKind::Access(_)) {
                        continue;
                    }
                    let rescan = event.need_rescan();
                    for f in &watched {
                        if rescan || event.paths.iter().any(|p| folder_of_event(std::slice::from_ref(f), p, &rawgraph_io::is_supported).is_some()) {
                            self.debounce.event(f, now);
                        }
                    }
                }
                Msg::Fs(Err(e)) => {
                    // A watch broke (share disconnected, buffer overflow): logged once; the folder's polling
                    // covers it. No listing here, or an error repeating every moment would list in a loop.
                    for f in &watched {
                        if e.paths.is_empty() || e.paths.iter().any(|p| p.starts_with(&f.0)) {
                            self.log_once(f, &format!("watch error: {e}; polling it"));
                        }
                    }
                }
                Msg::WatchFailed(f, e) => self.log_once(&f, &format!("no change notifications ({e}); polling it")),
                Msg::Walked(f, result) => {
                    if !self.schedule.contains(&f) {
                        continue;
                    }
                    self.schedule.walked(&f, now);
                    match result {
                        Ok(fp) => {
                            let (report, keep) = walk_changed(self.seen.get(&f), base(&f).as_ref(), &fp);
                            match keep {
                                Some(fp) => {
                                    self.seen.insert(f.clone(), fp);
                                }
                                None => {
                                    self.seen.remove(&f);
                                }
                            }
                            if report && !out.contains(&f) {
                                out.push(f);
                            }
                        }
                        Err(e) => self.log_once(&f, &format!("cannot be read ({e})")),
                    }
                }
            }
        }
        for f in self.debounce.due(now) {
            if !out.contains(&f) {
                out.push(f);
            }
        }
        for f in self.schedule.due(now) {
            spawn_walk(f, self.tx.clone());
        }
        out
    }

    fn log_once(&mut self, folder: &Folder, what: &str) {
        if self.logged.insert(folder.clone()) {
            if folder.0.as_os_str().is_empty() {
                eprintln!("rawgraph: folder watching: {what}");
            } else {
                eprintln!("rawgraph: folder {}: {what}", folder.0.display());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(name: &str, recursive: bool) -> Folder {
        (PathBuf::from(name), recursive)
    }

    fn fp(n: u64) -> FolderFingerprint {
        FolderFingerprint::from_entries(vec![(PathBuf::from("a.cr3"), n, None)])
    }

    #[test]
    fn a_burst_of_events_is_reported_once_after_it_went_quiet_and_a_long_one_every_second() {
        let mut d = Debounce::default();
        let t0 = Instant::now();
        let a = f("/z/transfer/FTP", false);
        d.event(&a, t0);
        d.event(&a, t0 + Duration::from_millis(100));
        assert!(d.due(t0 + Duration::from_millis(350)).is_empty(), "only 250 ms since the last event");
        assert_eq!(d.due(t0 + Duration::from_millis(400)), std::slice::from_ref(&a), "300 ms quiet");
        assert!(d.due(t0 + Duration::from_millis(900)).is_empty(), "reported once");
        // A copy that writes all the time: reported after a second anyway.
        let t1 = t0 + Duration::from_secs(10);
        for i in 0..12 {
            d.event(&a, t1 + Duration::from_millis(i * 100));
            if i < 10 {
                assert!(d.due(t1 + Duration::from_millis(i * 100)).is_empty());
            }
        }
        assert_eq!(d.due(t1 + Duration::from_millis(1100)), [a], "at most a second late");
    }

    #[test]
    fn each_folder_is_polled_by_its_tier_and_a_slow_walk_delays_only_itself() {
        let (viewed, source, old) = (f("/z/viewed", false), f("/z/other", true), f("/y/2019", false));
        let t0 = Instant::now();
        let mut s = Schedule::default();
        s.set(&tiers(Some(viewed.clone()), vec![source.clone(), viewed.clone()], vec![old.clone(), source.clone()]), t0);
        let mut first = s.due(t0);
        first.sort();
        assert_eq!(first.len(), 3, "every folder is walked once at the start");
        assert!(s.due(t0 + Duration::from_secs(120)).is_empty(), "none again while their walks run");
        // `old` is a slow network folder: its walk takes 50 s; the others keep their pace.
        s.walked(&viewed, t0 + Duration::from_millis(100));
        s.walked(&source, t0 + Duration::from_millis(200));
        let at = |secs_ms: u64| t0 + Duration::from_millis(secs_ms);
        assert!(s.due(at(2000)).is_empty());
        assert_eq!(s.due(at(2100)), std::slice::from_ref(&viewed), "the viewed Source's folder every 2 s");
        s.walked(&viewed, at(2150));
        assert!(s.due(at(4100)).is_empty());
        assert_eq!(s.due(at(4150)), std::slice::from_ref(&viewed));
        s.walked(&viewed, at(4150));
        assert_eq!(s.due(at(5200)), std::slice::from_ref(&source), "other Sources every 5 s");
        s.walked(&source, at(5300));
        s.walked(&old, at(50_000));
        let due_old = |s: &mut Schedule, t| s.due(t).contains(&old);
        assert!(!due_old(&mut s, at(109_000)));
        assert!(due_old(&mut s, at(110_000)), "old project folders every 60 s");
        assert_eq!((Tier::Viewed.every(), Tier::Source.every(), Tier::Project.every()), (Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(60)));
    }

    #[test]
    fn viewing_another_source_makes_its_folder_due_sooner_and_dropped_folders_are_forgotten() {
        let (a, b) = (f("/a", false), f("/b", false));
        let t0 = Instant::now();
        let mut s = Schedule::default();
        s.set(&[(a.clone(), Tier::Viewed), (b.clone(), Tier::Project)], t0);
        s.due(t0);
        s.walked(&a, t0);
        s.walked(&b, t0);
        // The user selects the Source of `b`: due within 2 s, not 60.
        s.set(&[(b.clone(), Tier::Viewed), (a.clone(), Tier::Source)], t0 + Duration::from_secs(1));
        assert!(s.due(t0 + Duration::from_secs(3)).contains(&b));
        s.set(&[(b.clone(), Tier::Viewed)], t0 + Duration::from_secs(4));
        assert!(!s.contains(&a), "a folder no longer used is not polled");
        s.walked(&a, t0 + Duration::from_secs(4));
        assert!(!s.contains(&a), "a late walk result does not bring it back");
    }

    #[test]
    fn source_folders_are_watched_and_old_project_folders_only_polled() {
        let t = tiers(None, vec![f("/s", true)], vec![f("/p", false), f("/s", true)]);
        assert_eq!(t, [(f("/s", true), Tier::Source), (f("/p", false), Tier::Project)], "each folder once, most urgent tier");
        assert!(Tier::Viewed.watched() && Tier::Source.watched() && !Tier::Project.watched());
    }

    #[test]
    fn events_map_to_the_watched_folder_they_concern() {
        let folders = [f("/z/ftp", false), f("/z/shoot", true), f("/z/shoot/day2", false)];
        let supported = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cr3"));
        let of = |p: &str| folder_of_event(&folders, Path::new(p), &supported).cloned();
        assert_eq!(of("/z/ftp/IMG_1.CR3"), Some(folders[0].clone()));
        assert_eq!(of("/z/ftp/sub/IMG_1.CR3"), None, "not recursive");
        assert_eq!(of("/z/shoot/a/b/IMG_2.cr3"), Some(folders[1].clone()), "anywhere below a recursive folder");
        assert_eq!(of("/z/shoot/day2/IMG_3.cr3"), Some(folders[2].clone()), "the deepest folder");
        assert_eq!(of("/z/ftp/IMG_1.CR3.tmp"), None, "temp files and sidecars are ignored");
        assert_eq!(of("/z/shoot/new folder"), Some(folders[1].clone()), "a new subfolder may hold files");
        assert_eq!(of("/elsewhere/IMG.cr3"), None);
    }

    #[test]
    fn a_poll_walk_reports_only_a_difference_from_the_last_walk_or_scan() {
        assert_eq!(walk_changed(None, None, &fp(1)), (false, None), "never scanned: the first scan is under way");
        assert_eq!(walk_changed(None, Some(&fp(1)), &fp(1)), (false, Some(fp(1))), "as scanned");
        assert_eq!(walk_changed(None, Some(&fp(1)), &fp(2)), (true, Some(fp(2))), "a file changed since the scan");
        assert_eq!(walk_changed(Some(&fp(2)), Some(&fp(1)), &fp(2)), (false, Some(fp(2))), "reported once, not every walk");
        assert_eq!(walk_changed(Some(&fp(2)), Some(&fp(1)), &fp(3)), (true, Some(fp(3))));
    }

    #[test]
    fn a_new_file_is_reported_by_the_watch_or_the_poll_within_seconds() {
        // Real threads: on this machine the OS notification usually reports it; the 2 s poll covers a share
        // that drops events. Either way well within the poll interval.
        let dir = tempfile::tempdir().expect("temp dir");
        let folder: Folder = (dir.path().to_owned(), false);
        let base = fingerprint_folder(dir.path(), false, &rawgraph_io::is_supported).expect("fingerprint");
        let mut w = FolderWatch::new();
        w.set("p", vec![(folder.clone(), Tier::Viewed)]);
        let start = Instant::now();
        let mut written = false;
        let mut seen = false;
        while start.elapsed() < Duration::from_secs(8) {
            let changed = w.changed(Instant::now(), &|_: &Folder| Some(base.clone()));
            if written && changed.contains(&folder) {
                seen = true;
                break;
            }
            if !written && start.elapsed() > Duration::from_millis(300) {
                std::fs::write(dir.path().join("IMG_0001.jpg"), b"new picture").expect("copy");
                written = true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(seen, "the folder was reported");
        assert!(start.elapsed() < Duration::from_secs(5), "within the poll interval plus a walk ({:?})", start.elapsed());
    }
}
