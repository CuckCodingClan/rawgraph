//! Benchmarks and automated captures of the Slint app (ported from the egui app, #129):
//! `--bench-first-frame <folder>`, `--bench-gallery <folder>` and `--dump-frame <path.png>`.
//!
//! `main` calls four hooks: [`args`] (parse, exit 2 on an error), [`data_dir`] (an automated run
//! gets a temporary data folder unless `--data-dir` is given), [`headless`] (the gallery benchmark
//! needs no window) and [`install`] (the window-driven runs: first frame, frame dump), and at the
//! very end [`finish`] (removes the temporary folder, returns the exit code).

pub mod cli;
mod driver;
mod dump;
mod first_frame;
mod gallery_bench;
mod safety;
mod select;
mod setup;
#[cfg(test)]
mod slider;

use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

use crate::{MainWindow, Shared};
use cli::Args;

/// Exit code requested by a run: 0 ok, 1 failure, 2 invalid setup, 3 photo folder changed,
/// 4 some selections failed, 5 a CSV could not be written.
static EXIT_CODE: AtomicI32 = AtomicI32::new(0);
/// The temporary data folder of an automated run (removed by [`finish`]).
static TEMP_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
/// The data folder of an automated run (`--data-dir` or the temporary one).
static DATA_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

pub(crate) fn set_exit_code(code: i32) {
    EXIT_CODE.fetch_max(code, Ordering::SeqCst);
}

/// The data folder of the running automated run.
pub(crate) fn data_dir_in_use() -> Option<PathBuf> {
    DATA_DIR.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Parses the benchmark flags of the command line; an error is printed and ends the process (code 2).
pub fn args() -> Args {
    match cli::parse(std::env::args_os().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("rawgraph-slint: {e}");
            std::process::exit(2);
        }
    }
}

/// The data folder of this run: `given` (`--data-dir`), else a temporary one for an automated run
/// (no persisted settings, nothing of the user's data is touched), else `None` (the normal place).
/// An invalid setup (photo folder missing, data or output file inside it) ends the process (code 2).
pub fn data_dir(args: &Args, given: Option<PathBuf>) -> Option<PathBuf> {
    if !args.automated() {
        return given;
    }
    let dir = given.unwrap_or_else(|| {
        let dir = std::env::temp_dir().join(format!("rawgraph-bench-{}", std::process::id()));
        *TEMP_DIR.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(dir.clone());
        dir
    });
    if let Err(e) = setup::validate_run(args, &dir) {
        eprintln!("rawgraph-slint: {e}");
        finish_temp();
        std::process::exit(2);
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("rawgraph-slint: cannot create {}: {e}", dir.display());
        std::process::exit(2);
    }
    *DATA_DIR.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(dir.clone());
    Some(dir)
}

/// `--bench-gallery`: runs without a window and returns the exit code; `None` for any other run.
pub fn headless(args: &Args) -> Option<i32> {
    let folder = args.bench_gallery.as_ref()?;
    if let Err(e) = safety::validate(folder, None, args.bench_out.as_deref().map(|o| ("--bench-out", o))) {
        eprintln!("rawgraph-slint: --bench-gallery: {e}");
        return Some(2);
    }
    let code = gallery_bench::run(folder, args.bench_out.as_deref());
    finish_temp();
    Some(code)
}

/// Starts the window-driven run (first-frame benchmark or frame dump). Keep the returned timer
/// alive until `run()` ends. `None` for a normal start.
pub fn install(ui: &MainWindow, ctx: &Shared, args: &Args) -> Option<slint::Timer> {
    if let Some(n) = args.preview_size {
        ctx.borrow().provider.set_preview_size(n);
    }
    if args.renderer == cli::Backend::Cpu {
        crate::render::set_cpu_only(true);
    }
    if args.bench_first_frame.is_some() {
        return Some(driver::install(ui, ctx, args));
    }
    if args.dump_frame.is_some() {
        return Some(dump::install(ui, ctx, args));
    }
    None
}

fn finish_temp() {
    let dir = TEMP_DIR.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    if let Some(dir) = dir {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// After the event loop ended: removes the temporary data folder; a failed run ends the process
/// with its exit code.
pub fn finish(args: &Args) {
    if !args.automated() {
        return;
    }
    finish_temp();
    let code = EXIT_CODE.load(Ordering::SeqCst);
    if code != 0 {
        std::process::exit(code);
    }
}

/// A quit request of the run (the event loop ends, `main` goes on to `finish`).
pub(crate) fn quit() {
    let _ = slint::quit_event_loop();
}
