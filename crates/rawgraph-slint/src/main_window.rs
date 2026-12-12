//! Where the main window opens: maximized the first time, afterwards the way it was left.
//!
//! `MainWindowState` is what `layout.json` remembers. `decide` turns it and the connected displays into a
//! `Placement` (pure, tested below). The only other rules:
//! * Nothing saved (first start): maximized, on the display the system picks.
//! * Maximized: maximized on the saved display when it is still connected, else on the primary display. The window's
//!   normal rectangle is moved onto that display first, so the system maximizes it there and un-maximizing later
//!   gives back the size the user had.
//! * Fullscreen is restored as Maximized: starting in fullscreen would surprise (F11 still works).
//! * Normal: the saved position and size when at least half of the rectangle lies on connected displays, else
//!   centred at 80 % on the primary display.
//!
//! Only the main window moves here; the output windows keep the rule of `workspaces.rs` (never on the main
//! window's display).

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, PhysicalPosition, PhysicalSize};

use crate::display_profile::{self, MonitorInfo};
use crate::layout::LayoutState;
use crate::{MainWindow, TitleState};

/// How the main window stood when it was last closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowMode {
    Normal,
    Maximized,
    Fullscreen,
}

/// The main window as `layout.json` stores it. `position` and `size` (physical px) are always the NORMAL
/// (restored) rectangle, also while the window is maximized or fullscreen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MainWindowState {
    pub state: WindowMode,
    /// Device path of the display the window was on (`display_id`), where the platform names displays.
    #[serde(default)]
    pub display: Option<String>,
    pub position: [i32; 2],
    pub size: [u32; 2],
}

/// A window rectangle in physical px.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub pos: [i32; 2],
    pub size: [u32; 2],
}

/// What to do with the window at start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Maximize. `normal`: the restored rectangle to give the window first (it also picks the display);
    /// `None`: leave the window where the system puts it.
    Maximized { normal: Option<Geometry> },
    /// A normal window at this rectangle.
    Normal(Geometry),
}

impl MainWindowState {
    pub fn geometry(&self) -> Geometry {
        Geometry { pos: self.position, size: self.size }
    }

    /// A file may come from an edited build: an empty rectangle is not a window.
    pub fn is_valid(&self) -> bool {
        self.size[0] > 0 && self.size[1] > 0
    }
}

/// The identity of a display in the saved state: its device path, else the system's display name
/// (the same idea as `workspace_model::DisplayRef::device`).
pub fn display_id(m: &MonitorInfo) -> String {
    m.device.clone().unwrap_or_else(|| m.id.clone())
}

fn primary(monitors: &[MonitorInfo]) -> Option<&MonitorInfo> {
    monitors.iter().find(|m| m.primary).or_else(|| monitors.first())
}

/// 80 % of the display, centred on it.
pub fn default_normal(m: &MonitorInfo) -> Geometry {
    let (w, h) = (m.rect[2].max(0) as u32, m.rect[3].max(0) as u32);
    let size = [w / 5 * 4, h / 5 * 4];
    Geometry { pos: [m.rect[0] + (w - size[0]) as i32 / 2, m.rect[1] + (h - size[1]) as i32 / 2], size }
}

fn area(g: Geometry) -> u64 {
    u64::from(g.size[0]) * u64::from(g.size[1])
}

/// Pixels of `g` that lie on the display rectangle `r` (x, y, width, height).
fn area_on(g: Geometry, r: [i32; 4]) -> u64 {
    let (x, y) = (i64::from(g.pos[0]), i64::from(g.pos[1]));
    let w = (x + i64::from(g.size[0])).min(i64::from(r[0]) + i64::from(r[2])) - x.max(i64::from(r[0]));
    let h = (y + i64::from(g.size[1])).min(i64::from(r[1]) + i64::from(r[3])) - y.max(i64::from(r[1]));
    (w.max(0) * h.max(0)) as u64
}

/// More than half of `g` lies on the rectangles `rects`.
fn mostly_on<'a>(g: Geometry, rects: impl Iterator<Item = &'a [i32; 4]>) -> bool {
    let seen: u64 = rects.map(|r| area_on(g, *r)).sum();
    area(g) > 0 && seen * 2 > area(g)
}

