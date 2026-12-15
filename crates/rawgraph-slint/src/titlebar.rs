//! The frameless main window's caption (ui/titlebar.slint): drag, maximise, minimise, close, the resize borders,
//! full screen (F11) and the keyboard stepping of the open top menu. The decisions are pure functions (tested
//! below); the window calls go through winit (`WinitWindowAccessor`, Slint's `unstable-winit-030`).

use std::cell::Cell;
use std::time::{Duration, Instant};

use slint::winit_030::winit::window::ResizeDirection;
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Model};

use crate::{MainWindow, TitleState};

/// Two presses on the empty bar this close together are a double-click (Windows' default is 500 ms).
const DOUBLE_CLICK: Duration = Duration::from_millis(450);
/// Full screen: the pointer within this many logical px of the top edge reveals the bar.
const PEEK_EDGE: f32 = 4.0;
/// Full screen: the bar stays shown while the pointer is above this y (bar height + its line).
const PEEK_KEEP: f32 = 33.0;

thread_local! {
    static LAST_PRESS: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// True when a press `since_last` after the previous one is the second of a double-click.
pub fn is_double_click(since_last: Option<Duration>) -> bool {
    since_last.is_some_and(|d| d <= DOUBLE_CLICK)
}

/// The resize edge index of ui/titlebar.slint (0 N, 1 S, 2 E, 3 W, 4 NE, 5 NW, 6 SE, 7 SW) as a winit direction.
pub fn edge_direction(edge: i32) -> Option<ResizeDirection> {
    Some(match edge {
        0 => ResizeDirection::North,
        1 => ResizeDirection::South,
        2 => ResizeDirection::East,
        3 => ResizeDirection::West,
        4 => ResizeDirection::NorthEast,
        5 => ResizeDirection::NorthWest,
        6 => ResizeDirection::SouthEast,
        7 => ResizeDirection::SouthWest,
        _ => return None,
    })
}

/// Next row of the open menu for the arrow keys. `selectable[i]` is false for separators and disabled rows.
/// `current` is -1 when no row is highlighted; `dir` is +1 (down) or -1 (up). Wraps; -1 when nothing is selectable.
pub fn menu_step(selectable: &[bool], current: i32, dir: i32) -> i32 {
    let n = selectable.len() as i32;
    if n == 0 || !selectable.iter().any(|s| *s) {
        return -1;
    }
    let dir = if dir < 0 { -1 } else { 1 };
    let mut i = if current < 0 || current >= n { if dir > 0 { -1 } else { n } } else { current };
    for _ in 0..n {
        i = (i + dir).rem_euclid(n);
        if selectable[i as usize] {
            return i;
        }
    }
    -1
}

/// Full screen: whether the bar is shown as an overlay after the pointer moved to logical `y`.
pub fn peek_after_move(y: f32, peek: bool, menu_open: bool) -> bool {
    if y <= PEEK_EDGE {
        true
    } else if y > PEEK_KEEP && !menu_open {
        false
    } else {
        peek
    }
}

/// Full screen state after F11 / the View item: `(fullscreen, peek)`. Leaving always hides the overlay.
pub fn toggled_fullscreen(fullscreen: bool) -> (bool, bool) {
    (!fullscreen, false)
}

fn toggle_maximized(ui: &MainWindow) {
    if ui.window().is_fullscreen() {
        return;
    }
    let maximized = !ui.window().is_maximized();
    ui.window().set_maximized(maximized);
    ui.global::<TitleState>().set_maximized(maximized);
}

/// F11, the View > Full screen item and Esc.
pub fn toggle_fullscreen(ui: &MainWindow) {
    let state = ui.global::<TitleState>();
    let (fullscreen, peek) = toggled_fullscreen(state.get_fullscreen());
    ui.window().set_fullscreen(fullscreen);
    state.set_fullscreen(fullscreen);
    state.set_peek(peek);
}

/// Runs the window's close request (same path as the X button of a framed window: `on_close_requested` in
/// main.rs flushes the project, stops a running rename, shuts the clean feed down). One event-loop turn later,
/// so the window is not closed from inside one of its own callbacks.
pub fn request_close(ui: &MainWindow) {
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(0), move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
            // The close handler hid the window (it stays shown while a rename is being stopped): end the
            // application, also when a detached Scopes / viewer window would keep the loop alive.
            if !ui.window().is_visible() {
                let _ = slint::quit_event_loop();
            }
        }
    });
}

/// Pointer moved (logical y, from the winit event hook in file_drop.rs): reveals / hides the bar in full screen.
pub fn cursor_moved(ui: &MainWindow, y: f32) {
    let state = ui.global::<TitleState>();
    if !state.get_fullscreen() {
        return;
    }
    let peek = peek_after_move(y, state.get_peek(), ui.get_open_menu() >= 0);
    if peek != state.get_peek() {
        state.set_peek(peek);
    }
}

/// The window was resized, snapped, maximised or put in full screen by the system (Win+Arrow, double-click on a
/// native edge, Alt+Enter): copy the real state, so the buttons, the borders and the bar follow.
pub fn sync(ui: &MainWindow, window: &slint::Window) {
    let Some((maximized, fullscreen)) = window.with_winit_window(|w| (w.is_maximized(), w.fullscreen().is_some())) else { return };
    let state = ui.global::<TitleState>();
    if state.get_maximized() != maximized {
        state.set_maximized(maximized);
    }
    if state.get_fullscreen() != fullscreen {
        state.set_fullscreen(fullscreen);
        state.set_peek(false);
    }
}

