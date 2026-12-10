//! Start window (#128): logo, name, build and the current start stage, on screen before the GPU, the
//! library and the main window are touched.
//!
//! Why a helper process: the main thread is blocked for a long time by the setup in `main` (adapter and
//! device request, library open, building the main window), so an in-process splash would not repaint,
//! and Slint fixes the backend with the first window it creates, while `select_backend` still has to pick
//! the wgpu device for the main window afterwards. So the splash is a second instance of this executable
//! (`--splash-child`) with its own event loop and the software renderer. The main process writes one
//! stage text per line to its stdin; closing stdin (finish, drop, or a crash of the main process) closes
//! the splash. Nothing here can block or fail the start: a splash that cannot be spawned is just absent.
use std::cell::RefCell;
use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

use slint::winit_030::{winit::dpi::PhysicalPosition, WinitWindowAccessor};
use slint::ComponentHandle;

use crate::{build_info, MainWindow, SplashWindow};

/// First argument of the splash helper process.
const CHILD_FLAG: &str = "--splash-child";

/// The real stages of the start, in the order `main` reaches them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Starting,
    Library,
    Gpu,
    Editor,
    Project,
}

impl Stage {
    pub fn text(self) -> &'static str {
        match self {
            Self::Starting => "Starting RawGraph",
            Self::Library => "Opening library",
            Self::Gpu => "Starting GPU",
            Self::Editor => "Preparing editor",
            Self::Project => "Opening last project",
        }
    }

    #[cfg(test)]
    const ALL: [Stage; 5] = [Self::Starting, Self::Library, Self::Gpu, Self::Editor, Self::Project];
}

/// Whether this run shows the start window. Automated runs never do: `--screenshot` (the capture must
/// show the editor only), every benchmark flag (`--bench...`, e.g. #129's `--bench-*`) and every dump flag
/// (`--dump...`), and the helper process itself. `args` are the arguments after the program name.
pub fn splash_wanted(args: &[OsString]) -> bool {
    !args.iter().any(|a| {
        let a = a.to_string_lossy();
        a.starts_with("--screenshot") || a.starts_with("--bench") || a.starts_with("--dump") || a == CHILD_FLAG
    })
}

/// Whether this process is the splash helper.
pub fn is_child(args: &[OsString]) -> bool {
    args.first().is_some_and(|a| a.as_os_str() == CHILD_FLAG)
}

/// Window origin that centres a `window`-sized window on a monitor (physical pixels).
fn centred(monitor_pos: (i32, i32), monitor_size: (u32, u32), window: (u32, u32)) -> (i32, i32) {
    let offset = |monitor: u32, window: u32| ((i64::from(monitor) - i64::from(window)) / 2) as i32;
    (monitor_pos.0 + offset(monitor_size.0, window.0), monitor_pos.1 + offset(monitor_size.1, window.1))
}

/// Centres the splash on its monitor and keeps it out of the taskbar. Needs the native window (called
/// from the first turn of the event loop); a platform that places windows itself (Wayland) ignores it.
fn place(window: &slint::Window) {
    window.with_winit_window(|w| {
        if let Some(m) = w.current_monitor().or_else(|| w.primary_monitor()) {
            let size = w.outer_size();
            let (x, y) = centred((m.position().x, m.position().y), (m.size().width, m.size().height), (size.width, size.height));
            w.set_outer_position(PhysicalPosition::new(x, y));
        }
    });
    crate::aux_window::skip_taskbar(window);
}

/// Body of the helper process: shows the splash until stdin closes; every stdin line is a stage text.
pub fn run_child() -> Result<(), Box<dyn std::error::Error>> {
    // Fast start-up beats a GPU context here; failing to select leaves Slint's default backend.
    let _ = slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select();
    let ui = SplashWindow::new()?;
    ui.set_build_text(build_info::short().into());
    ui.set_stage_text(Stage::Starting.text().into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines().map_while(Result::ok) {
            if !line.is_empty() {
                let _ = weak.upgrade_in_event_loop(move |ui| ui.set_stage_text(line.into()));
            }
        }
        // The parent finished (or died): leave.
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
    });
    let placer = ui.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        if let Some(ui) = placer.upgrade() {
            place(ui.window());
        }
    });
    ui.run()?;
    Ok(())
}

/// The running splash (or nothing, for automated runs and when the helper could not be started).
pub struct Splash {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
}