/// Placement of the main window at start from the saved state and the connected displays (`monitors` is empty
/// where the platform cannot list them: nothing can be checked then, the saved rectangle stands).
pub fn decide(saved: Option<&MainWindowState>, monitors: &[MonitorInfo]) -> Placement {
    let Some(s) = saved.filter(|s| s.is_valid()) else {
        return Placement::Maximized { normal: None };
    };
    let g = s.geometry();
    match s.state {
        WindowMode::Normal => match primary(monitors) {
            Some(p) if !mostly_on(g, monitors.iter().map(|m| &m.rect)) => Placement::Normal(default_normal(p)),
            _ => Placement::Normal(g),
        },
        WindowMode::Maximized | WindowMode::Fullscreen => {
            let target = s.display.as_deref().and_then(|d| monitors.iter().find(|m| display_id(m) == d)).or_else(|| primary(monitors));
            let normal = target.map(|m| if mostly_on(g, std::iter::once(&m.rect)) { g } else { default_normal(m) });
            Placement::Maximized { normal }
        }
    }
}

/// The state to remember after a look at the window. `now` is its current rectangle. While it is maximized or
/// fullscreen the rectangle is the display's, so the last normal one is kept (`prev`; without one, 80 % of
/// the window's display) for un-maximizing later.
pub fn next_state(prev: Option<&MainWindowState>, mode: WindowMode, display: Option<String>, now: Geometry, monitors: &[MonitorInfo]) -> MainWindowState {
    let g = if mode == WindowMode::Normal {
        now
    } else if let Some(p) = prev.filter(|p| p.is_valid()) {
        p.geometry()
    } else {
        display
            .as_deref()
            .and_then(|d| monitors.iter().find(|m| display_id(m) == d))
            .or_else(|| primary(monitors))
            .map_or(now, default_normal)
    };
    MainWindowState { state: mode, display, position: g.pos, size: g.size }
}

// ------------------------------------------------------------------ the window itself

/// Set once the window has had time to take its restored state; before that nothing is recorded (the first
/// look at a window that is not shown yet would overwrite the saved state with the preferred size).
pub type Armed = Rc<Cell<bool>>;

fn apply(ui: &MainWindow, placement: Placement) {
    let w = ui.window();
    // The position comes first: moving to a display of another scale resizes the window (as in workspaces.rs).
    let set_rect = |g: Geometry| {
        w.set_position(PhysicalPosition::new(g.pos[0], g.pos[1]));
        w.set_size(PhysicalSize::new(g.size[0], g.size[1]));
    };
    match placement {
        Placement::Normal(g) => set_rect(g),
        Placement::Maximized { normal } => {
            if let Some(g) = normal {
                set_rect(g);
            }
            w.set_maximized(true);
            ui.global::<TitleState>().set_maximized(true);
        }
    }
}

fn settled(w: &slint::Window, placement: Placement) -> bool {
    match placement {
        Placement::Maximized { .. } => w.is_maximized(),
        Placement::Normal(g) => {
            let (p, s) = (w.position(), w.size());
            [p.x, p.y] == g.pos && [s.width, s.height] == g.size
        }
    }
}

/// Puts the main window where it was left (or maximizes it on the first start). Call before `ui.run()`: the
/// window is not shown yet, so the winit backend creates it with this state and the first frame is already
/// right. If the backend did not take it before the window existed, the first turn of the event loop applies
/// it again. Not for automated runs.
pub fn restore_at_start(ui: &MainWindow, saved: Option<&MainWindowState>, armed: &Armed) {
    let placement = decide(saved, &display_profile::monitors());
    apply(ui, placement);
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        if let Some(ui) = weak.upgrade() {
            if !settled(ui.window(), placement) {
                apply(&ui, placement);
            }
        }
    });
    let armed = armed.clone();
    slint::Timer::single_shot(Duration::from_millis(2000), move || armed.set(true));
}

