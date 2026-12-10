//! Start-up of an automated run: setup validation and a new project that reads the photo folder.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::{Ctx, MainWindow, Shared};

use super::cli::Args;
use super::safety;

/// The photo folder of the run.
pub fn folder(args: &Args) -> Option<&Path> {
    args.bench_first_frame.as_deref().or(args.bench_gallery.as_deref()).or(args.open_folder.as_deref())
}

/// Checks the photo folder, the data folder and the output file (see `safety::validate`).
pub fn validate_run(args: &Args, data_dir: &Path) -> Result<(), String> {
    let Some(folder) = folder(args) else { return Ok(()) };
    let out = match (&args.bench_out, &args.dump_frame) {
        (Some(o), _) => Some(("--bench-out", o.as_path())),
        (None, Some(d)) => Some(("--dump-frame", d.as_path())),
        (None, None) => None,
    };
    let flag = if args.bench_gallery.is_some() { "--bench-gallery" } else if args.bench_first_frame.is_some() { "--bench-first-frame" } else { "--open-folder" };
    safety::validate(folder, Some(data_dir), out).map_err(|e| format!("{flag}: {e}"))
}

/// Creates a project (Source -> Develop -> Export) whose Source reads `folder` and shows it. The
/// folder sync of the main timer then scans the folder like a user's File > Open folder.
pub fn open_folder_project(ui: &MainWindow, ctx: &Shared, folder: &Path) -> Result<(), String> {
    let mut c = ctx.try_borrow_mut().map_err(|_| "the window is busy".to_owned())?;
    let c: &mut Ctx = &mut c;
    crate::projects::create_and_open(&mut c.app)?;
    crate::show_project(ui, c);
    if crate::file_cmds::bind_open_folder(c, folder).is_none() {
        return Err("the new project has no Source node".into());
    }
    crate::graph_glue::graph_edited(ui, c);
    ui.set_picking(false);
    Ok(())
}

/// What the folder scan and the gallery are doing, for the "is the folder shown yet" decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scan {
    /// A scan is running or queued.
    Busy,
    /// The scan is over and the gallery shows `n` images.
    Idle(usize),
}

pub fn scan_state(c: &Ctx) -> Scan {
    let busy = c.folder_sync.busy || c.folder_sync.progress.snapshot().is_some() || !c.folder_sync.queued.is_empty() || c.folder_sync.last.is_empty() || c.app.members_pending();
    if busy { Scan::Busy } else { Scan::Idle(c.rows.len()) }
}

/// "Ready" gate shared by the runs: the folder is shown (images, a viewed image), nothing renders,
/// and that has been true for `quiet`. Returns the time `since` of the first such tick.
pub fn ready(c: &Ctx, since: &mut Option<Instant>, quiet: Duration) -> bool {
    let ok = matches!(scan_state(c), Scan::Idle(n) if n > 0) && c.app.image.is_some() && c.app.node.is_some() && !c.renderer.pending();
    if !ok {
        *since = None;
        return false;
    }
    since.get_or_insert_with(Instant::now).elapsed() >= quiet
}

/// How long the scan has been over with no image in the gallery (an empty folder).
pub fn empty_for(c: &Ctx, since: &mut Option<Instant>) -> Duration {
    if matches!(scan_state(c), Scan::Idle(0)) {
        since.get_or_insert_with(Instant::now).elapsed()
    } else {
        *since = None;
        Duration::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Args {
        super::super::cli::parse(line.split_whitespace().map(std::ffi::OsString::from)).unwrap()
    }

    #[test]
    fn the_folder_comes_from_the_mode() {
        assert_eq!(folder(&args("--bench-first-frame /a")), Some(Path::new("/a")));
        assert_eq!(folder(&args("--bench-gallery /b")), Some(Path::new("/b")));
        assert_eq!(folder(&args("--dump-frame x.png --open-folder /c")), Some(Path::new("/c")));
        assert_eq!(folder(&args("")), None);
    }

    #[test]
    fn a_missing_folder_or_a_data_dir_inside_it_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let photos = root.path().join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        let line = format!("--bench-first-frame {}", photos.display());
        assert!(validate_run(&args(&line), &root.path().join("data")).is_ok());
        let e = validate_run(&args(&line), &photos.join("data")).unwrap_err();
        assert!(e.starts_with("--bench-first-frame:") && e.contains("inside"), "{e}");
        let e = validate_run(&args("--bench-gallery /definitely/not/here"), root.path()).unwrap_err();
        assert!(e.contains("--bench-gallery") && e.contains("not a folder"), "{e}");
        let out = format!("--bench-first-frame {} --bench-out {}", photos.display(), photos.join("o.csv").display());
        assert!(validate_run(&args(&out), &root.path().join("data")).unwrap_err().contains("--bench-out"));
        assert!(validate_run(&args(""), root.path()).is_ok());
    }
}
