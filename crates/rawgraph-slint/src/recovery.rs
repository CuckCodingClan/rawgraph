//! Crash recovery (port of the egui `autosave.rs` and `recovery_guard.rs`) and the "Unfinished save" hint.
//!
//! While a project has unsaved changes a recovery copy is written to `<data dir>/recovery` in the background
//! (every 60 s, never on the UI thread). Every running session keeps a lock file there (a heartbeat plus the
//! recovery files it owns), so a second running instance is not mistaken for a crashed one. At the next start
//! the files that no live session owns are offered in a window: Recover adds a copy to the project library as
//! "<name> (recovered)" (the saved project is not touched), Discard deletes the copy after a second click. A
//! clean save or quit removes the session's own copies. The folder and the file formats are the egui app's, so
//! a crash of either program is offered by the other.
//!
//! "Unfinished save": importing a project package that has the journal of an interrupted save beside it (a
//! network drive or sync folder, where another computer may be writing) asks before the file is rolled back.
//!
//! The scheduler, the lock and orphan rules and the naming are pure and tested below; the glue at the end
//! drives `RecoveryUi` and `UnfinishedUi` (ui/library_dialogs.slint).

use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rawgraph_project::library::Library;
use rawgraph_project::{discard_recovery, list_recoveries, load_recovery, Project, ProjectError, RecoveryInfo};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::clock::{local_stamp, now_unix_ms};
use crate::{MainWindow, RecoveryRow, RecoveryUi, Shared, UnfinishedUi};

// ------------------------------------------------------------------ when to write a copy

/// A recovery copy is written at most this often while there are unsaved changes.
pub const INTERVAL: Duration = Duration::from_secs(60);
/// After the window lost focus, a copy is written this long after the last edit.
pub const FOCUS_DELAY: Duration = Duration::from_secs(2);

/// What the scheduler needs to know at each tick.
#[derive(Clone, Copy, Debug)]
pub struct Tick {
    pub now: Instant,
    /// The project has unsaved changes.
    pub dirty: bool,
    /// Changes whenever the document changes (never repeats while dirty).
    pub token: u64,
    pub focused: bool,
}

#[derive(Debug)]
pub struct Scheduler {
    interval: Duration,
    dirty_since: Option<Instant>,
    seen_token: Option<u64>,
    last_edit: Option<Instant>,
    /// Token of the newest successfully written copy.
    written_token: Option<u64>,
    last_write: Option<Instant>,
    focus_lost_at: Option<Instant>,
    in_flight: Option<u64>,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::with_interval(INTERVAL)
    }
}

impl Scheduler {
    pub fn with_interval(interval: Duration) -> Self {
        Self { interval, dirty_since: None, seen_token: None, last_edit: None, written_token: None, last_write: None, focus_lost_at: None, in_flight: None }
    }

    /// True when a recovery copy should be written now.
    pub fn due(&mut self, t: Tick) -> bool {
        if !t.dirty {
            // Saved or unchanged: forget everything, nothing to protect.
            *self = Self { in_flight: self.in_flight, ..Self::with_interval(self.interval) };
            return false;
        }
        if self.dirty_since.is_none() {
            self.dirty_since = Some(t.now);
        }
        if self.seen_token != Some(t.token) {
            self.seen_token = Some(t.token);
            self.last_edit = Some(t.now);
        }
        if t.focused {
            self.focus_lost_at = None;
        } else if self.focus_lost_at.is_none() {
            self.focus_lost_at = Some(t.now);
        }
        if self.in_flight.is_some() || self.written_token == Some(t.token) {
            return false;
        }
        let base = self.last_write.or(self.dirty_since).unwrap_or(t.now);
        if t.now.saturating_duration_since(base) >= self.interval {
            return true;
        }
        if let (Some(lost), Some(edit)) = (self.focus_lost_at, self.last_edit) {
            let due_at = lost.max(edit + FOCUS_DELAY);
            if t.now >= due_at {
                return true;
            }
        }
        false
    }

    /// A write was started for the document state `token`.
    pub fn started(&mut self, token: u64) {
        self.in_flight = Some(token);
    }

    /// The write finished. A failure is retried after the normal interval.
    pub fn finished(&mut self, now: Instant, ok: bool) {
        if let (Some(token), true) = (self.in_flight.take(), ok) {
            self.written_token = Some(token);
        }
        self.last_write = Some(now);
    }
}

/// Result of one background write.
pub struct WriteResult {
    pub file: Result<PathBuf, String>,
}

/// One recovery write on its own thread (never on the UI thread).
pub struct WriteJob {
    rx: Receiver<WriteResult>,
}

impl WriteJob {
    pub fn start(project: Project, dir: PathBuf, project_path: Option<PathBuf>, session_key: String) -> Self {
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new().name("rawgraph-autosave".into()).spawn(move || {
            let file = project.save_recovery(&dir, project_path.as_deref(), &session_key).map_err(|e| e.to_string());
            let _ = tx.send(WriteResult { file });
        });
        if spawned.is_err() {
            // The receiver sees a closed channel and reports it as a failed write.
        }
        Self { rx }
    }

    /// Waits up to `limit` for the thread (used when the program closes).
    pub fn wait(&self, limit: Duration) -> Option<WriteResult> {
        let started = Instant::now();
        loop {
            if let Some(r) = self.poll() {
                return Some(r);
            }
            if started.elapsed() >= limit {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// `Some` once the thread is done; a thread that died gives an error result.
    pub fn poll(&self) -> Option<WriteResult> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(WriteResult { file: Err("the autosave thread stopped".to_owned()) }),
        }
    }
}

/// The recovery files this session wrote (so a clean save or quit can remove exactly those).
#[derive(Debug, Default)]
pub struct OwnFiles {
    files: BTreeSet<PathBuf>,
}

impl OwnFiles {
    pub fn add(&mut self, f: PathBuf) {
        self.files.insert(f);
    }

    pub fn list(&self) -> Vec<PathBuf> {
        self.files.iter().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Removes this session's recovery files; returns how many were deleted.
    pub fn discard_all(&mut self) -> usize {
        let mut n = 0;
        for f in std::mem::take(&mut self.files) {
            if discard_recovery(&f).is_ok() {
                n += 1;
            }
        }
        n
    }
}

/// The file `Project::save_recovery` will use for `project_path` (the project crate's naming), known before the
/// write starts so the session lock can name it first. A test compares it with a real write.
pub fn expected_recovery_file(dir: &Path, project_path: &Path) -> PathBuf {
    rawgraph_project::recovery_file_for(dir, project_path)
}

/// Moves an unhandled crash copy out of the way of the file this session is about to write for the same
/// project (the name only depends on the project path). The copy stays in the list under its new name.
pub fn set_aside(info: &RecoveryInfo) -> std::io::Result<PathBuf> {
    let stem = info.file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let target = info.file.with_file_name(format!("{stem}-kept{}.rgrecovery", info.saved_unix_ms));
    if target.exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "the kept copy exists already"));
    }
    std::fs::rename(&info.file, &target)?;
    Ok(target)
}

// ------------------------------------------------------------------ naming

/// Where recovery copies of library projects are keyed: a path that never exists on disk, unique per project and
/// per running session (two programs with the same project never share a file), whose file stem is the project
/// name (the recovery list shows it as the title). Files from before the session folder are still listed.
pub fn recovery_ref(dir: &Path, uuid: &str, session: &str, name: &str) -> PathBuf {
    let session: String = session.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    let safe: String = name.chars().map(|c| if matches!(c, '/' | '\\') { '_' } else { c }).collect();
    let safe = if safe.trim().is_empty() { "Project".to_owned() } else { safe };
    dir.join("projects").join(uuid).join(session).join(format!("{safe}.rawgraph"))
}

