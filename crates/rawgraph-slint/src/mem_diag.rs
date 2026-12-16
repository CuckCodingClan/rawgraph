//! `RAWGRAPH_DEBUG_MEM=1`: memory diagnostic (#142).
//!
//! Every 2 s one line goes to stderr (the parent console when RawGraph was started from a terminal with
//! arguments) and is appended to `mem.log` next to the project library (`%LOCALAPPDATA%\rawgraph\mem.log`):
//! the private bytes of the process and the sizes of the caches and queues that can hold memory. The lines
//! come from a thread of their own, so they keep coming when the UI thread is the one that is stuck; the
//! UI timer only publishes its numbers (`publish`), and a line says how old they are (`ui +5.1s` = the UI
//! thread has not been heard from for 5.1 s).
//!
//! Example line:
//! `[mem 12.0s] private 1834 MB (working set 1620 MB) | decodes 2 running, 190 MB | proxies 3 / 2048 MB held 310 MB |
//! tiles 805 = 215 MB | warm 4 = 62 MB | collection queue 0 (0 dropped) | thumb queue 120 | render pending 0 | images 805 rows 805 | ui +0.2s`
//!
//! Every full-size render (a viewer zoom-detail frame, a full-resolution scope frame, #160) also writes
//! one line when it ends: `[frame] scope full-res done: 8192x5464 (44.8 MP), decode 1600 ms, eval 800 ms | peak 3000 MB`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::Ctx;

/// How often a line is written.
const EVERY: Duration = Duration::from_secs(2);
/// The log is started afresh when it grows beyond this.
const MAX_LOG_BYTES: u64 = 8 << 20;
/// The UI thread counts as stalled when it published nothing for this long.
const STALLED: Duration = Duration::from_secs(3);

/// What the UI thread publishes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub images: usize,
    pub rows: usize,
    /// Decoded proxies: (entries, bytes held, byte budget).
    pub proxies: (usize, usize, usize),
    /// Retained gallery tiles: (count, bytes).
    pub tiles: (usize, usize),
    /// Warmed viewer pictures: (count, bytes).
    pub warm: (usize, usize),
    /// Render requests not delivered yet.
    pub render_pending: u64,
    /// Collection requests waiting, and dropped because a newer one came.
    pub collection: (usize, u64),
    /// Thumbnail jobs waiting.
    pub thumb_queue: usize,
}

/// Memory of this process in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Process {
    pub private: u64,
    pub working_set: u64,
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static PUBLISHED: Mutex<Option<(Instant, Stats)>> = Mutex::new(None);
/// The `mem.log` path while the diagnostic runs (for [`log_frame`]).
static LOG: OnceLock<PathBuf> = OnceLock::new();

/// One line per full-size render (pure; tested): `kind` ("viewer detail", "scope full-res"), the
/// picture size, decode and eval time, how it ended, and the peak memory of the process so far.
pub fn frame_line(kind: &str, size: Option<(u32, u32)>, decode: Duration, eval: Duration, outcome: &str, peak: Option<u64>) -> String {
    let size = size.map_or_else(|| "size n/a".to_owned(), |(w, h)| format!("{w}x{h} ({:.1} MP)", f64::from(w) * f64::from(h) / 1e6));
    let peak = peak.map_or_else(|| "peak n/a".to_owned(), |p| format!("peak {} MB", mb(p)));
    format!("[frame] {kind} {outcome}: {size}, decode {} ms, eval {} ms | {peak}", decode.as_millis(), eval.as_millis())
}

/// `RAWGRAPH_DEBUG_MEM`: logs one full-size render (viewer zoom detail, scope frame) to stderr and
/// `mem.log`; does nothing while the diagnostic is off. Any thread.
pub fn log_frame(kind: &str, size: Option<(u32, u32)>, decode: Duration, eval: Duration, outcome: &str) {
    if !active() {
        return;
    }
    let line = frame_line(kind, size, decode, eval, outcome, peak_memory());
    eprintln!("{line}");
    if let Some(log) = LOG.get() {
        append(log, &line);
    }
}