/// The window as it is now, `None` while it is minimized or has no size yet.
fn snapshot(w: &slint::Window, prev: Option<&MainWindowState>) -> Option<MainWindowState> {
    if w.is_minimized() {
        return None;
    }
    let mode = if w.is_fullscreen() {
        WindowMode::Fullscreen
    } else if w.is_maximized() {
        WindowMode::Maximized
    } else {
        WindowMode::Normal
    };
    let (p, s) = (w.position(), w.size());
    if s.width == 0 || s.height == 0 {
        return None;
    }
    let monitors = display_profile::monitors();
    let display = display_profile::monitor_of_window(w).and_then(|id| monitors.iter().find(|m| m.id == id)).map(display_id);
    Some(next_state(prev, mode, display, Geometry { pos: [p.x, p.y], size: [s.width, s.height] }, &monitors))
}

/// Remembers the main window's state in `layout` and writes `layout.json` when it changed.
pub fn record(ui: &MainWindow, layout: &RefCell<LayoutState>, path: &Path, armed: &Armed) {
    if !armed.get() {
        return;
    }
    let Ok(mut l) = layout.try_borrow_mut() else { return };
    let Some(next) = snapshot(ui.window(), l.main_window.as_ref()) else { return };
    if l.main_window.as_ref() != Some(&next) {
        l.main_window = Some(next);
        l.save(path);
    }
}