/// "job" for `D:\x\job.rawgraph`, "Unsaved project" without a path.
pub fn recovery_title(info: &RecoveryInfo) -> String {
    info.project_path.as_ref().and_then(|p| p.file_stem()).map_or_else(|| "Unsaved project".to_owned(), |s| s.to_string_lossy().into_owned())
}

/// The third part of a list row: the project library, a project file or "never saved".
pub fn recovery_place(info: &RecoveryInfo, dir: &Path) -> String {
    match &info.project_path {
        None => "never saved".to_owned(),
        Some(p) if p.starts_with(dir.join("projects")) => "project library".to_owned(),
        Some(p) => p.display().to_string(),
    }
}

/// "2026-11-15 14:05:12   |   3 images   |   project library".
pub fn recovery_detail(info: &RecoveryInfo, dir: &Path) -> String {
    format!("{}   |   {} image{}   |   {}", local_stamp(info.saved_unix_ms), info.image_count, if info.image_count == 1 { "" } else { "s" }, recovery_place(info, dir))
}

/// The name a recovered copy gets in the library.
pub fn recovered_name(info: &RecoveryInfo) -> String {
    format!("{} (recovered)", recovery_title(info))
}

// ------------------------------------------------------------------ which files belong to a crash

const LOCK_PREFIX: &str = "session-";
const LOCK_EXT: &str = "lock";
const HEARTBEAT_EVERY: Duration = Duration::from_secs(5);
/// A heartbeat older than this means the session is gone (when its process cannot be asked).
pub const FRESH_MS: i64 = 20_000;

fn lock_file_name(key: &str) -> String {
    let safe: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    format!("{LOCK_PREFIX}{safe}.{LOCK_EXT}")
}

fn is_lock_name(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == LOCK_EXT) && path.file_name().is_some_and(|n| n.to_string_lossy().starts_with(LOCK_PREFIX))
}

/// What a lock file says.
#[derive(Clone, Debug, PartialEq)]
pub struct LockInfo {
    pub path: PathBuf,
    pub pid: u32,
    pub heartbeat_ms: i64,
    pub exe: String,
    /// File names (no folders) of the recovery files the session owns.
    pub files: Vec<String>,
}

pub fn read_lock(path: &Path) -> Option<LockInfo> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let pid = lines.next()?.trim().parse().ok()?;
    let heartbeat_ms = lines.next()?.trim().parse().ok()?;
    let exe = lines.next()?.trim().to_owned();
    let files = lines.map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect();
    Some(LockInfo { path: path.to_path_buf(), pid, heartbeat_ms, exe, files })
}

fn lock_text(pid: u32, now_ms: i64, exe: &str, files: &[String]) -> String {
    let mut t = format!("{pid}\n{now_ms}\n{exe}\n");
    for f in files {
        t.push_str(f);
        t.push('\n');
    }
    t
}

fn write_lock(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("lock.tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    drop(f);
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

pub fn exe_name() -> String {
    std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default()
}

/// What the lock file says and whether it may still be written. The file is only ever written (or removed)
/// while this mutex is held: the heartbeat thread and the UI thread share one temporary file name.
struct LockState {
    files: Vec<String>,
    stopped: bool,
}

/// This session's lock: written at once and refreshed by a heartbeat thread.
pub struct SessionLock {
    path: PathBuf,
    state: Arc<Mutex<LockState>>,
    pid: u32,
    exe: String,
}

fn guard(m: &Mutex<LockState>) -> std::sync::MutexGuard<'_, LockState> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SessionLock {
    pub fn create(dir: &Path, key: &str) -> Result<Self, String> {
        Self::create_with(dir, key, HEARTBEAT_EVERY)
    }

    pub fn create_with(dir: &Path, key: &str, every: Duration) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(lock_file_name(key));
        let (pid, exe) = (std::process::id(), exe_name());
        write_lock(&path, &lock_text(pid, now_unix_ms(), &exe, &[])).map_err(|e| format!("{}: {e}", path.display()))?;
        let lock = Self { path: path.clone(), state: Arc::new(Mutex::new(LockState { files: Vec::new(), stopped: false })), pid, exe: exe.clone() };
        let state = lock.state.clone();
        let spawned = std::thread::Builder::new().name("rawgraph-heartbeat".into()).spawn(move || {
            let step = Duration::from_millis(100).min(every);
            let mut waited = Duration::ZERO;
            loop {
                std::thread::sleep(step);
                waited += step;
                let g = guard(&state);
                if g.stopped {
                    break;
                }
                if waited >= every {
                    waited = Duration::ZERO;
                    let _ = write_lock(&path, &lock_text(pid, now_unix_ms(), &exe, &g.files));
                }
            }
        });
        if spawned.is_err() {
            // Without a heartbeat the process check still tells a live session from a crashed one.
        }
        Ok(lock)
    }

    /// The recovery files this session owns right now (file names). Nothing is written once the lock is released.
    pub fn set_files(&self, files: &[PathBuf]) -> std::io::Result<()> {
        let names: Vec<String> = files.iter().filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
        let mut g = guard(&self.state);
        g.files = names;
        if g.stopped {
            return Ok(());
        }
        write_lock(&self.path, &lock_text(self.pid, now_unix_ms(), &self.exe, &g.files))
    }

    pub fn file_name(&self) -> Option<String> {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned())
    }

    /// Clean shutdown: stops the heartbeat and removes the lock.
    pub fn release(&self) {
        let mut g = guard(&self.state);
        g.stopped = true;
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        guard(&self.state).stopped = true;
    }
}

/// Asks the operating system whether a process with this id and program name exists. `None` when that cannot
/// be found out.
pub fn process_alive(pid: u32, exe: &str) -> Option<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]).creation_flags(0x0800_0000).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
        let wanted_pid = format!("\"{pid}\"");
        let exe = exe.to_lowercase();
        // tasklist shortens long image names, so the listed name may be a prefix of ours.
        Some(text.lines().any(|l| {
            let name = l.trim_start_matches('"').split('"').next().unwrap_or("");
            l.contains(&wanted_pid) && (exe.is_empty() || (!name.is_empty() && exe.starts_with(name)))
        }))
    }
    #[cfg(target_os = "linux")]
    {
        linux_process_alive(pid, exe)
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        unix_ps_alive(pid, exe)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (pid, exe);
        None
    }
}

/// Linux: the pid must exist, must not be a zombie, and its program name must be ours. A pid that exists but
/// belongs to another program (pid reuse after a crash) is "not running", like on Windows.
#[cfg(target_os = "linux")]
fn linux_process_alive(pid: u32, exe: &str) -> Option<bool> {
    let dir = PathBuf::from(format!("/proc/{pid}"));
    if !dir.exists() {
        return Some(false);
    }
    // /proc/<pid>/stat: "pid (comm) S ..."; the state follows the last ')' (comm may contain anything).
    if let Ok(stat) = std::fs::read_to_string(dir.join("stat")) {
        let state = stat.rsplit_once(')').and_then(|(_, rest)| rest.trim_start().chars().next());
        if matches!(state, Some('Z' | 'X')) {
            return Some(false);
        }
    }
    if exe.is_empty() {
        return Some(true);
    }
    if let Ok(target) = std::fs::read_link(dir.join("exe")) {
        let full = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let full = full.strip_suffix(" (deleted)").unwrap_or(&full);
        return Some(full == exe);
    }
    if let Ok(comm) = std::fs::read_to_string(dir.join("comm")) {
        let comm = comm.trim_end_matches(&['\n', '\r'][..]);
        return Some(!comm.is_empty() && exe.starts_with(comm));
    }
    None
}