impl Splash {
    /// Starts the helper unless the arguments ask for an automated run.
    pub fn start(args: &[OsString]) -> Self {
        let inert = Self { child: None, stdin: None };
        if !splash_wanted(args) {
            return inert;
        }
        match spawn() {
            Ok((child, stdin)) => Self { child: Some(child), stdin: Some(stdin) },
            Err(e) => {
                eprintln!("rawgraph-slint: no start window ({e})");
                inert
            }
        }
    }

    /// Shows what the start is doing now.
    pub fn stage(&mut self, stage: Stage) {
        let Some(pipe) = self.stdin.as_mut() else { return };
        if writeln!(pipe, "{}", stage.text()).and_then(|()| pipe.flush()).is_err() {
            self.stdin = None;
        }
    }

    /// Closes the start window (also on drop, so an early error return does not leave it open).
    pub fn finish(&mut self) {
        self.stdin = None;
        if let Some(mut child) = self.child.take() {
            // Reap it without blocking the UI thread.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

impl Drop for Splash {
    fn drop(&mut self) {
        self.finish();
    }
}

fn spawn() -> std::io::Result<(Child, ChildStdin)> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg(CHILD_FLAG).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: never a console flash for the helper.
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn()?;
    match child.stdin.take() {
        Some(stdin) => Ok((child, stdin)),
        None => {
            let _ = child.kill();
            Err(std::io::Error::other("no pipe to the start window"))
        }
    }
}

/// Closes `splash` once the main window has drawn its first frame (the splash never leaves a gap). If the
/// renderer takes no notifier, or never draws (a window started minimised), a timer closes it instead.
/// Call before `ui.run()`.
pub fn close_on_first_frame(splash: Splash, ui: &MainWindow) {
    let cell = Rc::new(RefCell::new(Some(splash)));
    let on_frame = cell.clone();
    let armed = ui
        .window()
        .set_rendering_notifier(move |state, _| {
            if matches!(state, slint::RenderingState::AfterRendering) {
                let _ = on_frame.borrow_mut().take();
            }
        })
        .is_ok();
    let wait = if armed { Duration::from_secs(10) } else { Duration::ZERO };
    slint::Timer::single_shot(wait, move || {
        let _ = cell.borrow_mut().take();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn normal_starts_show_the_splash() {
        assert!(splash_wanted(&args(&[])));
        assert!(splash_wanted(&args(&["--data-dir", "/tmp/x", "--workspace", "dual"])));
    }

    #[test]
    fn automated_runs_skip_the_splash() {
        assert!(!splash_wanted(&args(&["--screenshot", "out.png"])));
        assert!(!splash_wanted(&args(&["--data-dir", "d", "--screenshot", "out.png"])));
        assert!(!splash_wanted(&args(&["--bench"])));
        assert!(!splash_wanted(&args(&["--bench-render", "--data-dir", "d"])));
        assert!(!splash_wanted(&args(&["--dump-frame", "f.png"])));
        assert!(!splash_wanted(&args(&["--dump"])));
        assert!(!splash_wanted(&args(&[CHILD_FLAG])));
    }

    #[test]
    fn the_helper_is_recognised_by_its_first_argument() {
        assert!(is_child(&args(&[CHILD_FLAG])));
        assert!(!is_child(&args(&[])));
        assert!(!is_child(&args(&["--data-dir", CHILD_FLAG])));
    }

    #[test]
    fn stage_texts_are_short_plain_single_lines() {
        let mut seen = Vec::new();
        for s in Stage::ALL {
            let t = s.text();
            assert!(!t.is_empty() && t.len() <= 32, "{t}");
            assert!(t.is_ascii() && !t.contains('\n') && t == t.trim(), "{t:?} must be one plain line (it is sent over a pipe)");
            assert!(!seen.contains(&t), "{t} is used twice");
            seen.push(t);
        }
        assert_eq!(Stage::Gpu.text(), "Starting GPU");
        assert_eq!(Stage::Library.text(), "Opening library");
        assert_eq!(Stage::Editor.text(), "Preparing editor");
    }

    #[test]
    fn the_splash_is_centred_on_its_monitor() {
        assert_eq!(centred((0, 0), (1920, 1080), (420, 240)), (750, 420));
        // A second monitor to the left of the primary one (negative origin).
        assert_eq!(centred((-2560, 0), (2560, 1440), (420, 240)), (-2560 + 1070, 600));
        // Window larger than the monitor: no overflow, just a negative offset.
        assert_eq!(centred((0, 0), (300, 200), (420, 240)), (-60, -20));
    }

    #[test]
    fn the_splash_window_is_in_the_ui_sources() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        let text = std::fs::read_to_string(dir.join("splash.slint")).unwrap();
        assert!(text.contains("no-frame: true"));
        assert!(text.contains("rawgraph.svg"));
    }
}