pub fn install(ui: &MainWindow) {
    let state = ui.global::<TitleState>();
    state.on_drag({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let now = Instant::now();
            let double = is_double_click(LAST_PRESS.with(|l| l.get()).map(|t| now.duration_since(t)));
            LAST_PRESS.with(|l| l.set(if double { None } else { Some(now) }));
            if double {
                toggle_maximized(&ui);
            } else if !ui.window().is_fullscreen() {
                // The native move loop starts here; it also gives Windows Snap (drag to an edge) for free.
                let _ = ui.window().with_winit_window(|w| w.drag_window());
            }
        }
    });
    state.on_toggle_max({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                toggle_maximized(&ui);
            }
        }
    });
    state.on_minimize({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.window().set_minimized(true);
            }
        }
    });
    state.on_close({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                request_close(&ui);
            }
        }
    });
    state.on_resize({
        let weak = ui.as_weak();
        move |edge| {
            let (Some(ui), Some(direction)) = (weak.upgrade(), edge_direction(edge)) else { return };
            let _ = ui.window().with_winit_window(|w| w.drag_resize_window(direction));
        }
    });
    state.on_toggle_fullscreen({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                toggle_fullscreen(&ui);
            }
        }
    });
    state.on_menu_step({
        let weak = ui.as_weak();
        move |menu, row, dir| {
            let Some(ui) = weak.upgrade() else { return -1 };
            let Some(menu) = usize::try_from(menu).ok().and_then(|i| ui.get_menus().row_data(i)) else { return -1 };
            let selectable: Vec<bool> = menu.entries.iter().map(|e| e.enabled && !e.separator).collect();
            menu_step(&selectable, row, dir)
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_click_needs_a_recent_previous_press() {
        assert!(!is_double_click(None));
        assert!(is_double_click(Some(Duration::from_millis(200))));
        assert!(!is_double_click(Some(Duration::from_millis(900))));
    }

    #[test]
    fn every_edge_has_a_direction() {
        for edge in 0..8 {
            assert!(edge_direction(edge).is_some(), "edge {edge}");
        }
        assert!(edge_direction(8).is_none() && edge_direction(-1).is_none());
        assert!(matches!(edge_direction(0), Some(ResizeDirection::North)));
        assert!(matches!(edge_direction(7), Some(ResizeDirection::SouthWest)));
    }

    #[test]
    fn menu_step_skips_separators_and_wraps() {
        // rows: 0 item, 1 separator, 2 item, 3 disabled
        let rows = [true, false, true, false];
        assert_eq!(menu_step(&rows, -1, 1), 0);
        assert_eq!(menu_step(&rows, 0, 1), 2);
        assert_eq!(menu_step(&rows, 2, 1), 0, "wraps past the disabled last row");
        assert_eq!(menu_step(&rows, -1, -1), 2, "Up with nothing highlighted starts at the end");
        assert_eq!(menu_step(&rows, 0, -1), 2);
        assert_eq!(menu_step(&rows, 2, -1), 0);
        assert_eq!(menu_step(&[false, false], -1, 1), -1);
        assert_eq!(menu_step(&[], 0, 1), -1);
        assert_eq!(menu_step(&[true], 0, 1), 0);
    }

    #[test]
    fn the_bar_peeks_at_the_top_edge_and_hides_below_it() {
        assert!(peek_after_move(0.0, false, false));
        assert!(peek_after_move(4.0, false, false));
        // Inside the bar: unchanged (shown stays shown, hidden stays hidden).
        assert!(peek_after_move(20.0, true, false));
        assert!(!peek_after_move(20.0, false, false));
        // Below the bar: hides, unless a menu is open.
        assert!(!peek_after_move(300.0, true, false));
        assert!(peek_after_move(300.0, true, true));
    }

    #[test]
    fn toggling_full_screen_flips_and_hides_the_overlay() {
        assert_eq!(toggled_fullscreen(false), (true, false));
        assert_eq!(toggled_fullscreen(true), (false, false));
    }

    /// #155: the five panel toggles have 20 px icons and show their names from a fixed window width on;
    /// the Clean feed button stays icon-only. The rule lives in ui/titlebar.slint, so check its source.
    #[test]
    fn panel_toggles_are_labelled_on_wide_windows_only() {
        let src = include_str!("../ui/titlebar.slint");
        let rule = src.lines().find(|l| l.contains("property <bool> toggle-labels:")).expect("toggle-labels rule");
        let px: f32 = rule
            .split(">=")
            .nth(1)
            .and_then(|r| r.trim().strip_suffix("px;"))
            .and_then(|n| n.trim().parse().ok())
            .expect("threshold like `root.width >= 1400px;`");
        assert!((1200.0..=1500.0).contains(&px), "threshold {px} px");
        for name in ["Gallery", "Controls", "Metadata", "Scopes", "Timeline"] {
            let line = src.lines().find(|l| l.contains(&format!("tip: \"{name}\";"))).unwrap_or_else(|| panic!("{name} toggle"));
            assert!(line.contains("labelled: root.toggle-labels;"), "{name} follows the width rule");
        }
        let feed = src.find("tip: \"Clean feed\";").expect("clean feed toggle");
        let feed_block: String = src[feed..].lines().take(4).collect();
        assert!(!feed_block.contains("labelled:"), "Clean feed stays icon-only");
        assert!(src.contains("property <length> icon-size: 20px;"), "20 px toggle icons");
    }
}