/// Other Unix systems (macOS, BSD) have no /proc: ask `ps` for the program of the pid. If `ps` cannot be run
/// the answer is `None`, so the heartbeat decides (a live session is not discarded).
#[cfg(all(unix, not(target_os = "linux")))]
fn unix_ps_alive(pid: u32, exe: &str) -> Option<bool> {
    let out = std::process::Command::new("ps").args(["-p", &pid.to_string(), "-o", "comm="]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let comm = text.trim();
    if comm.is_empty() {
        // `ps` exits non-zero and prints nothing for an unknown pid.
        return if out.status.success() { None } else { Some(false) };
    }
    if exe.is_empty() {
        return Some(true);
    }
    let name = Path::new(comm).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Some(!name.is_empty() && (exe.starts_with(&name) || name.starts_with(exe)))
}

/// Whether the session behind a lock is still running. The process check wins when it is possible; otherwise
/// the heartbeat decides.
pub fn is_live(info: &LockInfo, now_ms: i64, alive: &dyn Fn(u32, &str) -> Option<bool>) -> bool {
    let fresh = now_ms.saturating_sub(info.heartbeat_ms) <= FRESH_MS;
    match alive(info.pid, &info.exe) {
        Some(true) => true,
        Some(false) => false,
        None => fresh,
    }
}

/// Recovery files nobody owns, plus the lock files of dead sessions.
#[derive(Debug, Default)]
pub struct Orphans {
    pub recoveries: Vec<RecoveryInfo>,
    pub stale_locks: Vec<PathBuf>,
}

pub fn scan_orphans(dir: &Path, own_lock_name: &str, now_ms: i64, alive: &dyn Fn(u32, &str) -> Option<bool>) -> Orphans {
    let mut owned: HashSet<String> = HashSet::new();
    let mut stale = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if !is_lock_name(&path) {
                continue;
            }
            let is_own = path.file_name().is_some_and(|n| n.to_string_lossy() == own_lock_name);
            match read_lock(&path) {
                Some(info) if is_own || is_live(&info, now_ms, alive) => owned.extend(info.files),
                _ if is_own => {}
                _ => stale.push(path),
            }
        }
    }
    let recoveries = list_recoveries(dir).into_iter().filter(|r| r.file.file_name().is_none_or(|n| !owned.contains(n.to_string_lossy().as_ref()))).collect();
    Orphans { recoveries, stale_locks: stale }
}

/// Removes lock files of dead sessions (only files named like locks).
pub fn remove_locks(paths: &[PathBuf]) {
    for p in paths {
        if is_lock_name(p) {
            let _ = std::fs::remove_file(p);
        }
    }
}

// ------------------------------------------------------------------ recovering

/// Why a recovery or an import did not happen.
#[derive(Debug, PartialEq)]
pub enum RecoverError {
    /// The journal of an interrupted save lies beside this project file.
    Unfinished(PathBuf),
    Other(String),
}

/// The file of an "unfinished save" error, if that is what it is.
pub fn unfinished_of(e: &ProjectError) -> Option<&Path> {
    match e {
        ProjectError::UnfinishedSave(f) => Some(f),
        _ => None,
    }
}

/// Adds the project of a recovery file to the library as "<name> (recovered)". Returns (id, name). The recovery
/// file stays; the caller discards it once the copy is safe.
pub fn recover_into(lib: &mut Library, file: &Path) -> Result<(String, String), RecoverError> {
    let (project, info) = load_recovery(file).map_err(|e| match unfinished_of(&e) {
        Some(f) => RecoverError::Unfinished(f.to_path_buf()),
        None => RecoverError::Other(format!("Cannot recover {}: {e}", file.display())),
    })?;
    let name = recovered_name(&info);
    let copy = lib.create_from(&name, project).map_err(|e| RecoverError::Other(format!("Cannot recover {}: {e}", file.display())))?;
    Ok((copy.uuid().to_owned(), name))
}

/// Asks again, right before a copy is recovered or discarded, whether it is still an orphan of the list: the
/// list is from the start of the program, and another program may own the same file since (the name only
/// depends on the project path) or have rewritten it.
pub fn still_orphan(dir: &Path, own_lock: &str, now_ms: i64, alive: &dyn Fn(u32, &str) -> Option<bool>, info: &RecoveryInfo) -> Result<RecoveryInfo, String> {
    match scan_orphans(dir, own_lock, now_ms, alive).recoveries.into_iter().find(|r| r.file == info.file) {
        Some(r) if r.saved_unix_ms == info.saved_unix_ms => Ok(r),
        Some(_) => Err("This recovery copy was changed by another program after the list was made. Nothing was touched.".to_owned()),
        None => Err("This recovery copy now belongs to a running session or is gone. Nothing was touched.".to_owned()),
    }
}

/// One step of the recovery window, run on a worker thread (it loads and writes whole projects).
#[derive(Clone, Debug)]
pub enum Task {
    Recover(RecoveryInfo),
    Discard(RecoveryInfo),
    /// Import a project package (the retry after an unfinished save was rolled back).
    Import(PathBuf),
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Recovered { id: String, name: String, discarded: Result<(), String> },
    Discarded(Result<(), String>),
    Imported { id: String, name: String },
    /// An interrupted save lies beside the file: ask before it is rolled back.
    Unfinished { file: PathBuf, retry: Retry },
    /// The copy is not ours to touch any more.
    Refused(String),
    Failed(String),
}

pub struct Done {
    /// The recovery file the step was about (to remove it from the list).
    pub file: Option<PathBuf>,
    pub outcome: Outcome,
}

pub fn run_task(task: &Task, lib_path: &Path, dir: &Path, own_lock: &str, now_ms: i64, alive: &dyn Fn(u32, &str) -> Option<bool>) -> Done {
    match task {
        Task::Discard(info) => {
            let outcome = match still_orphan(dir, own_lock, now_ms, alive, info) {
                Ok(_) => Outcome::Discarded(discard_recovery(&info.file).map_err(|e| e.to_string())),
                Err(m) => Outcome::Refused(m),
            };
            Done { file: Some(info.file.clone()), outcome }
        }
        Task::Recover(info) => {
            let outcome = (|| {
                if let Err(m) = still_orphan(dir, own_lock, now_ms, alive, info) {
                    return Outcome::Refused(m);
                }
                let mut lib = match Library::open(lib_path) {
                    Ok(l) => l,
                    Err(e) => return Outcome::Failed(format!("Cannot open the project library: {e}")),
                };
                match recover_into(&mut lib, &info.file) {
                    // The copy is in the library now, so the recovery file goes at once: a second click or a
                    // failure to open the copy cannot make a duplicate.
                    Ok((id, name)) => Outcome::Recovered { id, name, discarded: discard_recovery(&info.file).map_err(|e| e.to_string()) },
                    Err(RecoverError::Unfinished(file)) => Outcome::Unfinished { file, retry: Retry::Recovery(info.clone()) },
                    Err(RecoverError::Other(m)) => Outcome::Failed(m),
                }
            })();
            Done { file: Some(info.file.clone()), outcome }
        }
        Task::Import(package) => {
            let outcome = (|| {
                let mut lib = match Library::open(lib_path) {
                    Ok(l) => l,
                    Err(e) => return Outcome::Failed(format!("Cannot open the project library: {e}")),
                };
                match crate::projects::import_from(&mut lib, package) {
                    Ok((id, name)) => Outcome::Imported { id, name },
                    Err(m) => match unfinished_for(package) {
                        Some(file) => Outcome::Unfinished { file, retry: Retry::Import(package.clone()) },
                        None => Outcome::Failed(m),
                    },
                }
            })();
            Done { file: None, outcome }
        }
    }
}

/// The package whose load fails because of an interrupted save, if that is the reason.
fn unfinished_for(file: &Path) -> Option<PathBuf> {
    Project::load(file).err().and_then(|e| unfinished_of(&e).map(Path::to_path_buf))
}

