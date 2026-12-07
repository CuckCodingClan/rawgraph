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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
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

// ------------------------------------------------------------------ naming

/// Where recovery copies of library projects are keyed: a path that never exists on disk, unique per project,
/// whose file stem is the project name (the recovery list shows it as the title).
pub fn recovery_ref(dir: &Path, uuid: &str, name: &str) -> PathBuf {
    let safe: String = name.chars().map(|c| if matches!(c, '/' | '\\') { '_' } else { c }).collect();
    let safe = if safe.trim().is_empty() { "Project".to_owned() } else { safe };
    dir.join("projects").join(uuid).join(format!("{safe}.rawgraph"))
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

/// This session's lock: written at once and refreshed by a heartbeat thread.
pub struct SessionLock {
    path: PathBuf,
    files: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    pid: u32,
    exe: String,
}

impl SessionLock {
    pub fn create(dir: &Path, key: &str) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(lock_file_name(key));
        let (pid, exe) = (std::process::id(), exe_name());
        write_lock(&path, &lock_text(pid, now_unix_ms(), &exe, &[])).map_err(|e| format!("{}: {e}", path.display()))?;
        let lock = Self { path: path.clone(), files: Arc::new(Mutex::new(Vec::new())), stop: Arc::new(AtomicBool::new(false)), pid, exe: exe.clone() };
        let (files, stop) = (lock.files.clone(), lock.stop.clone());
        let spawned = std::thread::Builder::new().name("rawgraph-heartbeat".into()).spawn(move || {
            let mut waited = Duration::ZERO;
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
                waited += Duration::from_millis(100);
                if waited >= HEARTBEAT_EVERY {
                    waited = Duration::ZERO;
                    let list = files.lock().map(|f| f.clone()).unwrap_or_default();
                    let _ = write_lock(&path, &lock_text(pid, now_unix_ms(), &exe, &list));
                }
            }
        });
        if spawned.is_err() {
            // Without a heartbeat the process check still tells a live session from a crashed one.
        }
        Ok(lock)
    }

    /// The recovery files this session owns right now.
    pub fn set_files(&self, files: &[PathBuf]) {
        let names: Vec<String> = files.iter().filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
        if let Ok(mut f) = self.files.lock() {
            f.clone_from(&names);
        }
        let _ = write_lock(&self.path, &lock_text(self.pid, now_unix_ms(), &self.exe, &names));
    }

    pub fn file_name(&self) -> Option<String> {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned())
    }

    /// Clean shutdown: stops the heartbeat and removes the lock.
    pub fn release(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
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

// ------------------------------------------------------------------ unfinished save

/// What to do again once an interrupted save has been rolled back.
#[derive(Clone, Debug, PartialEq)]
pub enum Retry {
    /// Importing this project package into the library.
    Import(PathBuf),
    /// Recovering this recovery file.
    Recovery(PathBuf),
}

/// The project package whose import found an unfinished save (set by the import thread, taken by the UI).
static IMPORT_UNFINISHED: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Called by the import job after a failed import of `file`: remembers the file when the failure is an
/// unfinished save, so the window can offer the rollback.
pub fn note_import_failure(file: &Path) {
    if let Err(e) = Project::load(file) {
        if let (Some(f), Ok(mut slot)) = (unfinished_of(&e), IMPORT_UNFINISHED.lock()) {
            *slot = Some(f.to_path_buf());
        }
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
    key: String,
    lock: Option<SessionLock>,
    own: OwnFiles,
    sched: Scheduler,
    job: Option<WriteJob>,
}

impl Session {
    fn publish_files(&self) {
        if let Some(l) = &self.lock {
            l.set_files(&self.own.list());
        }
    }
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    /// The start-up scan for orphans, until its answer is read.
    scan: Option<Receiver<Orphans>>,
    items: Vec<RecoveryInfo>,
    unfinished: Option<(PathBuf, Retry)>,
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

/// Opens the "Unfinished save" window for `file`.
pub fn ask_unfinished(ui: &MainWindow, file: PathBuf, retry: Retry) {
    let g = ui.global::<UnfinishedUi>();
    g.set_file(file.display().to_string().into());
    g.set_error("".into());
    g.set_open(true);
    STATE.with(|s| s.borrow_mut().unfinished = Some((file, retry)));
}

fn recover_item(ui: &MainWindow, ctx: &Shared, index: usize) {
    let (Some(info), Some(dir)) = (STATE.with(|s| s.borrow().items.get(index).cloned()), recovery_dir()) else { return };
    recover_file(ui, ctx, &info.file, &dir);
}

fn recover_file(ui: &MainWindow, ctx: &Shared, file: &Path, dir: &Path) {
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    // The open project's own edits are written first; the recovered copy becomes a project of its own.
    if let Err(e) = c.app.flush() {
        return ui.set_status(e.into());
    }
    match recover_into(&mut c.app.library, file) {
        Ok((id, name)) => {
            if let Err(e) = c.app.open(&id, &name) {
                return crate::graph_glue::say(ui, &mut c, format!("Recovered, but cannot open the copy: {e}"));
            }
            crate::show_project(ui, &mut c);
            crate::projects::refresh(ui, &c);
            let discarded = discard_recovery(file);
            STATE.with(|s| s.borrow_mut().items.retain(|i| i.file != file));
            push_items(ui, dir);
            let text = match discarded {
                Ok(()) => format!("Recovered \"{name}\" as a project of the library"),
                Err(e) => format!("Recovered \"{name}\"; the recovery copy could not be removed: {e}"),
            };
            crate::graph_glue::say(ui, &mut c, text);
        }
        Err(RecoverError::Unfinished(f)) => {
            drop(c);
            ask_unfinished(ui, f, Retry::Recovery(file.to_path_buf()));
        }
        Err(RecoverError::Other(m)) => crate::graph_glue::say(ui, &mut c, m),
    }
}

fn discard_item(ui: &MainWindow, ctx: &Shared, index: usize) {
    let (Some(info), Some(dir)) = (STATE.with(|s| s.borrow().items.get(index).cloned()), recovery_dir()) else { return };
    let text = match discard_recovery(&info.file) {
        Ok(()) => "Discarded the recovery copy".to_owned(),
        Err(e) => format!("Cannot discard it: {e}"),
    };
    STATE.with(|s| s.borrow_mut().items.retain(|i| i.file != info.file));
    push_items(ui, &dir);
    if let Ok(mut c) = ctx.try_borrow_mut() {
        crate::graph_glue::say(ui, &mut c, text);
    }
}

fn unfinished_recover(ui: &MainWindow, ctx: &Shared) {
    let Some((file, retry)) = STATE.with(|s| s.borrow().unfinished.clone()) else { return };
    let g = ui.global::<UnfinishedUi>();
    if let Err(e) = Project::recover_unfinished_save(&file) {
        g.set_error(e.to_string().into());
        return;
    }
    STATE.with(|s| s.borrow_mut().unfinished = None);
    g.set_open(false);
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    crate::graph_glue::say(ui, &mut c, format!("Recovered an interrupted save of {}", file.display()));
    match retry {
        Retry::Import(package) => match crate::projects::import_from(&mut c.app.library, &package) {
            Ok((_, name)) => {
                crate::projects::refresh(ui, &c);
                crate::graph_glue::say(ui, &mut c, format!("Imported {name} into the library"));
            }
            Err(e) => crate::graph_glue::say(ui, &mut c, e),
        },
        Retry::Recovery(file) => {
            drop(c);
            if let Some(dir) = recovery_dir() {
                recover_file(ui, ctx, &file, &dir);
            }
        }
    }
}

/// Reads the answer of the start-up scan, writes the copies that are due, and removes the session's own copies
/// once the project is saved (500 ms timer).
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
    // Copies of unsaved work.
    let Ok(c) = ctx.try_borrow() else { return };
    let (dirty, token) = (c.app.dirty, c.app.token);
    let focused = !ui.window().is_minimized();
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(session) = s.session.as_mut() else { return };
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
        if due && session.job.is_none() {
            if let Some(p) = c.app.project.as_ref() {
                let reference = recovery_ref(&session.dir, p.uuid(), &c.app.name);
                session.job = Some(WriteJob::start(p.clone(), session.dir.clone(), Some(reference), session.key.clone()));
                session.sched.started(token);
            }
        }
        // Saved: the copies of this session are not needed any more.
        if !dirty && session.job.is_none() && !session.own.is_empty() {
            session.own.discard_all();
            session.publish_files();
        }
    });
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
        s.session = Some(Session { dir, key, lock, own: OwnFiles::default(), sched: Scheduler::default(), job: None });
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
        let (w, c) = (ui.as_weak(), ctx.clone());
        move |i| {
            if let Some(ui) = w.upgrade() {
                discard_item(&ui, &c, usize::try_from(i).unwrap_or(usize::MAX));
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

/// Called when the window closed. A clean close (nothing unsaved) removes this session's recovery copies; the
/// lock goes either way.
pub fn shutdown(clean: bool) {
    STATE.with(|s| {
        if let Some(session) = s.borrow_mut().session.as_mut() {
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
        let reference = recovery_ref(&dir, p.uuid(), "Wedding");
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
        let r = recovery_ref(&tmp, "u-1", "a/b\\c");
        assert_eq!(r.file_stem().unwrap().to_string_lossy(), "a_b_c");
        assert_eq!(recovery_ref(&tmp, "u-1", "  ").file_stem().unwrap().to_string_lossy(), "Project");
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
        lock.set_files(std::slice::from_ref(&rec));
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
}
