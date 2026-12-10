//! `--dump-frame <path.png>`: opens `--open-folder`, shows image `--select-image` (default 0) and
//! writes the viewer picture itself (not a window screenshot) as a PNG, then exits. A GPU frame
//! is read back from its texture, a CPU frame is written from its pixels (`render::request_dump`).
//! With `--renderer gpu` the run fails when the picture was made on the CPU.

use std::time::{Duration, Instant};

use slint::ComponentHandle;

use super::cli::{Args, Backend};
use super::{set_exit_code, setup};
use crate::render::{self, Path};
use crate::{Ctx, MainWindow, Shared};

/// The folder must be scanned and shown within this time, else the run fails.
const START_TIMEOUT: Duration = Duration::from_secs(180);
/// Quiet time after the picture is shown before it is dumped.
const QUIET: Duration = Duration::from_millis(1000);
/// The dump must be written within this time after it was requested.
const DUMP_TIMEOUT: Duration = Duration::from_secs(60);
const EMPTY_AFTER: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Waiting for the folder, then the wanted image is selected.
    Open,
    /// Waiting for that image's frame.
    Show,
    /// The dump was requested and the picture rendered again.
    Dumping(Instant),
}

/// What the run does with the path the dumped frame took.
pub fn verdict(wanted: Backend, took: Path) -> Result<(), String> {
    match (wanted, took) {
        (Backend::Gpu, Path::Cpu) => Err("--renderer gpu was requested but the picture was made on the CPU".to_owned()),
        _ => Ok(()),
    }
}

pub fn install(ui: &MainWindow, ctx: &Shared, args: &Args) -> slint::Timer {
    let folder = args.open_folder.clone().unwrap_or_default();
    let mut error = setup::open_folder_project(ui, ctx, &folder).err();
    let (wanted_row, wanted_backend, dump_path) = (args.select_image.unwrap_or(0), args.renderer, args.dump_frame.clone());
    let (mut step, mut ready_since, mut empty_since) = (Step::Open, None, None);
    let created = Instant::now();
    let timer = slint::Timer::default();
    let (weak, ctx) = (ui.as_weak(), ctx.clone());
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(20), move || {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(mut c) = ctx.try_borrow_mut() else { return };
        let c: &mut Ctx = &mut c;
        if let Some(e) = error.take() {
            return fail(&e);
        }
        if created.elapsed() > START_TIMEOUT {
            return fail("timed out waiting for the folder, the picture or the dump");
        }
        match step {
            Step::Open => {
                if setup::empty_for(c, &mut empty_since) > EMPTY_AFTER {
                    return fail(&format!("no images found in {}", folder.display()));
                }
                if setup::ready(c, &mut ready_since, QUIET) {
                    if wanted_row >= c.rows.len() {
                        return fail(&format!("--select-image {wanted_row}: the folder has {} images", c.rows.len()));
                    }
                    if c.app.image != c.rows.get(wanted_row).copied() {
                        crate::select_row(&ui, c, wanted_row);
                    }
                    ready_since = None;
                    step = Step::Show;
                }
            }
            Step::Show => {
                if c.app.image == c.rows.get(wanted_row).copied() && setup::ready(c, &mut ready_since, QUIET) {
                    // The same request would be dropped as a repeat: render the picture again, now written out.
                    let Some(path) = dump_path.clone() else { return fail("no dump path") };
                    render::request_dump(path);
                    c.renderer.invalidate();
                    crate::request_render(c);
                    step = Step::Dumping(Instant::now());
                }
            }
            Step::Dumping(since) => {
                if let Some((path, result)) = render::take_dumped() {
                    match result.and_then(|took| verdict(wanted_backend, took).map(|()| took)) {
                        Ok(took) => {
                            eprintln!("frame dumped ({} frame): {}", if took == Path::Gpu { "GPU" } else { "CPU" }, path.display());
                            super::quit();
                        }
                        Err(e) => fail(&e),
                    }
                } else if since.elapsed() > DUMP_TIMEOUT {
                    fail("the frame was not written in time");
                }
            }
        }
    });
    timer
}

fn fail(message: &str) {
    eprintln!("--dump-frame failed: {message}");
    set_exit_code(1);
    super::quit();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_gpu_request_rejects_a_cpu_frame() {
        assert!(verdict(Backend::Gpu, Path::Cpu).is_err());
        assert!(verdict(Backend::Gpu, Path::Gpu).is_ok());
        assert!(verdict(Backend::Auto, Path::Cpu).is_ok());
        assert!(verdict(Backend::Cpu, Path::Cpu).is_ok());
    }
}