// ------------------------------------------------------------------ unfinished save

/// What to do again once an interrupted save has been rolled back.
#[derive(Clone, Debug, PartialEq)]
pub enum Retry {
    /// Importing this project package into the library.
    Import(PathBuf),
    /// Recovering this recovery copy.
    Recovery(RecoveryInfo),
}

/// The project package whose import found an unfinished save (set by the import thread, taken by the UI).
static IMPORT_UNFINISHED: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Called by the import job after a failed import of `file`: remembers the file when the failure is an
/// unfinished save, so the window can offer the rollback.
pub fn note_import_failure(file: &Path) {
    if let (Some(f), Ok(mut slot)) = (unfinished_for(file), IMPORT_UNFINISHED.lock()) {
        *slot = Some(f);
    }
}

/// The project package of a failed import that has an unfinished save beside it (once).
pub fn take_import_unfinished() -> Option<PathBuf> {
    IMPORT_UNFINISHED.lock().ok().and_then(|mut s| s.take())
}

// ------------------------------------------------------------------ glue (UI thread)

/// Everything one running program needs for its recovery copies.
struct Session {
    dir: PathBuf,
    lib_path: PathBuf,
    key: String,
    lock: Option<SessionLock>,
    own: OwnFiles,
    sched: Scheduler,
    job: Option<WriteJob>,
}

impl Session {
    fn publish_files(&self) {
        if let Some(l) = &self.lock {
            if let Err(e) = l.set_files(&self.own.list()) {
                eprintln!("recovery lock: {e}");
            }
        }
    }

