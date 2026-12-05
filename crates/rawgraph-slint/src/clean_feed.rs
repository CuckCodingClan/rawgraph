//! Clean feed window, its monitor selection and per-window colour profile.
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{CloseRequestResponse, ComponentHandle, ModelRc, PhysicalPosition, VecModel};

use crate::display_profile::{self, MonitorInfo, ProfileWatch};
use crate::layout::LayoutState;
use crate::{request_render, CleanFeedWindow, FeedMonitor, MainWindow, Shared};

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

fn close(state: &State, persist: bool) {
    let mut s = state.borrow_mut();
    if let Some(feed) = s.feed.take() {
        let _ = feed.window.hide();
    }
    if let Ok(c) = s.ctx.try_borrow() { c.renderer.set_secondary(None); }
    if let Some(ui) = s.ui.upgrade() { ui.set_feed_open(false); }
    if persist {
        s.layout.borrow_mut().clean_feed_monitor = None;
        s.layout.borrow().save(&s.path);
    }
}

fn open(state: &State, id: &str) {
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
        if !id.is_empty() || !m.primary { window.window().set_fullscreen(true); }
    }
    let (profile, note) = display_profile::profile_for_monitor(chosen.map_or("", |m| m.id.as_str()));
    if !note.is_empty() { eprintln!("clean feed display profile: {note}"); }
    let weak = window.as_weak();
    crate::render::set_secondary_sink(move |image| { if let Some(window) = weak.upgrade() { window.set_photo(image); } });
    let mut s = state.borrow_mut();
    {
        let c = s.ctx.borrow();
        c.renderer.set_secondary(Some(profile));
        request_render(&c);
    }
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
            if let Ok(c) = s.ctx.try_borrow() {
                c.renderer.set_secondary(Some(profile));
                request_render(&c);
            }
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
