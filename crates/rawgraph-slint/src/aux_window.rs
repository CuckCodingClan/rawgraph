//! Output windows (clean feed, detached viewer, Scopes window) are parts of RawGraph, not apps of their own:
//! no taskbar / Alt+Tab entry, and the clean feed steps aside while the user works in another program
//! (egui parity: `with_taskbar(false)`, the feed hides on focus loss, the Dual Screen viewer stays).
use slint::winit_030::WinitWindowAccessor;

/// No taskbar button for `window`. Call after `show()` (the native window exists only then). Windows only;
/// elsewhere the window manager decides.
pub fn skip_taskbar(window: &slint::Window) {
    #[cfg(windows)]
    {
        use slint::winit_030::winit::platform::windows::WindowExtWindows;
        window.with_winit_window(|w| w.set_skip_taskbar(true));
    }
    #[cfg(not(windows))]
    let _ = window;
}

/// Whether `window` has the keyboard focus.
pub fn focused(window: &slint::Window) -> bool {
    window.with_winit_window(|w| w.has_focus()).unwrap_or(false)
}

/// Shows or hides the native window without closing it (it keeps its display, size and fullscreen state).
pub fn set_visible(window: &slint::Window, visible: bool) {
    window.with_winit_window(|w| w.set_visible(visible));
}

/// The feed is shown while any RawGraph window is focused. `away` counts the polls without focus, so a focus
/// change between two of our own windows (one poll without either) does not make the feed blink.
pub fn feed_visible(app_focused: bool, away: &mut u8) -> bool {
    if app_focused {
        *away = 0;
        true
    } else {
        *away = away.saturating_add(1);
        *away < 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_feed_hides_only_after_focus_stayed_away() {
        let mut away = 0;
        assert!(feed_visible(true, &mut away));
        assert!(feed_visible(false, &mut away), "one poll without focus: switching between our own windows");
        assert!(!feed_visible(false, &mut away), "another program has the focus");
        assert!(!feed_visible(false, &mut away));
        assert!(feed_visible(true, &mut away), "back in RawGraph: the feed returns at once");
    }
}
