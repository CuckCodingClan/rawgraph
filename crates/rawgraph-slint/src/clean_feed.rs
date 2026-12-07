//! Clean feed window, its monitor selection and per-window colour profile.
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{CloseRequestResponse, ComponentHandle, ModelRc, PhysicalPosition, VecModel};

use crate::display_profile::{self, MonitorInfo, ProfileWatch};
use crate::layout::LayoutState;
use crate::workspace_model::WindowRole;
use crate::workspaces::{hub_close, hub_open, hub_set_profile, hub_sync};
use crate::{CleanFeedWindow, FeedMonitor, MainWindow, Shared};

fn default_monitor(monitors: &[MonitorInfo]) -> Option<&MonitorInfo> {
    monitors.iter().find(|m| !m.primary).or_else(|| monitors.iter().find(|m| m.primary)).or_else(|| monitors.first())
}

struct Feed {
    window: CleanFeedWindow,
    watch: ProfileWatch,
    last_move: Rc<RefCell<Instant>>,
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

/// The display the clean feed was opened on ("" = the default display), while it is open.
pub fn current_monitor() -> Option<String> {
    with_state(|s| if s.feed.is_some() { s.layout.borrow().clean_feed_monitor.clone() } else { None }).flatten()
}

/// Opens the clean feed on display `id` (fullscreen, or a window centred on it).
pub fn open_on(id: &str, fullscreen: bool) {
    if let Some(state) = ACTIVE.with(|active| active.borrow().as_ref().and_then(std::rc::Weak::upgrade)) {
        open_with(&state, id, Some(fullscreen));
    }
}

/// Closes the clean feed for good (it does not come back at the next start).
pub fn close_feed() {
    if let Some(state) = ACTIVE.with(|active| active.borrow().as_ref().and_then(std::rc::Weak::upgrade)) {
        close(&state, true);
    }
}

/// Brings a windowed clean feed that lies outside every display back. True when it moved.
pub fn rescue(monitors: &[MonitorInfo]) -> bool {
    with_state(|s| {
        let Some(feed) = &s.feed else { return false };
        let w = feed.window.window();
        let (pos, size) = (w.position(), w.size());
        if w.is_fullscreen() || w.is_minimized() || size.width == 0 || size.height == 0 {
            return false;
        }
        match crate::workspace_model::rescue([pos.x, pos.y], [size.width, size.height], monitors) {
            Some(r) => {
                w.set_size(slint::PhysicalSize::new(r.size[0], r.size[1]));
                w.set_position(PhysicalPosition::new(r.pos[0], r.pos[1]));
                true
            }
            None => false,
        }
    })
    .unwrap_or(false)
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
    open_with(state, id, None);
}

/// `fullscreen`: `None` = the rule of the menu (a chosen or non-primary display is fullscreen).
fn open_with(state: &State, id: &str, fullscreen: Option<bool>) {
    let monitors = display_profile::monitors();
    let chosen = if id.is_empty() { default_monitor(&monitors) } else { monitors.iter().find(|m| m.id == id) };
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
    if let Some(m) = chosen {
        let size = window.window().size();
        window.window().set_position(PhysicalPosition::new(m.rect[0] + (m.rect[2] - size.width as i32) / 2, m.rect[1] + (m.rect[3] - size.height as i32) / 2));
        if fullscreen.unwrap_or(!id.is_empty() || !m.primary) { window.window().set_fullscreen(true); }
    }
    let (profile, note) = display_profile::profile_for_monitor(chosen.map_or("", |m| m.id.as_str()));
    if !note.is_empty() { eprintln!("clean feed display profile: {note}"); }
    let weak = window.as_weak();
    hub_open(WindowRole::CleanFeed, profile, move |image| { if let Some(window) = weak.upgrade() { window.set_photo(image); } });
    let mut s = state.borrow_mut();
    hub_sync(&s.ctx);
    s.layout.borrow_mut().clean_feed_monitor = Some(if id.is_empty() { String::new() } else { id.to_owned() });
    s.layout.borrow().save(&s.path);
    if let Some(ui) = s.ui.upgrade() { ui.set_feed_open(true); }
    s.feed = Some(Feed { window, watch: ProfileWatch::new(), last_move });
}

/// Installs the UI callbacks and holds the window alive until the main window closes.
pub fn install(ui: &MainWindow, ctx: Shared, layout: Rc<RefCell<LayoutState>>, path: PathBuf) -> slint::Timer {
    let reopen = layout.borrow().clean_feed_monitor.clone();
    let state: State = Rc::new(RefCell::new(Controller { feed: None, ctx, ui: ui.as_weak(), layout, path }));
    ACTIVE.with(|active| *active.borrow_mut() = Some(Rc::downgrade(&state)));
    ui.on_feed_menu({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let rows = display_profile::monitors().into_iter().map(|m| FeedMonitor {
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
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
        let mut s = state.borrow_mut();
        let Some(feed) = &mut s.feed else { return };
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
        MonitorInfo { id: id.into(), name: id.into(), rect: [0, 0, 1920, 1080], primary }
    }

    #[test]
    fn default_prefers_non_primary_then_primary() {
        let displays = vec![monitor("primary", true), monitor("secondary", false)];
        assert_eq!(default_monitor(&displays).unwrap().id, "secondary");
        assert_eq!(default_monitor(&displays[..1]).unwrap().id, "primary");
        assert!(default_monitor(&[]).is_none());
    }
}