/// Peak working set of this process in bytes.
#[cfg(windows)]
pub fn peak_memory() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: `counters` is a properly sized PROCESS_MEMORY_COUNTERS and `cb` says how large it is; the
    // pseudo handle of the own process needs no closing.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &raw mut counters, counters.cb) };
    (ok != 0).then_some(counters.PeakWorkingSetSize as u64)
}

/// Peak resident memory of this process (`VmHWM` in `/proc/self/status`).
#[cfg(target_os = "linux")]
pub fn peak_memory() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb: u64 = text.lines().find_map(|l| l.strip_prefix("VmHWM:"))?.split_whitespace().next()?.parse().ok()?;
    kb.checked_mul(1024)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn peak_memory() -> Option<u64> {
    None
}

/// True when the diagnostic runs (the UI timer then calls [`publish`]).
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Whether the environment value switches the diagnostic on: anything but empty or "0".
pub fn enabled(value: Option<OsString>) -> bool {
    value.is_some_and(|v| !v.is_empty() && v != "0")
}

fn mb(bytes: u64) -> u64 {
    bytes >> 20
}

/// The line written every 2 s (pure; tested).
pub fn format_line(elapsed: Duration, process: Option<Process>, decodes: (usize, usize), stats: Option<(&Stats, Duration)>) -> String {
    let mut line = format!("[mem {:.1}s]", elapsed.as_secs_f64());
    match process {
        Some(p) => line.push_str(&format!(" private {} MB (working set {} MB)", mb(p.private), mb(p.working_set))),
        None => line.push_str(" private n/a"),
    }
    line.push_str(&format!(" | decodes {} running, {} MB", decodes.1, mb(decodes.0 as u64)));
    match stats {
        Some((s, age)) => {
            line.push_str(&format!(
                " | proxies {} / {} MB held {} MB | tiles {} = {} MB | warm {} = {} MB | collection queue {} ({} dropped) | thumb queue {} | render pending {} | images {} rows {} | ui +{:.1}s{}",
                s.proxies.0,
                mb(s.proxies.2 as u64),
                mb(s.proxies.1 as u64),
                s.tiles.0,
                mb(s.tiles.1 as u64),
                s.warm.0,
                mb(s.warm.1 as u64),
                s.collection.0,
                s.collection.1,
                s.thumb_queue,
                s.render_pending,
                s.images,
                s.rows,
                age.as_secs_f64(),
                if age >= STALLED { " UI STALLED" } else { "" },
            ));
        }
        None => line.push_str(" | ui not heard from yet"),
    }
    line
}

/// Private bytes and working set of this process.
#[cfg(windows)]
pub fn process_memory() -> Option<Process> {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: `counters` is a properly sized PROCESS_MEMORY_COUNTERS_EX whose first fields are those of
    // PROCESS_MEMORY_COUNTERS, `cb` says how large it is, and the pseudo handle of the own process needs no closing.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(), counters.cb) };
    (ok != 0).then_some(Process { private: counters.PrivateUsage as u64, working_set: counters.WorkingSetSize as u64 })
}

/// Resident memory of this process (`/proc/self/statm`, 4 KiB pages).
#[cfg(target_os = "linux")]
pub fn process_memory() -> Option<Process> {
    let text = std::fs::read_to_string("/proc/self/statm").ok()?;
    let resident: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    let bytes = resident.checked_mul(4096)?;
    Some(Process { private: bytes, working_set: bytes })
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn process_memory() -> Option<Process> {
    None
}

/// UI thread, from the 250 ms timer while [`active`]: hands the cache sizes to the sampler thread.
pub fn publish(c: &Ctx) {
    let (render_pending, warm) = c.renderer.debug_stats();
    let stats = Stats {
        images: c.app.project.as_ref().map_or(0, |p| p.images().len()),
        rows: c.rows.len(),
        proxies: c.provider.cache_stats(),
        tiles: crate::thumbs::tile_stats(),
        warm,
        render_pending,
        collection: c.collection.queue_stats(),
        thumb_queue: c.pool.queued(),
    };
    *PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), stats));
}