/// Follows the window (state, display, normal rectangle) twice a second, except while a mouse button is held
/// (a move or resize is under way). The timer must be kept alive.
pub fn install_tracker(ui: &MainWindow, layout: Rc<RefCell<LayoutState>>, path: std::path::PathBuf, armed: Armed) -> slint::Timer {
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        if display_profile::mouse_down() {
            return;
        }
        if let Some(ui) = weak.upgrade() {
            record(&ui, &layout, &path, &armed);
        }
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(id: &str, primary: bool, rect: [i32; 4]) -> MonitorInfo {
        MonitorInfo { id: id.into(), name: id.into(), rect, primary, device: Some(format!("path-{id}")) }
    }

    fn two() -> Vec<MonitorInfo> {
        vec![monitor("A", true, [0, 0, 1920, 1080]), monitor("B", false, [1920, 0, 2560, 1440])]
    }

    fn saved(mode: WindowMode, display: Option<&str>, pos: [i32; 2], size: [u32; 2]) -> MainWindowState {
        MainWindowState { state: mode, display: display.map(str::to_owned), position: pos, size }
    }

    #[test]
    fn first_start_is_maximized_where_the_system_puts_it() {
        assert_eq!(decide(None, &two()), Placement::Maximized { normal: None });
        assert_eq!(decide(None, &[]), Placement::Maximized { normal: None });
        // An empty rectangle is no saved state.
        let broken = saved(WindowMode::Normal, None, [0, 0], [0, 0]);
        assert_eq!(decide(Some(&broken), &two()), Placement::Maximized { normal: None });
    }

    #[test]
    fn maximized_goes_to_its_saved_display() {
        let m = two();
        let s = saved(WindowMode::Maximized, Some("path-B"), [2000, 100], [1400, 860]);
        assert_eq!(decide(Some(&s), &m), Placement::Maximized { normal: Some(Geometry { pos: [2000, 100], size: [1400, 860] }) });
        // Its normal rectangle lay on the other display: it is brought to B.
        let s = saved(WindowMode::Maximized, Some("path-B"), [100, 100], [1400, 860]);
        assert_eq!(decide(Some(&s), &m), Placement::Maximized { normal: Some(default_normal(&m[1])) });
    }

    #[test]
    fn maximized_on_a_missing_display_falls_back_to_the_primary() {
        let m = two();
        let s = saved(WindowMode::Maximized, Some("path-gone"), [5000, 100], [1400, 860]);
        assert_eq!(decide(Some(&s), &m), Placement::Maximized { normal: Some(default_normal(&m[0])) });
        // No display remembered: the primary one as well.
        let s = saved(WindowMode::Maximized, None, [5000, 100], [1400, 860]);
        assert_eq!(decide(Some(&s), &m), Placement::Maximized { normal: Some(default_normal(&m[0])) });
        // Displays cannot be listed: maximize where the system puts it.
        assert_eq!(decide(Some(&s), &[]), Placement::Maximized { normal: None });
    }

    #[test]
    fn fullscreen_comes_back_maximized() {
        let m = two();
        let s = saved(WindowMode::Fullscreen, Some("path-A"), [100, 100], [1400, 860]);
        assert_eq!(decide(Some(&s), &m), Placement::Maximized { normal: Some(Geometry { pos: [100, 100], size: [1400, 860] }) });
    }

    #[test]
    fn normal_off_screen_is_centred_on_the_primary() {
        let m = two();
        let primary_default = Placement::Normal(Geometry { pos: [192, 108], size: [1536, 864] });
        for pos in [[9000, 9000], [-1000, 0], [0, -900]] {
            let s = saved(WindowMode::Normal, Some("path-gone"), pos, [1400, 860]);
            assert_eq!(decide(Some(&s), &m), primary_default, "{pos:?}");
        }
        // The primary is not the first listed display.
        let rev = [m[1].clone(), m[0].clone()];
        let s = saved(WindowMode::Normal, None, [9000, 9000], [1400, 860]);
        assert_eq!(decide(Some(&s), &rev), primary_default);
    }

    #[test]
    fn normal_on_screen_is_exact() {
        let m = two();
        let g = Geometry { pos: [-300, 40], size: [1400, 860] };
        let s = saved(WindowMode::Normal, Some("path-A"), g.pos, g.size);
        // 1100 of 1400 px lie on A.
        assert_eq!(decide(Some(&s), &m), Placement::Normal(g));
        // Across both displays counts as on screen.
        let across = saved(WindowMode::Normal, None, [1200, 100], [1400, 860]);
        assert_eq!(decide(Some(&across), &m), Placement::Normal(Geometry { pos: [1200, 100], size: [1400, 860] }));
        // Displays cannot be listed: nothing to check.
        assert_eq!(decide(Some(&s), &[]), Placement::Normal(g));
    }

    #[test]
    fn exactly_half_is_not_enough() {
        let m = [monitor("A", true, [0, 0, 1000, 1000])];
        let s = saved(WindowMode::Normal, None, [-500, 0], [1000, 1000]);
        assert_eq!(decide(Some(&s), &m), Placement::Normal(default_normal(&m[0])));
    }

    #[test]
    fn default_rectangle_is_80_percent_centred() {
        let b = monitor("B", false, [1920, 0, 2560, 1440]);
        assert_eq!(default_normal(&b), Geometry { pos: [1920 + 256, 144], size: [2048, 1152] });
    }

    #[test]
    fn normal_geometry_is_tracked_and_kept_while_maximized() {
        let m = two();
        let now = Geometry { pos: [10, 20], size: [1000, 700] };
        let a = next_state(None, WindowMode::Normal, Some("path-A".into()), now, &m);
        assert_eq!(a, saved(WindowMode::Normal, Some("path-A"), [10, 20], [1000, 700]));
        // Maximized: the display's own rectangle is not remembered, the last normal one is.
        let full = Geometry { pos: [0, 0], size: [1920, 1080] };
        let b = next_state(Some(&a), WindowMode::Maximized, Some("path-A".into()), full, &m);
        assert_eq!((b.state, b.position, b.size), (WindowMode::Maximized, [10, 20], [1000, 700]));
        let c = next_state(Some(&b), WindowMode::Fullscreen, Some("path-A".into()), full, &m);
        assert_eq!((c.state, c.position, c.size), (WindowMode::Fullscreen, [10, 20], [1000, 700]));
        // Back to normal: the new rectangle wins.
        let d = next_state(Some(&c), WindowMode::Normal, None, now, &m);
        assert_eq!(d.state, WindowMode::Normal);
    }

    #[test]
    fn first_start_maximized_remembers_a_sensible_normal_size() {
        let m = two();
        let full = Geometry { pos: [1920, 0], size: [2560, 1440] };
        let s = next_state(None, WindowMode::Maximized, Some("path-B".into()), full, &m);
        assert_eq!(s.geometry(), default_normal(&m[1]));
        // Unknown display: the primary one.
        let s = next_state(None, WindowMode::Maximized, None, full, &m);
        assert_eq!(s.geometry(), default_normal(&m[0]));
        // Nothing to go by: the current rectangle.
        let s = next_state(None, WindowMode::Maximized, None, full, &[]);
        assert_eq!(s.geometry(), full);
    }
}