    fn own_lock(&self) -> String {
        self.lock.as_ref().and_then(SessionLock::file_name).unwrap_or_default()
    }
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    /// The start-up scan for orphans, until its answer is read.
    scan: Option<Receiver<Orphans>>,
    items: Vec<RecoveryInfo>,
    unfinished: Option<(PathBuf, Retry)>,
    /// The one running step of the window (recover, discard, import retry) and its answer, kept until the
    /// context is free to show it.
    work: Option<Receiver<Done>>,
    done: Option<Done>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn push_items(ui: &MainWindow, dir: &Path) {
    let items: Vec<RecoveryRow> = STATE.with(|s| s.borrow().items.iter().map(|i| RecoveryRow { title: recovery_title(i).into(), detail: recovery_detail(i, dir).into() }).collect());
    let g = ui.global::<RecoveryUi>();
    g.set_confirm(-1);
    let empty = items.is_empty();
    g.set_items(ModelRc::new(VecModel::from(items)));
    if empty {
        g.set_open(false);
    }
}

fn recovery_dir() -> Option<PathBuf> {
    STATE.with(|s| s.borrow().session.as_ref().map(|x| x.dir.clone()))
}

/// Menu: Recover unsaved projects... shows the window again (after "Later").
pub fn reopen(ui: &MainWindow) {
    let Some(dir) = recovery_dir() else { return ui.set_status("Recovery copies are not available".into()) };
    if STATE.with(|s| s.borrow().items.is_empty()) {
        return ui.set_status("No recovery copies are waiting".into());
    }
    push_items(ui, &dir);
    ui.global::<RecoveryUi>().set_open(true);
}

/// Opens the "Unfinished save" window for `file`.
pub fn ask_unfinished(ui: &MainWindow, file: PathBuf, retry: Retry) {
    let g = ui.global::<UnfinishedUi>();
    g.set_file(file.display().to_string().into());
    g.set_error("".into());
    g.set_open(true);
    STATE.with(|s| s.borrow_mut().unfinished = Some((file, retry)));
}

fn step_running() -> bool {
    STATE.with(|s| {
        let s = s.borrow();
        s.work.is_some() || s.done.is_some()
    })
}

/// Starts one step on a worker thread. False (with a message) when another step is still running.
fn spawn_task(ui: &MainWindow, task: Task, text: &str) -> bool {
    if step_running() {
        ui.set_status("Another recovery step is still running".into());
        return false;
    }
    let Some((lib_path, dir, own_lock)) = STATE.with(|s| s.borrow().session.as_ref().map(|x| (x.lib_path.clone(), x.dir.clone(), x.own_lock()))) else { return false };
    let (tx, rx) = channel();
    let spawned = std::thread::Builder::new().name("rawgraph-recovery-step".into()).spawn(move || {
        let _ = tx.send(run_task(&task, &lib_path, &dir, &own_lock, now_unix_ms(), &process_alive));
    });
    if spawned.is_err() {
        ui.set_status("Cannot start the background step".into());
        return false;
    }
    STATE.with(|s| s.borrow_mut().work = Some(rx));
    ui.set_status(text.into());
    true
}

/// Recover: the open project's own edits are written first, then the copy is loaded and added to the library
/// on a worker; `tick` opens the result.
fn start_recover(ui: &MainWindow, ctx: &Shared, info: RecoveryInfo) -> bool {
    if step_running() {
        ui.set_status("Another recovery step is still running".into());
        return false;
    }
    let Ok(mut c) = ctx.try_borrow_mut() else {
        ui.set_status("Busy - try again in a moment".into());
        return false;
    };
    if let Err(e) = c.app.flush() {
        ui.set_status(e.into());
        return false;
    }
    drop(c);
    spawn_task(ui, Task::Recover(info), "Recovering...")
}

fn recover_item(ui: &MainWindow, ctx: &Shared, index: usize) {
    if let Some(info) = STATE.with(|s| s.borrow().items.get(index).cloned()) {
        start_recover(ui, ctx, info);
    }
}

fn discard_item(ui: &MainWindow, index: usize) {
    if let Some(info) = STATE.with(|s| s.borrow().items.get(index).cloned()) {
        spawn_task(ui, Task::Discard(info), "Discarding...");
    }
}

/// Shows the answer of a finished step (UI thread, context free).
fn finish(ui: &MainWindow, c: &mut crate::Ctx, dir: &Path, done: Done) {
    let forget = |file: &Option<PathBuf>| {
        if let Some(f) = file {
            STATE.with(|s| s.borrow_mut().items.retain(|i| &i.file != f));
            push_items(ui, dir);
        }
    };
    match done.outcome {
        Outcome::Recovered { id, name, discarded } => {
            forget(&done.file);
            let tail = match discarded {
                Ok(()) => String::new(),
                Err(e) => format!("; the recovery copy could not be removed: {e}"),
            };
            if let Err(e) = c.app.open(&id, &name) {
                return crate::graph_glue::say(ui, c, format!("Recovered \"{name}\" into the library, but cannot open it: {e}{tail}"));
            }
            crate::show_project(ui, c);
            crate::projects::refresh(ui, c);
            crate::graph_glue::say(ui, c, format!("Recovered \"{name}\" as a project of the library{tail}"));
        }
        Outcome::Discarded(r) => {
            forget(&done.file);
            let text = match r {
                Ok(()) => "Discarded the recovery copy".to_owned(),
                Err(e) => format!("Cannot discard it: {e}"),
            };
            crate::graph_glue::say(ui, c, text);
        }
        Outcome::Imported { id: _, name } => {
            crate::projects::refresh(ui, c);
            crate::graph_glue::say(ui, c, format!("Imported {name} into the library"));
        }
        Outcome::Unfinished { file, retry } => ask_unfinished(ui, file, retry),
        Outcome::Refused(m) => {
            forget(&done.file);
            crate::graph_glue::say(ui, c, m);
        }
        Outcome::Failed(m) => crate::graph_glue::say(ui, c, m),
    }
}

fn unfinished_recover(ui: &MainWindow, ctx: &Shared) {
    let Some((file, retry)) = STATE.with(|s| s.borrow().unfinished.clone()) else { return };
    let g = ui.global::<UnfinishedUi>();
    // The retry needs the one worker: if it is busy the window stays open and nothing is rolled back yet.
    if step_running() {
        g.set_error("Another step is still running. Try again in a moment.".into());
        return;
    }
    if let Err(e) = Project::recover_unfinished_save(&file) {
        g.set_error(e.to_string().into());
        return;
    }
    STATE.with(|s| s.borrow_mut().unfinished = None);
    g.set_open(false);
    if let Ok(mut c) = ctx.try_borrow_mut() {
        crate::graph_glue::say(ui, &mut c, format!("Recovered an interrupted save of {}", file.display()));
    }
    match retry {
        Retry::Import(package) => {
            spawn_task(ui, Task::Import(package), "Importing...");
        }
        Retry::Recovery(info) => {
            start_recover(ui, ctx, info);
        }
    }
}

/// Whether this program's window has the keyboard focus (falls back to "not minimised").
fn window_focused(ui: &MainWindow) -> bool {
    use slint::winit_030::WinitWindowAccessor;
    ui.window().with_winit_window(|w| w.has_focus()).unwrap_or_else(|| !ui.window().is_minimized())
}

/// What `tick` needs to start one write.
struct WriteStart {
    dir: PathBuf,
    key: String,
    reference: PathBuf,
    token: u64,
}

/// Starts the write: first the session lock learns the file's name (so a crash during the write still
/// protects the file from a second program), then the thread runs.
fn begin_write(ui: &MainWindow, c: &crate::Ctx, w: &WriteStart) {
    let Some(project) = c.app.project.as_ref() else { return };
    let expected = expected_recovery_file(&w.dir, &w.reference);
    let fail = |text: &str| {
        STATE.with(|s| {
            if let Some(session) = s.borrow_mut().session.as_mut() {
                session.sched.started(w.token);
                session.sched.finished(Instant::now(), false);
            }
        });
        eprintln!("recovery copy: {text}");
    };
    if STATE.with(|s| s.borrow().session.as_ref().is_none_or(|x| x.lock.is_none())) {
        // Without a lock a second program would take the copies for a crash's: write none.
        return fail("no session lock");
    }
    // A crash copy of this very project that was not handled yet is never overwritten (nor discarded later).
    let clash = STATE.with(|s| s.borrow().items.iter().find(|i| i.file == expected).cloned());
    if let Some(info) = clash {
        match set_aside(&info) {
            Ok(moved) => {
                STATE.with(|s| {
                    for i in &mut s.borrow_mut().items {
                        if i.file == info.file {
                            i.file.clone_from(&moved);
                        }
                    }
                });
                push_items(ui, &w.dir);
            }
            Err(e) => {
                ui.set_status(format!("A recovery copy of an earlier crash is waiting (File > Recover unsaved projects). No new copy is written: {e}").into());
                return fail("the earlier copy could not be moved");
            }
        }
    }
    STATE.with(|s| {
        if let Some(session) = s.borrow_mut().session.as_mut() {
            session.own.add(expected);
            session.publish_files();
            session.job = Some(WriteJob::start(project.clone(), w.dir.clone(), Some(w.reference.clone()), w.key.clone()));
            session.sched.started(w.token);
        }
    });
}

/// Reads the answers of the start-up scan and of the window's step, writes the copies that are due, and
/// removes the session's own copies once the project is saved (500 ms timer).
fn tick(ui: &MainWindow, ctx: &Shared) {
    // The start-up scan.
    let scanned = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let rx = s.scan.as_ref()?;
        match rx.try_recv() {
            Ok(o) => {
                s.scan = None;
                Some(Some(o))
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                s.scan = None;
                Some(None)
            }
        }
    });
    if let Some(Some(orphans)) = scanned {
        remove_locks(&orphans.stale_locks);
        if !orphans.recoveries.is_empty() {
            STATE.with(|s| s.borrow_mut().items = orphans.recoveries);
            if let Some(dir) = recovery_dir() {
                push_items(ui, &dir);
                ui.global::<RecoveryUi>().set_open(true);
            }
        }
    }
    // The answer of the running step: kept until the context is free.
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let answer = match s.work.as_ref().map(Receiver::try_recv) {
            Some(Ok(d)) => Some(d),
            Some(Err(TryRecvError::Disconnected)) => Some(Done { file: None, outcome: Outcome::Failed("The recovery step stopped unexpectedly".to_owned()) }),
            _ => None,
        };
        if let Some(d) = answer {
            s.work = None;
            s.done = Some(d);
        }
    });
    if STATE.with(|s| s.borrow().done.is_some()) {
        if let (Ok(mut c), Some(dir)) = (ctx.try_borrow_mut(), recovery_dir()) {
            if let Some(done) = STATE.with(|s| s.borrow_mut().done.take()) {
                finish(ui, &mut c, &dir, done);
            }
        }
    }
    // Copies of unsaved work.
    let Ok(c) = ctx.try_borrow() else { return };
    let (dirty, token) = (c.app.dirty, c.app.token);
    let focused = window_focused(ui);
    let start = STATE.with(|s| {
        let mut s = s.borrow_mut();
        // No write while the start-up scan still looks at the folder or a window step (recover/discard) runs.
        let hold = s.scan.is_some() || s.work.is_some() || s.done.is_some();
        let session = s.session.as_mut()?;
        if let Some(job) = &session.job {
            if let Some(result) = job.poll() {
                session.job = None;
                match result.file {
                    Ok(file) => {
                        session.own.add(file);
                        session.publish_files();
                        session.sched.finished(Instant::now(), true);
                    }
                    Err(e) => {
                        eprintln!("recovery copy: {e}");
                        session.sched.finished(Instant::now(), false);
                    }
                }
            }
        }
        let due = session.sched.due(Tick { now: Instant::now(), dirty, token, focused });
        // Saved: the copies of this session are not needed any more.
        if !dirty && session.job.is_none() && !session.own.is_empty() {
            session.own.discard_all();
            session.publish_files();
        }
        if !(due && session.job.is_none()) || hold {
            return None;
        }
        let p = c.app.project.as_ref()?;
        Some(WriteStart { dir: session.dir.clone(), key: session.key.clone(), reference: recovery_ref(&session.dir, p.uuid(), &session.key, &c.app.name), token })
    });
    if let Some(w) = start {
        begin_write(ui, &c, &w);
    }
}

/// Starts the recovery guard: the session lock, the start-up scan for crashed sessions, and the timer that
/// writes copies. `library_path` is the library file; the folder is `recovery` next to it (the egui app's).
pub fn install(ui: &MainWindow, ctx: &Shared, library_path: &Path) -> slint::Timer {
    let dir = library_path.parent().map(Path::to_path_buf).unwrap_or_default().join("recovery");
    let key = format!("slint-{}-{}", std::process::id(), now_unix_ms());
    let lock = SessionLock::create(&dir, &key).map_err(|e| eprintln!("recovery lock: {e}")).ok();
    let own_lock = lock.as_ref().and_then(SessionLock::file_name).unwrap_or_default();
    let (tx, rx) = channel();
    let scan_dir = dir.clone();
    let spawned = std::thread::Builder::new().name("rawgraph-recovery-scan".into()).spawn(move || {
        let _ = tx.send(scan_orphans(&scan_dir, &own_lock, now_unix_ms(), &process_alive));
    });
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.scan = spawned.is_ok().then_some(rx);
        s.session = Some(Session { dir, lib_path: library_path.to_path_buf(), key, lock, own: OwnFiles::default(), sched: Scheduler::default(), job: None });
    });

    let g = ui.global::<RecoveryUi>();
    g.on_recover({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move |i| {
            if let Some(ui) = w.upgrade() {
                recover_item(&ui, &c, usize::try_from(i).unwrap_or(usize::MAX));
            }
        }
    });
    g.on_discard({
        let w = ui.as_weak();
        move |i| {
            if let Some(ui) = w.upgrade() {
                discard_item(&ui, usize::try_from(i).unwrap_or(usize::MAX));
            }
        }
    });
    g.on_later({
        let w = ui.as_weak();
        move || {
            if let Some(ui) = w.upgrade() {
                ui.global::<RecoveryUi>().set_open(false);
            }
        }
    });
    let u = ui.global::<UnfinishedUi>();
    u.on_recover({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                unfinished_recover(&ui, &c);
            }
        }
    });
    u.on_cancel({
        let w = ui.as_weak();
        move || {
            STATE.with(|s| s.borrow_mut().unfinished = None);
            if let Some(ui) = w.upgrade() {
                ui.global::<UnfinishedUi>().set_open(false);
            }
        }
    });
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), {
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                tick(&ui, &c);
            }
        }
    });
    timer
}