fn append(path: &std::path::Path, line: &str) {
    use std::io::Write;
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        let _ = std::fs::remove_file(path);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

/// Starts the sampler thread when `RAWGRAPH_DEBUG_MEM` asks for it; `log` is the `mem.log` path.
pub fn start(log: PathBuf) {
    if !enabled(std::env::var_os("RAWGRAPH_DEBUG_MEM")) {
        return;
    }
    ACTIVE.store(true, Ordering::Relaxed);
    let _ = LOG.set(log.clone());
    static STARTED: OnceLock<Instant> = OnceLock::new();
    let began = *STARTED.get_or_init(Instant::now);
    let header = format!("RAWGRAPH_DEBUG_MEM is on: one line every {} s, also appended to {}", EVERY.as_secs(), log.display());
    eprintln!("{header}");
    append(&log, &header);
    let _ = std::thread::Builder::new().name("rawgraph-mem".into()).spawn(move || loop {
        std::thread::sleep(EVERY);
        let published = PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let decodes = crate::mem_guard::global().in_flight();
        let line = format_line(began.elapsed(), process_memory(), decodes, published.as_ref().map(|(at, s)| (s, at.elapsed())));
        eprintln!("{line}");
        append(&log, &line);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_real_value_switches_it_on() {
        assert!(!enabled(None));
        assert!(!enabled(Some(OsString::new())));
        assert!(!enabled(Some(OsString::from("0"))));
        assert!(enabled(Some(OsString::from("1"))));
        assert!(enabled(Some(OsString::from("yes"))));
    }

    #[test]
    fn the_line_names_every_number() {
        let stats = Stats { images: 805, rows: 0, proxies: (3, 310 << 20, 2048 << 20), tiles: (805, 215 << 20), warm: (4, 62 << 20), render_pending: 1, collection: (1, 7), thumb_queue: 120 };
        let line = format_line(Duration::from_millis(12_000), Some(Process { private: 1834 << 20, working_set: 1620 << 20 }), (190 << 20, 2), Some((&stats, Duration::from_millis(200))));
        assert_eq!(
            line,
            "[mem 12.0s] private 1834 MB (working set 1620 MB) | decodes 2 running, 190 MB | proxies 3 / 2048 MB held 310 MB | tiles 805 = 215 MB | warm 4 = 62 MB | collection queue 1 (7 dropped) | thumb queue 120 | render pending 1 | images 805 rows 0 | ui +0.2s"
        );
    }

    #[test]
    fn a_frame_line_names_kind_size_times_and_peak() {
        let line = frame_line("scope full-res", Some((8192, 5464)), Duration::from_millis(1600), Duration::from_millis(800), "done", Some(3000 << 20));
        assert_eq!(line, "[frame] scope full-res done: 8192x5464 (44.8 MP), decode 1600 ms, eval 800 ms | peak 3000 MB");
        let none = frame_line("viewer detail", None, Duration::ZERO, Duration::from_millis(5), "preempted", None);
        assert_eq!(none, "[frame] viewer detail preempted: size n/a, decode 0 ms, eval 5 ms | peak n/a");
    }

    #[test]
    fn a_silent_ui_thread_is_called_out_and_missing_data_does_not_panic() {
        let stats = Stats::default();
        let line = format_line(Duration::from_secs(30), None, (0, 0), Some((&stats, Duration::from_secs(5))));
        assert!(line.contains("private n/a") && line.ends_with("ui +5.0s UI STALLED"), "{line}");
        assert!(format_line(Duration::ZERO, None, (0, 0), None).ends_with("ui not heard from yet"));
    }

    #[test]
    fn the_log_is_appended_and_started_afresh_when_it_grows_too_large() {
        let dir = std::env::temp_dir().join(format!("rawgraph-memdiag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("mem.log");
        let _ = std::fs::remove_file(&log);
        append(&log, "one");
        append(&log, "two");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "one\ntwo\n");
        let big = std::fs::File::create(&log).unwrap();
        big.set_len(MAX_LOG_BYTES + 1).unwrap();
        drop(big);
        append(&log, "fresh");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "fresh\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn this_process_reports_some_memory() {
        let p = process_memory().expect("process memory");
        assert!(p.private > 0 && p.working_set > 0);
    }
}
