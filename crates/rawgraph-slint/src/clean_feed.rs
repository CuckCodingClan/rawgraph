//! Clean feed window, its monitor selection and per-window colour profile.
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{CloseRequestResponse, ComponentHandle, ModelRc, PhysicalPosition, VecModel};

use crate::display_profile::{self, MonitorInfo, ProfileWatch};
use crate::layout::LayoutState;
use crate::workspace_model::WindowRole;
use crate::workspaces::{hub_close, hub_force, hub_open, hub_set_profile, hub_sync};
use crate::{CleanFeedWindow, FeedMonitor, MainWindow, Shared};

fn default_monitor<'a>(monitors: &'a [MonitorInfo], choices: &[(String, String, Option<&'static str>)]) -> Option<&'a MonitorInfo> {
    monitors.iter().find(|m| !m.primary && choices.iter().any(|(id, _, reason)| id == &m.id && reason.is_none()))
}

fn choices(ui: &MainWindow, monitors: &[MonitorInfo]) -> Vec<(String, String, Option<&'static str>)> {
    let main = display_profile::monitor_of_window(ui.window());
    let viewer = crate::workspaces::fullscreen_viewer_monitor();
    crate::workspace_model::occupied(monitors, main.as_deref(), viewer.as_deref(), None, None, WindowRole::CleanFeed)
}

struct Feed {
    window: CleanFeedWindow,
    watch: ProfileWatch,
    last_move: Rc<RefCell<Instant>>,
    /// Polls without any RawGraph window focused (see `aux_window::feed_visible`).
    away: u8,
    hidden: bool,
}

struct Controller {
    feed: Option<Feed>,
    ctx: Shared,
    ui: slint::Weak<MainWindow>,
    layout: Rc<RefCell<LayoutState>>,
    path: PathBuf,
}

type State = Rc<RefCell<Controller>>;
thread_local! { static ACTIVE: RefCell<Option<std::rc::Weak<RefCell<Controller>>>> = const { RefCell::new(None) }; }

pub fn shutdown() {
    ACTIVE.with(|active| {
        if let Some(state) = active.borrow().as_ref().and_then(std::rc::Weak::upgrade) { close(&state, false); }
    });
}

/// Runs `f` on the controller (None before `install`, or while it is borrowed).
fn with_state<R>(f: impl FnOnce(&Controller) -> R) -> Option<R> {
    let state = ACTIVE.with(|active| active.borrow().as_ref().and_then(std::rc::Weak::upgrade))?;
    let s = state.try_borrow().ok()?;
    Some(f(&s))
}

/// True while the clean feed window is open.
pub fn is_open() -> bool {
    with_state(|s| s.feed.is_some()).unwrap_or(false)
}

/// The display of the fullscreen clean feed, if open.
pub fn fullscreen_monitor() -> Option<String> {
    with_state(|s| s.feed.as_ref().and_then(|f| {
        let w = f.window.window();
        if w.is_fullscreen() { display_profile::monitor_of_window(w) } else { None }
    })).flatten()
}

/// The display the clean feed window really sits on, while it is open.
pub fn current_monitor() -> Option<String> {
    with_state(|s| s.feed.as_ref().and_then(|f| display_profile::monitor_of_window(f.window.window()))).flatten()
}

/// Opens the clean feed on display `id`: fullscreen, or (`fit` = size fraction of the display and cascade step; the
/// display is a stand-in, so nothing is remembered for the next start) a window on it.
pub fn open_on(id: &str, fullscreen: bool, fit: Option<(f32, u32)>) {
    if let Some(state) = ACTIVE.with(|active| active.borrow().as_ref().and_then(std::rc::Weak::upgrade)) {
        open_with(&state, id, Some(fullscreen), fit);
    }
}

/// Closes the clean feed for good (it does not come back at the next start).
pub fn close_feed() {
    if let Some(state) = ACTIVE.with(|active| active.borrow().as_ref().and_then(std::rc::Weak::upgrade)) {
        close(&state, true);
    }
}

/// Where a windowed clean feed has to go when it lies outside every display.
pub fn rescue_plan(monitors: &[MonitorInfo]) -> Option<crate::workspace_model::Rescue> {
    with_state(|s| s.feed.as_ref().and_then(|f| crate::workspaces::window_rescue(f.window.window(), monitors))).flatten()
}

pub fn apply_rescue(r: crate::workspace_model::Rescue) {
    with_state(|s| {
        if let Some(f) = &s.feed {
            crate::workspaces::apply_rescue(f.window.window(), r);
        }
    });
}

/// Its display changed position or resolution but is still the same one: a fullscreen feed is fitted to the new
/// bounds (fullscreen off, onto the display, fullscreen on); a windowed feed stays where it is.
pub fn follow_display(m: &MonitorInfo) {
    with_state(|s| {
        if let Some(f) = &s.feed {
            let w = f.window.window();
            if w.is_fullscreen() {
                w.set_fullscreen(false);
                w.set_position(PhysicalPosition::new(m.rect[0], m.rect[1]));
                w.set_fullscreen(true);
            }
        }
    });
}

fn close(state: &State, persist: bool) {
    let mut s = state.borrow_mut();
    let was_open = s.feed.is_some();
    if let Some(feed) = s.feed.take() {
        let _ = feed.window.hide();
    }
    if was_open {
        hub_close(WindowRole::CleanFeed);
        hub_sync(&s.ctx);
    }
    if let Some(ui) = s.ui.upgrade() { ui.set_feed_open(false); }
    if persist {
        s.layout.borrow_mut().clean_feed_monitor = None;
        s.layout.borrow().save(&s.path);
    }
}

fn open(state: &State, id: &str) {
    open_with(state, id, None, None);
}

/// `fullscreen`: `None` = the rule of the menu (a chosen or non-primary display is fullscreen).
fn open_with(state: &State, id: &str, fullscreen: Option<bool>, fit: Option<(f32, u32)>) {
    let monitors = display_profile::monitors();
    let ui = state.borrow().ui.upgrade();
    let rows = ui.as_ref().map(|ui| choices(ui, &monitors)).unwrap_or_default();
    // Workspace restoration has its own placement rules; only direct menu choices are filtered here.
    let chosen = if id.is_empty() { default_monitor(&monitors, &rows) } else { monitors.iter().find(|m| m.id == id) };
    if fullscreen.is_none() && (chosen.is_none() || chosen.is_some_and(|m| rows.iter().any(|(id, _, reason)| id == &m.id && reason.is_some()))) {
        if let Some(ui) = ui { ui.set_status("No free display (connect another one)".into()); }
        return;
    }
    if !id.is_empty() && chosen.is_none() {
        if let Some(ui) = state.borrow().ui.upgrade() { ui.set_status("Clean feed display is unavailable".into()); }
        return;
    }
    close(state, false);
    let Ok(window) = CleanFeedWindow::new() else { return };
    let last_move = Rc::new(RefCell::new(Instant::now()));
    window.on_activity({
        let (last_move, weak) = (last_move.clone(), window.as_weak());
        move || { *last_move.borrow_mut() = Instant::now(); if let Some(w) = weak.upgrade() { w.set_cursor_hidden(false); } }
    });
    window.on_close_feed({ let state = Rc::downgrade(state); move || { if let Some(s) = state.upgrade() { close(&s, true); } } });
    window.on_toggle_fullscreen({
        let weak = window.as_weak();
        move || { if let Some(w) = weak.upgrade() { w.window().set_fullscreen(!w.window().is_fullscreen()); } }
    });
    window.window().on_close_requested({
        let state = Rc::downgrade(state);
        move || { if let Some(s) = state.upgrade() { close(&s, true); } CloseRequestResponse::HideWindow }
    });
    if window.show().is_err() { return; }
    crate::aux_window::skip_taskbar(window.window());
    if let Some(m) = chosen {
        let w = window.window();
        let centre = |w: &slint::Window| {
            let size = w.size();
            w.set_position(PhysicalPosition::new(m.rect[0] + (m.rect[2] - size.width as i32) / 2, m.rect[1] + (m.rect[3] - size.height as i32) / 2));
        };
        if let Some((fraction, cascade)) = fit {
            let r = crate::workspace_model::centred_on(m, fraction, cascade);
            w.set_position(PhysicalPosition::new(r.pos[0], r.pos[1]));
            w.set_size(slint::PhysicalSize::new(r.size[0], r.size[1]));
        } else {
            // Moving to a display of another scale changes the window's size: centre again with the new size.
            centre(w);
            centre(w);
        }
        if fullscreen.unwrap_or(!id.is_empty() || !m.primary) { window.window().set_fullscreen(true); }
    }
    let (profile, note) = display_profile::profile_for_monitor(chosen.map_or("", |m| m.id.as_str()));
    if !note.is_empty() { eprintln!("clean feed display profile: {note}"); }
    let weak = window.as_weak();
    hub_open(WindowRole::CleanFeed, profile, move |image| { if let Some(window) = weak.upgrade() { window.set_photo(image); } });
    let mut s = state.borrow_mut();
    // A new listener wants a picture even though nothing else changed.
    hub_force(&s.ctx);
    // A stand-in window (the wanted display is not connected) is not remembered for the next start.
    if fit.is_none() {
        s.layout.borrow_mut().clean_feed_monitor = Some(if id.is_empty() { String::new() } else { id.to_owned() });
        s.layout.borrow().save(&s.path);
    }
    if let Some(ui) = s.ui.upgrade() { ui.set_feed_open(true); }
    s.feed = Some(Feed { window, watch: ProfileWatch::new(), last_move, away: 0, hidden: false });
}

/// Installs the UI callbacks and holds the window alive until the main window closes.
pub fn install(ui: &MainWindow, ctx: Shared, layout: Rc<RefCell<LayoutState>>, path: PathBuf) -> slint::Timer {
    // A stored workspace (start workspace or session) brings the clean feed back itself.
    let store = crate::workspace_model::WorkspaceStore::load(&path.with_file_name("workspaces.json"));
    let reopen = if store.session.is_some() || store.default.is_some() { None } else { layout.borrow().clean_feed_monitor.clone() };
    let state: State = Rc::new(RefCell::new(Controller { feed: None, ctx, ui: ui.as_weak(), layout, path }));
    ACTIVE.with(|active| *active.borrow_mut() = Some(Rc::downgrade(&state)));
    ui.on_feed_menu({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let monitors = display_profile::monitors();
                let choices = choices(&ui, &monitors);
                let current = current_monitor();
                ui.set_feed_default_enabled(default_monitor(&monitors, &choices).is_some());
                ui.set_feed_has_free(choices.iter().any(|(_, _, reason)| reason.is_none()));
                let rows = monitors.into_iter().zip(choices).map(|(m, (_, _, reason))| FeedMonitor {
                    current: current.as_deref() == Some(m.id.as_str()),
                    enabled: reason.is_none(),
                    note: reason.map_or_else(String::new, |r| format!(" · {r}")).into(),
                    id: m.id.into(),
                    label: format!("{} · {} × {}{}", m.name, m.rect[2], m.rect[3], if m.primary { " · primary" } else { "" }).into(),
                }).collect::<Vec<_>>();
                ui.set_feed_monitors(ModelRc::new(VecModel::from(rows)));
            }
        }
    });
    ui.on_feed_select({ let state = state.clone(); move |id| open(&state, id.as_str()) });
    ui.on_feed_close({ let state = state.clone(); move || close(&state, true) });
    if let Some(id) = reopen { open(&state, &id); }
    let timer = slint::Timer::default();
    let main = ui.as_weak();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
        let mut s = state.borrow_mut();
        let Some(feed) = &mut s.feed else { return };
        // Hidden while another program is in front (the feed is an output of RawGraph, not an app of its own).
        let app_focused = main.upgrade().is_some_and(|ui| crate::aux_window::focused(ui.window()))
            || crate::aux_window::focused(feed.window.window())
            || crate::workspaces::aux_focused();
        let visible = crate::aux_window::feed_visible(app_focused, &mut feed.away);
        if visible == feed.hidden {
            feed.hidden = !visible;
            crate::aux_window::set_visible(feed.window.window(), visible);
        }
        feed.window.set_cursor_hidden(feed.last_move.borrow().elapsed() >= Duration::from_secs(2));
        let profile = feed.watch.poll(feed.window.window());
        if let Some(profile) = profile {
            hub_set_profile(WindowRole::CleanFeed, profile);
            hub_sync(&s.ctx);
        }
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(id: &str, primary: bool) -> MonitorInfo {
        MonitorInfo { id: id.into(), name: id.into(), rect: [0, 0, 1920, 1080], primary, device: None }
    }

    #[test]
    fn default_prefers_free_non_primary() {
        let displays = vec![monitor("primary", true), monitor("secondary", false)];
        let free = crate::workspace_model::occupied(&displays, Some("primary"), None, None, None, WindowRole::CleanFeed);
        assert_eq!(default_monitor(&displays, &free).unwrap().id, "secondary");
        let blocked = crate::workspace_model::occupied(&displays, Some("primary"), Some("secondary"), None, None, WindowRole::CleanFeed);
        assert!(default_monitor(&displays, &blocked).is_none());
        assert!(default_monitor(&displays[..1], &free).is_none());
        assert!(default_monitor(&[], &[]).is_none());
    }
}