/// Called when the window closed. A running write is waited for (about 5 s) and counted as this session's
/// file; a clean close (nothing unsaved) removes this session's recovery copies; the lock goes either way.
pub fn shutdown(clean: bool) {
    STATE.with(|s| {
        if let Some(session) = s.borrow_mut().session.as_mut() {
            if let Some(job) = session.job.take() {
                if let Some(Ok(file)) = job.wait(Duration::from_secs(5)).map(|r| r.file) {
                    session.own.add(file);
                }
            }
            if clean {
                session.own.discard_all();
            }
            if let Some(l) = &session.lock {
                l.release();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rawgraph-slint-recovery-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    // ---- the scheduler

    struct Clock {
        t0: Instant,
    }

    impl Clock {
        fn new() -> Self {
            Self { t0: Instant::now() }
        }
        fn at(&self, secs: f64) -> Instant {
            self.t0 + Duration::from_secs_f64(secs)
        }
    }

    fn tick(now: Instant, dirty: bool, token: u64, focused: bool) -> Tick {
        Tick { now, dirty, token, focused }
    }

    #[test]
    fn a_clean_project_never_writes() {
        let c = Clock::new();
        let mut s = Scheduler::default();
        for sec in [0.0, 30.0, 61.0, 500.0] {
            assert!(!s.due(tick(c.at(sec), false, 0, false)));
        }
    }

    #[test]
    fn the_sixty_second_rule_with_an_injected_clock() {
        let c = Clock::new();
        let mut s = Scheduler::default();
        assert!(!s.due(tick(c.at(0.0), true, 1, true)), "first dirty tick starts the clock");
        assert!(!s.due(tick(c.at(59.0), true, 1, true)));
        assert!(s.due(tick(c.at(60.0), true, 1, true)), "60 s after the first unsaved change");
        s.started(1);
        assert!(s.in_flight.is_some());
        assert!(!s.due(tick(c.at(61.0), true, 2, true)), "never overlapping: a write is running");
        assert!(!s.due(tick(c.at(200.0), true, 2, true)), "still running");
        s.finished(c.at(62.0), true);
        assert!(!s.due(tick(c.at(63.0), true, 2, true)), "the next copy waits for its 60 s");
        assert!(s.due(tick(c.at(122.0), true, 2, true)), "62 s + 60 s");
        s.started(2);
        s.finished(c.at(123.0), true);
        assert!(!s.due(tick(c.at(500.0), true, 2, true)), "nothing new since the last copy: no write");
        assert!(s.due(tick(c.at(501.0), true, 3, true)), "a new change after a long pause is due at once (the last copy is old)");
    }

    #[test]
    fn leaving_the_window_writes_two_seconds_after_the_last_edit() {
        let c = Clock::new();
        let mut s = Scheduler::default();
        assert!(!s.due(tick(c.at(10.0), true, 1, true)));
        assert!(!s.due(tick(c.at(11.0), true, 2, true)), "edit at 11 s");
        assert!(!s.due(tick(c.at(11.5), true, 2, false)), "focus lost at 11.5 s: 2 s after the edit is 13 s");
        assert!(!s.due(tick(c.at(12.9), true, 2, false)));
        assert!(s.due(tick(c.at(13.0), true, 2, false)));
        s.started(2);
        s.finished(c.at(13.1), true);
        assert!(!s.due(tick(c.at(20.0), true, 2, false)), "nothing new: no second copy");
        // Edit again while unfocused: copy again 2 s later.
        assert!(!s.due(tick(c.at(30.0), true, 3, false)));
        assert!(s.due(tick(c.at(32.0), true, 3, false)));
        // Back in focus resets the rule.
        s.started(3);
        s.finished(c.at(32.1), true);
        assert!(!s.due(tick(c.at(33.0), true, 4, true)));
        assert!(!s.due(tick(c.at(40.0), true, 4, true)), "focused: only the 60 s rule");
    }

    #[test]
    fn a_failed_write_is_retried_after_the_interval_and_saving_resets_everything() {
        let c = Clock::new();
        let mut s = Scheduler::default();
        s.due(tick(c.at(0.0), true, 1, true));
        assert!(s.due(tick(c.at(60.0), true, 1, true)));
        s.started(1);
        s.finished(c.at(60.5), false);
        assert!(!s.due(tick(c.at(61.0), true, 1, true)));
        assert!(s.due(tick(c.at(121.0), true, 1, true)), "retry");
        // The user saves: clean again, and a later change starts from scratch.
        assert!(!s.due(tick(c.at(130.0), false, 1, true)));
        assert!(!s.due(tick(c.at(140.0), true, 5, true)));
        assert!(!s.due(tick(c.at(199.0), true, 5, true)));
        assert!(s.due(tick(c.at(200.0), true, 5, true)));
    }

    // ---- the background write and the library recovery

    fn wait(job: &WriteJob) -> WriteResult {
        let t = Instant::now();
        loop {
            if let Some(r) = job.poll() {
                return r;
            }
            assert!(t.elapsed().as_secs() < 30, "timeout");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_background_write_produces_a_recovery_file_that_comes_back_into_the_library() {
        let tmp = scratch("write");
        let dir = tmp.join("recovery");
        let mut lib = Library::open(&tmp.join("projects.sqlite3")).unwrap();
        let mut p = lib.create("Wedding").unwrap();
        p.graph.add_node(rawgraph_core::NodeKind::Exposure, [10.0, 10.0]);
        let reference = recovery_ref(&dir, p.uuid(), "s1", "Wedding");
        let job = WriteJob::start(p.clone(), dir.clone(), Some(reference.clone()), "key-1".into());
        let file = wait(&job).file.unwrap();
        assert!(file.starts_with(&dir));
        // The list names it after the project, not after a file.
        let listed = list_recoveries(&dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(recovery_title(&listed[0]), "Wedding");
        assert_eq!(recovery_place(&listed[0], &dir), "project library");
        assert!(recovery_detail(&listed[0], &dir).ends_with("0 images   |   project library"));
        // A newer copy of the same project replaces the older file.
        let again = wait(&WriteJob::start(p.clone(), dir.clone(), Some(reference), "key-2".into())).file.unwrap();
        assert_eq!(again, file);
        assert_eq!(list_recoveries(&dir).len(), 1);
        // Recover: a new library project, named as recovered, with the unsaved graph; the file stays.
        let (id, name) = recover_into(&mut lib, &file).unwrap();
        assert_eq!(name, "Wedding (recovered)");
        let back = lib.load(&id).unwrap();
        assert_eq!(back.graph, p.graph);
        assert_ne!(id, p.uuid(), "the saved project is not touched");
        assert_eq!(lib.list().unwrap().len(), 2);
        assert!(file.exists());
        // The own-files list removes exactly what this session wrote.
        let other = Project::new().save_recovery(&dir, Some(&tmp.join("x.rawgraph")), "k2").unwrap();
        let mut own = OwnFiles::default();
        own.add(file.clone());
        assert!(!own.is_empty());
        assert_eq!(own.discard_all(), 1);
        assert!(!file.exists() && other.exists(), "another session's file stays");
        // A real project file's copy keeps its place and name.
        let info = list_recoveries(&dir).into_iter().next().unwrap();
        assert_eq!(recovery_title(&info), "x");
        assert!(recovery_place(&info, &dir).ends_with("x.rawgraph"));
        assert_eq!(recovered_name(&info), "x (recovered)");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn broken_recovery_files_are_reported_and_names_with_separators_are_safe() {
        let tmp = scratch("broken");
        let mut lib = Library::open(&tmp.join("projects.sqlite3")).unwrap();
        let junk = tmp.join("recovery-00000000000000000000000000000000.rgrecovery");
        std::fs::write(&junk, "not a database").unwrap();
        match recover_into(&mut lib, &junk) {
            Err(RecoverError::Other(m)) => assert!(m.starts_with("Cannot recover"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert!(lib.list().unwrap().is_empty(), "nothing was added");
        let r = recovery_ref(&tmp, "u-1", "s1", "a/b\\c");
        assert_eq!(r.file_stem().unwrap().to_string_lossy(), "a_b_c");
        assert_eq!(recovery_ref(&tmp, "u-1", "s1", "  ").file_stem().unwrap().to_string_lossy(), "Project");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // ---- locks and orphans

    fn dead(_: u32, _: &str) -> Option<bool> {
        Some(false)
    }
    fn alive(_: u32, _: &str) -> Option<bool> {
        Some(true)
    }
    fn unknown(_: u32, _: &str) -> Option<bool> {
        None
    }

    fn lock_for(dir: &Path, key: &str, pid: u32, beat: i64, files: &[&PathBuf]) {
        let names: Vec<String> = files.iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect();
        std::fs::write(dir.join(lock_file_name(key)), lock_text(pid, beat, "rawgraph-slint.exe", &names)).unwrap();
    }

    #[test]
    fn lock_files_round_trip_and_bad_ones_are_unreadable() {
        let tmp = scratch("lockfmt");
        let p = tmp.join("session-x.lock");
        std::fs::write(&p, lock_text(42, NOW, "rawgraph-slint.exe", &["a.rgrecovery".into(), "b.rgrecovery".into()])).unwrap();
        let info = read_lock(&p).unwrap();
        assert_eq!((info.pid, info.heartbeat_ms, info.exe.as_str(), info.files.len()), (42, NOW, "rawgraph-slint.exe", 2));
        std::fs::write(&p, "garbage").unwrap();
        assert!(read_lock(&p).is_none());
        std::fs::write(&p, "").unwrap();
        assert!(read_lock(&p).is_none());
        assert_eq!(lock_file_name("a b/c-1"), "session-a_b_c-1.lock");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn liveness_prefers_the_process_check_then_the_heartbeat() {
        let info = LockInfo { path: PathBuf::new(), pid: 1, heartbeat_ms: NOW - 1000, exe: String::new(), files: vec![] };
        assert!(is_live(&info, NOW, &alive));
        assert!(!is_live(&info, NOW, &dead), "fresh heartbeat but the process is gone (a crash just now)");
        assert!(is_live(&info, NOW, &unknown));
        let old = LockInfo { heartbeat_ms: NOW - FRESH_MS - 1, ..info.clone() };
        assert!(!is_live(&old, NOW, &unknown));
        assert!(is_live(&old, NOW, &alive), "a stalled but running process is still running");
    }

    #[test]
    fn own_session_other_live_session_and_crashed_session() {
        let tmp = scratch("orphans");
        let dir = tmp.as_path();
        let mine = Project::new().save_recovery(dir, None, "mine").unwrap();
        let theirs = Project::new().save_recovery(dir, None, "theirs").unwrap();
        let crashed = Project::new().save_recovery(dir, Some(&dir.join("job.rawgraph")), "x").unwrap();
        lock_for(dir, "mine", 10, NOW, &[&mine]);
        lock_for(dir, "theirs", 20, NOW - 2000, &[&theirs]);
        lock_for(dir, "dead", 30, NOW - 3_600_000, &[&crashed]);
        let found = scan_orphans(dir, &lock_file_name("mine"), NOW, &|pid, _| Some(pid != 30));
        assert_eq!(found.recoveries.len(), 1, "only the crashed session's file is offered");
        assert_eq!(found.recoveries[0].file, crashed);
        assert_eq!(found.stale_locks.len(), 1);
        assert!(found.stale_locks[0].ends_with(lock_file_name("dead")));
        // The same data, but the other instance cannot be asked: its fresh heartbeat protects it.
        let found = scan_orphans(dir, &lock_file_name("mine"), NOW, &unknown);
        let files: Vec<&PathBuf> = found.recoveries.iter().map(|r| &r.file).collect();
        assert_eq!(files, vec![&crashed]);
        // Remove the stale lock only.
        remove_locks(&found.stale_locks);
        assert!(!dir.join(lock_file_name("dead")).exists() && dir.join(lock_file_name("theirs")).exists());
        assert!(crashed.exists(), "the recovery file itself is not touched");
        // Without any locks (an older version, or all sessions gone) everything is an orphan.
        for k in ["mine", "theirs"] {
            std::fs::remove_file(dir.join(lock_file_name(k))).unwrap();
        }
        assert_eq!(scan_orphans(dir, "none", NOW, &dead).recoveries.len(), 3);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_missing_or_empty_folder_is_not_an_error() {
        let tmp = scratch("empty");
        assert!(scan_orphans(&tmp.join("nope"), "x", NOW, &alive).recoveries.is_empty());
        assert!(scan_orphans(&tmp, "x", NOW, &alive).stale_locks.is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_live_session_lock_is_created_updated_and_released() {
        let tmp = scratch("session");
        let lock = SessionLock::create(&tmp, "k-1").unwrap();
        let path = tmp.join(lock.file_name().unwrap());
        let info = read_lock(&path).unwrap();
        assert_eq!(info.pid, std::process::id());
        let rec = Project::new().save_recovery(&tmp, None, "k-1").unwrap();
        lock.set_files(std::slice::from_ref(&rec)).unwrap();
        assert_eq!(read_lock(&path).unwrap().files, vec![rec.file_name().unwrap().to_string_lossy().into_owned()]);
        // This very process protects its own recovery file from the start-up scan.
        let found = scan_orphans(&tmp, &lock.file_name().unwrap(), now_unix_ms(), &process_alive);
        assert!(found.recoveries.is_empty());
        // A second instance sees the live lock through the real process check.
        let found = scan_orphans(&tmp, "someone-else.lock", now_unix_ms(), &process_alive);
        assert!(found.recoveries.is_empty(), "this process is running");
        lock.release();
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn the_real_process_check_knows_this_process() {
        let me = std::process::id();
        let exe = exe_name();
        assert_ne!(process_alive(me, &exe), Some(false));
        // A name that does not fit the pid is not "alive" (pid reuse).
        if process_alive(me, &exe).is_some() {
            assert_eq!(process_alive(me, "definitely-not-this-program.exe"), Some(false));
        }
    }

    // ---- unfinished save

    #[test]
    fn an_unfinished_save_is_told_apart_from_other_errors() {
        let f = PathBuf::from("/x/p.rawgraph");
        assert_eq!(unfinished_of(&ProjectError::UnfinishedSave(f.clone())), Some(f.as_path()));
        assert_eq!(unfinished_of(&ProjectError::Io("x".into())), None);
        // A missing package is a plain failure: nothing is remembered for the window.
        let tmp = scratch("unfinished");
        note_import_failure(&tmp.join("missing.rawgraph"));
        assert_eq!(take_import_unfinished(), None);
        // A package that loads is not a failure either.
        let ok = tmp.join("ok.rawgraph");
        Project::new().save(&ok).unwrap();
        note_import_failure(&ok);
        assert_eq!(take_import_unfinished(), None);
        // Nothing to roll back on a healthy file.
        assert!(!Project::recover_unfinished_save(&ok).unwrap());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // ---- review fixes: names, rechecks, steps, lock writes

    #[test]
    fn the_file_name_is_known_before_the_write_and_matches_it() {
        let tmp = scratch("expected");
        let dir = tmp.join("recovery");
        let reference = recovery_ref(&dir, "uuid-1", "s1", "Wedding");
        let expected = expected_recovery_file(&dir, &reference);
        let written = Project::new().save_recovery(&dir, Some(&reference), "k").unwrap();
        assert_eq!(expected, written);
        let other = expected_recovery_file(&dir, &recovery_ref(&dir, "uuid-2", "s1", "Wedding"));
        assert_ne!(expected, other);
        // Two running sessions with the same library project never share a file.
        let other_session = expected_recovery_file(&dir, &recovery_ref(&dir, "uuid-1", "s2", "Wedding"));
        assert_ne!(expected, other_session);
        let info = RecoveryInfo { file: other_session, project_path: Some(recovery_ref(&dir, "uuid-1", "s2", "Wedding")), saved_unix_ms: 0, image_count: 0 };
        assert_eq!(recovery_title(&info), "Wedding");
        assert_eq!(recovery_place(&info, &dir), "project library");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_write_can_be_waited_for() {
        let tmp = scratch("waitjob");
        let dir = tmp.join("recovery");
        let job = WriteJob::start(Project::new(), dir.clone(), Some(recovery_ref(&dir, "u", "s1", "P")), "k".into());
        let file = job.wait(Duration::from_secs(30)).expect("finished").file.unwrap();
        assert!(file.exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn orphan(dir: &Path, name: &str) -> RecoveryInfo {
        Project::new().save_recovery(dir, Some(&dir.join("projects").join("u").join(format!("{name}.rawgraph"))), "k").unwrap();
        list_recoveries(dir).into_iter().find(|i| recovery_title(i) == name).unwrap()
    }

    #[test]
    fn recover_and_discard_ask_again_and_leave_foreign_or_changed_copies_alone() {
        let tmp = scratch("recheck");
        let dir = tmp.join("recovery");
        let lib_path = tmp.join("projects.sqlite3");
        let info = orphan(&dir, "Job");
        // Another running session now owns the file: nothing is touched.
        lock_for(&dir, "other", 77, NOW, &[&info.file]);
        for task in [Task::Discard(info.clone()), Task::Recover(info.clone())] {
            let done = run_task(&task, &lib_path, &dir, "mine.lock", NOW, &alive);
            assert!(matches!(done.outcome, Outcome::Refused(_)), "{:?}", done.outcome);
            assert!(info.file.exists(), "the live copy of the other session stays");
        }
        assert!(Library::open(&lib_path).unwrap().list().unwrap().is_empty(), "nothing was recovered");
        // The owner is gone: the copy is an orphan again.
        // The file was rewritten after the list was made: refused as well.
        let mut stale = info.clone();
        stale.saved_unix_ms -= 5;
        let done = run_task(&Task::Discard(stale), &lib_path, &dir, "mine.lock", NOW, &dead);
        assert!(matches!(done.outcome, Outcome::Refused(ref m) if m.contains("changed")), "{:?}", done.outcome);
        assert!(info.file.exists());
        // Discard of a real orphan works once; the second click finds it gone.
        let done = run_task(&Task::Discard(info.clone()), &lib_path, &dir, "mine.lock", NOW, &dead);
        assert_eq!(done.outcome, Outcome::Discarded(Ok(())));
        assert!(!info.file.exists());
        let again = run_task(&Task::Discard(info.clone()), &lib_path, &dir, "mine.lock", NOW, &dead);
        assert!(matches!(again.outcome, Outcome::Refused(_)));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_recovered_copy_is_in_the_library_and_the_recovery_file_is_gone_at_once() {
        let tmp = scratch("recover-step");
        let dir = tmp.join("recovery");
        let lib_path = tmp.join("projects.sqlite3");
        let info = orphan(&dir, "Job");
        let done = run_task(&Task::Recover(info.clone()), &lib_path, &dir, "mine.lock", NOW, &dead);
        match done.outcome {
            Outcome::Recovered { name, discarded, .. } => {
                assert_eq!(name, "Job (recovered)");
                assert_eq!(discarded, Ok(()));
            }
            other => panic!("{other:?}"),
        }
        assert!(!info.file.exists(), "a second click cannot make a duplicate");
        assert_eq!(Library::open(&lib_path).unwrap().list().unwrap().len(), 1);
        let again = run_task(&Task::Recover(info), &lib_path, &dir, "mine.lock", NOW, &dead);
        assert!(matches!(again.outcome, Outcome::Refused(_)));
        assert_eq!(Library::open(&lib_path).unwrap().list().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn the_import_retry_imports_or_reports() {
        let tmp = scratch("import-step");
        let lib_path = tmp.join("projects.sqlite3");
        let pkg = tmp.join("pack.rawgraph");
        Project::new().save(&pkg).unwrap();
        let done = run_task(&Task::Import(pkg), &lib_path, &tmp.join("recovery"), "x", NOW, &dead);
        assert!(matches!(done.outcome, Outcome::Imported { ref name, .. } if name == "pack"), "{:?}", done.outcome);
        let missing = run_task(&Task::Import(tmp.join("nope.rawgraph")), &lib_path, &tmp.join("recovery"), "x", NOW, &dead);
        assert!(matches!(missing.outcome, Outcome::Failed(_)));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn an_unhandled_crash_copy_is_set_aside_and_stays_listed() {
        let tmp = scratch("aside");
        let dir = tmp.join("recovery");
        let info = orphan(&dir, "Job");
        let moved = set_aside(&info).unwrap();
        assert!(!info.file.exists() && moved.exists());
        let listed = list_recoveries(&dir);
        assert_eq!(listed.len(), 1, "the kept copy is still offered");
        assert_eq!((listed[0].file.clone(), listed[0].saved_unix_ms), (moved.clone(), info.saved_unix_ms));
        // The name this session writes is free again, and a second set-aside of the same time does not clobber.
        assert!(!expected_recovery_file(&dir, &dir.join("projects").join("u").join("Job.rawgraph")).exists());
        std::fs::write(&info.file, "x").unwrap();
        assert!(set_aside(&info).is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn nothing_is_written_to_the_lock_after_release_and_writers_never_collide() {
        let tmp = scratch("lockrace");
        let lock = Arc::new(SessionLock::create_with(&tmp, "race", Duration::from_millis(5)).unwrap());
        let path = tmp.join(lock.file_name().unwrap());
        let workers: Vec<_> = (0..3)
            .map(|n| {
                let lock = lock.clone();
                let f = tmp.join(format!("recovery-{n}.rgrecovery"));
                std::thread::spawn(move || {
                    for _ in 0..150 {
                        lock.set_files(std::slice::from_ref(&f)).expect("no collision on the temporary file");
                    }
                })
            })
            .collect();
        for w in workers {
            w.join().unwrap();
        }
        assert!(read_lock(&path).is_some(), "always a complete file");
        lock.release();
        assert!(!path.exists());
        std::thread::sleep(Duration::from_millis(60));
        lock.set_files(&[]).unwrap();
        assert!(!path.exists(), "the heartbeat and later calls do not bring the lock back");
        assert!(std::fs::read_dir(&tmp).unwrap().flatten().all(|e| !e.path().to_string_lossy().ends_with(".tmp")));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
