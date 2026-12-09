//! Workspaces in the Slint app: applying a preset or saved workspace (panels of the main window plus the extra
//! windows), the Scopes window, the detached viewer, the dialogs to save and manage workspaces, and the care for
//! displays that come and go. The decisions (matching, fallback, rescue) are plain data in `workspace_model`.
//!
//! The extra windows are separate Slint components, so they do not share globals with the main window:
//! * the Scopes window shows the very models of the main window's `ScopesState` and forwards every user action to it;
//! * the detached viewer shows the main window's picture, which is rendered with the profile of the viewer window's
//!   display while it is open (`render::set_viewer_override`); its crop tool, mask overlay and keys are mirrored and
//!   forwarded to the main window;
//! * the clean feed gets the secondary render output (`hub_*` below).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak as RcWeak};
use std::time::{Duration, Instant};

use rawgraph_core::color::DisplayProfile;
use slint::{ComponentHandle, Image, ModelRc, PhysicalPosition, PhysicalSize, SharedString, VecModel};

use crate::display_profile::{self, MonitorInfo, ProfileWatch};
use crate::layout::LayoutState;
use crate::menu::Dynamic;
use crate::workspace_model::{self as model, DisplayRef, DisplayTarget, Intent, Preset, Rescue, WindowRole, WindowSpec, WorkspaceSpec, WorkspaceStore};
use crate::{request_render, CropState, MainWindow, ScopesState, ScopesWindow, Shared, TimelapseState, ViewerWindow, WorkspaceRow, WorkspaceState};

// ------------------------------------------------------------------ secondary render output

type Sink = Rc<dyn Fn(Image)>;

#[derive(Default)]
struct Hub {
    sinks: Vec<(WindowRole, Sink)>,
    profiles: Vec<(WindowRole, DisplayProfile)>,
    /// The newest secondary picture: a window that joins gets it at once (a render of an unchanged request is dropped).
    last: Option<Image>,
    installed: bool,
}

thread_local! {
    static HUB: RefCell<Hub> = RefCell::new(Hub::default());
    static ACTIVE: RefCell<Option<RcWeak<RefCell<Ws>>>> = const { RefCell::new(None) };
}

fn dispatch(image: Image) {
    let sinks: Vec<Sink> = HUB.with(|h| {
        let mut h = h.borrow_mut();
        h.last = Some(image.clone());
        h.sinks.iter().map(|(_, s)| s.clone()).collect()
    });
    for sink in sinks {
        sink(image.clone());
    }
}

/// Starts feeding `sink` with the secondary picture; `profile` is the raw profile of the window's display.
pub fn hub_open(role: WindowRole, profile: DisplayProfile, sink: impl Fn(Image) + 'static) {
    let sink: Sink = Rc::new(sink);
    let last = HUB.with(|h| {
        let mut h = h.borrow_mut();
        h.sinks.retain(|(r, _)| *r != role);
        h.sinks.push((role, sink.clone()));
        h.profiles.retain(|(r, _)| *r != role);
        h.profiles.push((role, profile));
        if !h.installed {
            h.installed = true;
            crate::render::set_secondary_sink(dispatch);
        }
        h.last.clone()
    });
    if let Some(image) = last {
        sink(image);
    }
}

pub fn hub_close(role: WindowRole) {
    HUB.with(|h| {
        let mut h = h.borrow_mut();
        h.sinks.retain(|(r, _)| *r != role);
        h.profiles.retain(|(r, _)| *r != role);
        if h.sinks.is_empty() {
            h.last = None;
        }
    });
}

pub fn hub_set_profile(role: WindowRole, profile: DisplayProfile) {
    HUB.with(|h| {
        let mut h = h.borrow_mut();
        if let Some(p) = h.profiles.iter_mut().find(|(r, _)| *r == role) {
            p.1 = profile;
        }
    });
}

/// The profile the secondary picture is made with (`None`: nobody listens, no secondary picture). The colour
/// management switch is applied here, so the stored profiles stay raw.
pub fn hub_profile() -> Option<DisplayProfile> {
    HUB.with(|h| h.borrow().profiles.first().map(|(_, p)| display_profile::effective(p)))
}

/// Tells the renderer what the listeners need and asks for a new picture.
pub fn hub_sync(ctx: &Shared) {
    if let Ok(c) = ctx.try_borrow() {
        c.renderer.set_secondary(hub_profile());
        request_render(&c);
    }
}

/// Like `hub_sync`, and the picture is made again even when the request is the same as the last one.
pub fn hub_force(ctx: &Shared) {
    if let Ok(c) = ctx.try_borrow() {
        c.renderer.invalidate();
    }
    hub_sync(ctx);
}

// ------------------------------------------------------------------ menu commands

/// What the workspace entries of the View menu do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    Apply(Preset),
    Save,
    Manage,
    ToggleScopes,
    ToggleViewer,
}

/// Menu id -> command (`view.ws.<preset slug>`, `view.ws.save`, `view.ws.manage`, the two window toggles).
pub fn parse_menu(id: &str) -> Option<Cmd> {
    match id {
        "view.ws.save" => Some(Cmd::Save),
        "view.ws.manage" => Some(Cmd::Manage),
        "view.scopes-window" => Some(Cmd::ToggleScopes),
        "view.viewer-window" => Some(Cmd::ToggleViewer),
        _ => id.strip_prefix("view.ws.").and_then(|slug| Preset::ALL.into_iter().find(|p| p.slug() == slug)).map(Cmd::Apply),
    }
}

/// Menu entries that depend on the stored workspaces and the connected displays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dyn {
    ApplySaved(String),
    /// The display of a window: `None` = automatic, else the index in the monitor list.
    Display(WindowRole, Option<usize>),
}

fn role_prefix(role: WindowRole) -> &'static str {
    match role {
        WindowRole::Viewer => "viewer",
        WindowRole::Scopes => "scopes",
        WindowRole::CleanFeed => "clean",
    }
}

pub fn parse_dynamic(id: &str) -> Option<Dyn> {
    if let Some(name) = id.strip_prefix("view.wsuser.") {
        return Some(Dyn::ApplySaved(name.to_owned()));
    }
    let rest = id.strip_prefix("view.disp.")?;
    let (prefix, choice) = rest.split_once('.')?;
    let role = [WindowRole::Viewer, WindowRole::Scopes].into_iter().find(|r| role_prefix(*r) == prefix)?;
    match choice {
        "auto" => Some(Dyn::Display(role, None)),
        n => n.parse().ok().map(|i| Dyn::Display(role, Some(i))),
    }
}

/// Ctrl+Alt+1..5 (the viewers report them as the key text `ws1`..`ws5`).
pub fn preset_key(text: &str) -> Option<Preset> {
    let n: usize = text.strip_prefix("ws")?.parse().ok()?;
    Preset::ALL.get(n.checked_sub(1)?).copied()
}

/// Applies the preset of a `wsN` key. True when the key was one (the window may close from it: done on the next turn).
pub fn key_command(ui: &MainWindow, text: &str) -> bool {
    let Some(preset) = preset_key(text) else { return false };
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(0), move || {
        if let Some(ui) = weak.upgrade() {
            run_command(&ui, Cmd::Apply(preset));
        }
    });
    true
}

// ------------------------------------------------------------------ state

struct ScopesWin {
    window: ScopesWindow,
    /// Last area and plot sizes the window reported; they are repeated to the main window's panel every tick (the
    /// hidden docked panel reports its own, empty area when it hides).
    area: Rc<Cell<Option<(f32, f32)>>>,
    plots: Rc<RefCell<Vec<(i32, f32, f32)>>>,
}

struct ViewerWin {
    window: ViewerWindow,
    watch: ProfileWatch,
    /// The window's display profile is known (the first look happened).
    profiled: bool,
    crop_active: bool,
    /// Keeps the zoom maths of the window's `ViewerLogic` current (display scale).
    _scale_timer: slint::Timer,
}

struct Ws {
    store: WorkspaceStore,
    store_path: PathBuf,
    intent: Intent,
    watch: model::DisplayWatch,
    scopes: Option<ScopesWin>,
    viewer: Option<ViewerWin>,
    /// The display id the clean feed was last placed on by a workspace (to see that the user chose another one).
    placed_clean: Option<String>,
    last_session: Option<Vec<WindowSpec>>,
    /// Windows just placed: their size is checked again (a display with another scale changes it).
    pending: Vec<(WindowRole, [u32; 2], u8)>,
    debounce: model::RescueDebounce,
    last_secondary: Option<DisplayProfile>,
    last_dynamic: Option<Dynamic>,
    /// Something to tell once the window is up (an unreadable workspace file).
    note: Option<String>,
    /// A screenshot run: nothing is restored, moved or remembered.
    quiet: bool,
    tick: u32,
    ui: slint::Weak<MainWindow>,
    ctx: Shared,
    layout: Rc<RefCell<LayoutState>>,
    layout_path: PathBuf,
}

type State = Rc<RefCell<Ws>>;

fn ui_of(state: &State) -> Option<MainWindow> {
    state.try_borrow().ok().and_then(|s| s.ui.upgrade())
}

fn say(ui: &MainWindow, text: impl Into<SharedString>) {
    ui.set_status(text.into());
}

fn is_open(s: &Ws, role: WindowRole) -> bool {
    match role {
        WindowRole::Viewer => s.viewer.is_some(),
        WindowRole::Scopes => s.scopes.is_some(),
        WindowRole::CleanFeed => crate::clean_feed::is_open(),
    }
}

/// The workspace as it is now: the panels and the open windows with the display each wants.
fn current_spec(s: &Ws) -> WorkspaceSpec {
    let windows = WindowRole::ALL
        .into_iter()
        .filter(|r| is_open(s, *r))
        .filter_map(|r| s.intent.target(r).map(|t| WindowSpec { role: r, target: t.clone() }))
        .collect();
    WorkspaceSpec { layout: s.layout.borrow().panels(), windows }
}

/// "Viewer on display 2, Scopes on display 3" - what a workspace opens.
pub fn spec_summary(spec: &WorkspaceSpec) -> String {
    if spec.windows.is_empty() {
        return "One window".to_owned();
    }
    let parts: Vec<String> = spec
        .windows
        .iter()
        .map(|w| match &w.target {
            DisplayTarget::Slot(n) => format!("{} on display {n}", w.role.label()),
            DisplayTarget::Display(d) => format!("{} on {}", w.role.label(), d.name),
        })
        .collect();
    parts.join(", ")
}

fn rows_of(store: &WorkspaceStore) -> Vec<WorkspaceRow> {
    let presets = Preset::ALL.into_iter().map(|p| WorkspaceRow {
        key: p.slug().into(),
        name: p.name().into(),
        detail: p.description().into(),
        preset: true,
        is_default: store.is_default(p.slug()),
    });
    let custom = store.custom.iter().map(|w| WorkspaceRow {
        key: w.name.as_str().into(),
        name: w.name.as_str().into(),
        detail: spec_summary(&w.spec).into(),
        preset: false,
        is_default: store.is_default(&w.name),
    });
    presets.chain(custom).collect()
}

fn refresh_rows(ui: &MainWindow, store: &WorkspaceStore) {
    ui.global::<WorkspaceState>().set_rows(ModelRc::new(VecModel::from(rows_of(store))));
}

/// What the View menu lists beyond its fixed entries.
fn dynamic_of(s: &Ws, monitors: &[MonitorInfo]) -> Dynamic {
    let mut displays = Vec::new();
    for role in [WindowRole::Viewer, WindowRole::Scopes] {
        if role == WindowRole::Scopes && !is_open(s, role) { continue; }
        let target = s.intent.target(role);
        let main = s.ui.upgrade().and_then(|ui| display_profile::monitor_of_window(ui.window()));
        let feed = crate::clean_feed::fullscreen_monitor();
        let viewer = s.viewer.as_ref().and_then(|v| {
            let w = v.window.window();
            if w.is_fullscreen() { display_profile::monitor_of_window(w) } else { None }
        });
        let occupied = model::occupied(monitors, main.as_deref(), viewer.as_deref(), None, feed.as_deref(), role);
        let actual = match role {
            WindowRole::Viewer => s.viewer.as_ref().and_then(|v| display_profile::monitor_of_window(v.window.window())),
            WindowRole::Scopes => s.scopes.as_ref().and_then(|v| display_profile::monitor_of_window(v.window.window())),
            WindowRole::CleanFeed => None,
        };
        let mut choices = vec![("Automatic".to_owned(), matches!(target, Some(DisplayTarget::Slot(_))), role == WindowRole::Scopes)];
        for (n, m) in monitors.iter().enumerate() {
            let on = actual.as_deref() == Some(m.id.as_str());
            let reason = occupied[n].2;
            let note = reason.map_or_else(String::new, |r| format!(" · {r}"));
            choices.push((format!("{}: {} ({} x {} at {}, {}){}", n + 1, m.name, m.rect[2], m.rect[3], m.rect[0], m.rect[1], note), on, reason.is_none()));
        }
        displays.push((role.label().to_owned(), role_prefix(role).to_owned(), choices));
    }
    Dynamic { saved: s.store.custom.iter().map(|w| w.name.clone()).collect(), active: model::active_key(&s.store, &current_spec(s)), displays }
}

/// Shows the saved workspaces and the display choices in the View menu when they changed.
fn refresh_menu(state: &State, ui: &MainWindow) {
    let monitors = display_profile::monitors();
    let Ok(mut s) = state.try_borrow_mut() else { return };
    let dynamic = dynamic_of(&s, &monitors);
    if s.last_dynamic.as_ref() != Some(&dynamic) {
        crate::menu::rebuild(ui, &dynamic);
        s.last_dynamic = Some(dynamic);
    }
}

// ------------------------------------------------------------------ placing windows

/// Puts a window on a display: centred at `fraction` of its size, or fullscreen. The position comes first: moving to
/// a display of another scale resizes the window, so the size is set after it (and checked once more in the next tick).
fn place_window(w: &slint::Window, m: &MonitorInfo, fullscreen: bool, fraction: f32, cascade: u32) -> Rescue {
    w.set_fullscreen(false);
    let r = model::centred_on(m, fraction, cascade);
    w.set_position(PhysicalPosition::new(r.pos[0], r.pos[1]));
    w.set_size(PhysicalSize::new(r.size[0], r.size[1]));
    if fullscreen {
        w.set_fullscreen(true);
    }
    r
}

/// Where a window that lies outside every display has to go (`None`: it is reachable, or fullscreen, minimized or
/// maximized, where its position means nothing).
pub fn window_rescue(w: &slint::Window, monitors: &[MonitorInfo]) -> Option<Rescue> {
    let size = w.size();
    if w.is_fullscreen() || w.is_minimized() || w.is_maximized() || size.width == 0 || size.height == 0 {
        return None;
    }
    let pos = w.position();
    model::rescue([pos.x, pos.y], [size.width, size.height], monitors)
}

pub fn apply_rescue(w: &slint::Window, r: Rescue) {
    w.set_position(PhysicalPosition::new(r.pos[0], r.pos[1]));
    w.set_size(PhysicalSize::new(r.size[0], r.size[1]));
}

fn main_index(watch: &model::DisplayWatch, ui: &MainWindow, monitors: &[MonitorInfo]) -> Option<usize> {
    watch
        .main_index(monitors)
        .or_else(|| display_profile::monitor_of_window(ui.window()).and_then(|id| monitors.iter().position(|m| m.id == id)))
        .or_else(|| monitors.iter().position(|m| m.primary))
}

/// Looks at the displays and places every window whose display assignment changed.
fn reconcile(state: &State) {
    let Some(ui) = ui_of(state) else { return };
    let monitors = display_profile::monitors();
    if monitors.is_empty() {
        // No display list (not Windows): the clean feed still opens, on its default display.
        // It opens once per intent: closed by the user afterwards, the intent is dropped (no reopening every tick).
        let Ok(mut s) = state.try_borrow_mut() else { return };
        if s.intent.has(WindowRole::CleanFeed) && !crate::clean_feed::is_open() {
            if s.placed_clean.is_some() {
                s.intent.remove(WindowRole::CleanFeed);
                s.placed_clean = None;
            } else {
                s.placed_clean = Some(String::new());
                drop(s);
                crate::clean_feed::open_on("", false, None);
            }
        }
        return;
    }
    let (actions, primary) = {
        let Ok(mut s) = state.try_borrow_mut() else { return };
        let main = main_index(&s.watch, &ui, &monitors);
        let actions = s.intent.reconcile(&monitors, main);
        (actions, main.or_else(|| monitors.iter().position(|m| m.primary)).unwrap_or(0))
    };
    let mut notes = Vec::new();
    for a in &actions {
        place(state, &monitors, a, primary);
        if let (WindowRole::CleanFeed, Some(reason)) = (a.role, a.closed) {
            notes.push(format!("Clean feed: {reason}"));
        } else {
            notes.extend(model::describe(a));
        }
    }
    if !notes.is_empty() {
        say(&ui, notes.join("; "));
    }
    refresh_menu(state, &ui);
}

fn place(state: &State, monitors: &[MonitorInfo], a: &model::Action, primary: usize) {
    if let Some(reason) = a.closed.filter(|_| a.role == WindowRole::CleanFeed) {
        crate::clean_feed::close_feed();
        if let Some(ui) = ui_of(state) { say(&ui, format!("Clean feed: {reason}")); }
        return;
    }
    let (fullscreen, own, spare) = match a.role {
        WindowRole::Viewer => (true, 0.9, 0.8),
        WindowRole::CleanFeed => (true, 0.6, 0.6),
        WindowRole::Scopes => (false, 0.9, 0.5),
    };
    let stand_in = a.placement.monitor().is_none();
    let (index, fullscreen, fraction, cascade) = match a.placement.monitor() {
        Some(i) => (i, fullscreen, own, 0),
        None => {
            // Windows on the primary display step diagonally, in the order Viewer, Scopes, Clean feed.
            let before = state
                .try_borrow()
                .map_or(0, |s| WindowRole::ALL.iter().take_while(|r| **r != a.role).filter(|r| s.intent.in_fallback(**r) && is_open(&s, **r)).count());
            (primary, false, spare, before as u32 + 1)
        }
    };
    let Some(m) = monitors.get(index) else { return };
    match a.role {
        WindowRole::CleanFeed => {
            if !stand_in && crate::clean_feed::current_monitor().as_deref() == Some(m.id.as_str()) {
                // Already on that display (it stayed, or the system moved it there): only fit it to the bounds.
                if matches!(a.change, model::Change::Refreshed | model::Change::Moved) {
                    crate::clean_feed::follow_display(m);
                }
                if let Ok(mut s) = state.try_borrow_mut() {
                    s.placed_clean = Some(m.id.clone());
                }
                return;
            }
            // Never fullscreen over the main window: on the main window's display the feed opens as a window.
            let on_main = ui_of(state).and_then(|ui| display_profile::monitor_of_window(ui.window())).is_some_and(|id| id == m.id);
            crate::clean_feed::open_on(&m.id, fullscreen && !on_main, stand_in.then_some((fraction, cascade)));
            if let Ok(mut s) = state.try_borrow_mut() {
                s.placed_clean = Some(m.id.clone());
            }
        }
        WindowRole::Scopes | WindowRole::Viewer => {
            let placed = {
                let Ok(s) = state.try_borrow() else { return };
                let window = match a.role {
                    WindowRole::Scopes => s.scopes.as_ref().map(|w| w.window.window()),
                    _ => s.viewer.as_ref().map(|w| w.window.window()),
                };
                let Some(window) = window else { return };
                // Its own display changed size or place: a fullscreen window follows it, a normal window stays put.
                if a.change == model::Change::Refreshed && !window.is_fullscreen() {
                    return;
                }
                // A window the user put into fullscreen (F11) stays so.
                let fullscreen = fullscreen || (a.role == WindowRole::Scopes && window.is_fullscreen());
                (place_window(window, m, fullscreen, fraction, cascade), fullscreen)
            };
            if let Ok(mut s) = state.try_borrow_mut() {
                s.pending.retain(|p| p.0 != a.role);
                if !placed.1 {
                    s.pending.push((a.role, placed.0.size, 3));
                }
            }
        }
    }
}

// ------------------------------------------------------------------ the Scopes window

fn set_docked_scopes(state: &State, on: bool) {
    let Some(ui) = ui_of(state) else { return };
    let Ok(s) = state.try_borrow() else { return };
    let mut l = s.layout.borrow_mut();
    if l.scopes != on {
        l.scopes = on;
        crate::push_layout(&ui, &l);
        l.save(&s.layout_path);
    }
}

/// Shows the same models and values as the main window's `ScopesState`. `full`: also the ones that never change.
fn mirror_scopes(main: &MainWindow, win: &ScopesWin, full: bool) {
    let (a, b) = (main.global::<ScopesState>(), win.window.global::<ScopesState>());
    if full {
        b.set_histogram_modes(a.get_histogram_modes());
        b.set_scale_modes(a.get_scale_modes());
        b.set_target_x(a.get_target_x());
        b.set_target_y(a.get_target_y());
        b.set_target_100_x(a.get_target_100_x());
        b.set_target_100_y(a.get_target_100_y());
        // The rows of this model are updated in place: both windows see every frame.
        b.set_slots(a.get_slots());
    }
    b.set_layout(a.get_layout());
    b.set_cols(a.get_cols());
    b.set_rows(a.get_rows());
    b.set_focus(a.get_focus());
    b.set_show_readout(a.get_show_readout());
    b.set_readout(a.get_readout());
    b.set_spans(a.get_spans());
    b.set_stale(a.get_stale());
    b.set_step_text(a.get_step_text());
    b.set_step_tip(a.get_step_tip());
    // Repeat what the window measured (the docked panel is hidden and reports an empty area).
    if let Some((w, h)) = win.area.get() {
        a.invoke_set_area(w, h);
    }
    for &(slot, w, h) in win.plots.borrow().iter() {
        a.invoke_plot_size(slot, w, h);
    }
}

/// Mirrors the main viewer (picture, overlay, crop) into the detached viewer window right away: called after every
/// render that sets the main picture and after every crop action, so the detached window does not lag by a tick.
pub fn mirror_viewer_now() {
    let Some(state) = active_state() else { return };
    let Some(ui) = ui_of(&state) else { return };
    let Ok(mut s) = state.try_borrow_mut() else { return };
    if let Some(v) = &mut s.viewer {
        mirror_viewer(&ui, v);
    }
}

/// Mirrors the window right after one of its actions reached the main window.
fn mirror_now(state: &RcWeak<RefCell<Ws>>) {
    let Some(state) = state.upgrade() else { return };
    let Some(ui) = ui_of(&state) else { return };
    let s = state.try_borrow();
    if let Ok(s) = s {
        if let Some(w) = &s.scopes {
            mirror_scopes(&ui, w, false);
        }
    }
}

fn new_scopes_window(state: &State, ui: &MainWindow) -> Option<ScopesWin> {
    let window = ScopesWindow::new().ok()?;
    let area = Rc::new(Cell::new(None));
    let plots: Rc<RefCell<Vec<(i32, f32, f32)>>> = Rc::new(RefCell::new(Vec::new()));
    let main = ui.as_weak();
    let weak_state = Rc::downgrade(state);
    let st = window.global::<ScopesState>();
    macro_rules! forward {
        ($on:ident, $invoke:ident, |$($arg:ident),*|) => {
            st.$on({
                let (main, weak_state) = (main.clone(), weak_state.clone());
                move |$($arg),*| {
                    if let Some(ui) = main.upgrade() { ui.global::<ScopesState>().$invoke($($arg),*); }
                    mirror_now(&weak_state);
                }
            });
        };
    }
    forward!(on_set_focus, invoke_set_focus, |i|);
    forward!(on_set_readout, invoke_set_readout, |on|);
    forward!(on_set_layout, invoke_set_layout, |i|);
    forward!(on_set_kind, invoke_set_kind, |slot, kind|);
    forward!(on_set_mode, invoke_set_mode, |slot, which, value|);
    forward!(on_set_gain, invoke_set_gain, |slot, gain|);
    forward!(on_set_gain_text, invoke_set_gain_text, |slot, text|);
    st.on_freq_hover({
        let main = main.clone();
        move |slot, x| main.upgrade().map(|ui| ui.global::<ScopesState>().invoke_freq_hover(slot, x)).unwrap_or_default()
    });
    st.on_set_area({
        let (main, area, weak_state) = (main.clone(), area.clone(), weak_state.clone());
        move |w, h| {
            area.set(Some((w, h)));
            if let Some(ui) = main.upgrade() {
                ui.global::<ScopesState>().invoke_set_area(w, h);
            }
            mirror_now(&weak_state);
        }
    });
    st.on_plot_size({
        let (main, plots) = (main, plots.clone());
        move |slot, w, h| {
            {
                let mut p = plots.borrow_mut();
                match p.iter_mut().find(|e| e.0 == slot) {
                    Some(e) => *e = (slot, w, h),
                    None => p.push((slot, w, h)),
                }
            }
            if let Some(ui) = main.upgrade() {
                ui.global::<ScopesState>().invoke_plot_size(slot, w, h);
            }
        }
    });
    window.on_toggle_fullscreen({
        let weak = window.as_weak();
        move || {
            if let Some(w) = weak.upgrade() {
                w.window().set_fullscreen(!w.window().is_fullscreen());
            }
        }
    });
    window.on_close_window({
        let state = Rc::downgrade(state);
        move || defer_close(&state, WindowRole::Scopes)
    });
    window.window().on_close_requested({
        let state = Rc::downgrade(state);
        move || {
            defer_close(&state, WindowRole::Scopes);
            slint::CloseRequestResponse::HideWindow
        }
    });
    let win = ScopesWin { window, area, plots };
    mirror_scopes(ui, &win, true);
    win.window.show().ok()?;
    crate::aux_window::skip_taskbar(win.window.window());
    Some(win)
}

/// A window's own close button or Esc: closing it from inside its callback waits for the next turn of the event loop.
fn defer_close(state: &RcWeak<RefCell<Ws>>, role: WindowRole) {
    let state = state.clone();
    slint::Timer::single_shot(Duration::from_millis(0), move || {
        if let Some(state) = state.upgrade() {
            close_role(&state, role, true);
        }
    });
}

// ------------------------------------------------------------------ the detached viewer

/// What the main window shows: picture, mask overlay, crop tool.
fn mirror_viewer(ui: &MainWindow, v: &mut ViewerWin) {
    let w = &v.window;
    w.set_photo(ui.get_photo());
    w.set_overlay(ui.get_mask_overlay());
    w.set_image_id(ui.get_gallery_selected());
    let (a, b) = (ui.global::<CropState>(), w.global::<CropState>());
    let active = a.get_active();
    b.set_active(active);
    if active {
        if !v.crop_active {
            b.set_aspects(a.get_aspects());
        }
        b.set_crop_l(a.get_crop_l());
        b.set_crop_t(a.get_crop_t());
        b.set_crop_r(a.get_crop_r());
        b.set_crop_b(a.get_crop_b());
        b.set_hot(a.get_hot());
        b.set_aspect(a.get_aspect());
        b.set_can_swap(a.get_can_swap());
        b.set_swapped(a.get_swapped());
        b.set_can_reset(a.get_can_reset());
    }
    v.crop_active = active;
    // The Timelapse reference-area tool draws here too (its pointer goes to the main window's tool).
    let (a, b) = (ui.global::<TimelapseState>(), w.global::<TimelapseState>());
    b.set_rect_edit(a.get_rect_edit());
    b.set_rect_visible(a.get_rect_visible());
    b.set_rect_l(a.get_rect_l());
    b.set_rect_t(a.get_rect_t());
    b.set_rect_r(a.get_rect_r());
    b.set_rect_b(a.get_rect_b());
    b.set_rect_hot(a.get_rect_hot());
}

fn new_viewer_window(state: &State, ui: &MainWindow) -> Option<ViewerWin> {
    let window = ViewerWindow::new().ok()?;
    let scale_timer = crate::viewer::wire_logic(&window);
    window.set_zoom_percent(ui.get_zoom_percent());
    window.set_click_zoom(ui.get_click_zoom());
    let main = ui.as_weak();
    window.on_key({
        let main = main.clone();
        move |text| match main.upgrade() {
            Some(ui) => key_command(&ui, text.as_str()) || ui.invoke_gallery_key(text),
            None => false,
        }
    });
    window.on_navigate({
        let main = main.clone();
        move |step| {
            if let Some(ui) = main.upgrade() {
                ui.invoke_viewer_navigate(step);
            }
        }
    });
    window.on_toggle_mask({
        let main = main.clone();
        move || {
            if let Some(ui) = main.upgrade() {
                ui.invoke_toggle_mask();
            }
        }
    });
    window.on_zoom_settings_changed({
        let main = main.clone();
        move |percent, zoom| {
            if let Some(ui) = main.upgrade() {
                ui.invoke_zoom_settings_changed(percent, zoom);
            }
        }
    });
    // Timelapse keys (K, Shift+K, Ctrl+Up / Down) and the reference-area tool act on the main window's state.
    let tl = window.global::<TimelapseState>();
    tl.on_key({
        let main = main.clone();
        move |text, ctrl, alt, meta, shift| {
            let hit = main.upgrade().is_some_and(|ui| ui.global::<TimelapseState>().invoke_key(text, ctrl, alt, meta, shift));
            mirror_viewer_now();
            hit
        }
    });
    tl.on_rect_grab({
        let main = main.clone();
        move |x, y, ix, iy, iw, ih| {
            let hit = main.upgrade().is_some_and(|ui| ui.global::<TimelapseState>().invoke_rect_grab(x, y, ix, iy, iw, ih));
            mirror_viewer_now();
            hit
        }
    });
    tl.on_rect_drag({
        let main = main.clone();
        move |kind, x, y, ix, iy, iw, ih| {
            if let Some(ui) = main.upgrade() {
                ui.global::<TimelapseState>().invoke_rect_drag(kind, x, y, ix, iy, iw, ih);
                mirror_viewer_now();
            }
        }
    });
    // The crop tool works here: the pointer goes to the main window's tool, which draws into the mirrored state.
    let crop = window.global::<CropState>();
    crop.on_grab({
        let main = main.clone();
        move |x, y, ix, iy, iw, ih| {
            let hit = main.upgrade().is_some_and(|ui| ui.global::<CropState>().invoke_grab(x, y, ix, iy, iw, ih));
            mirror_viewer_now();
            hit
        }
    });
    crop.on_drag({
        let main = main.clone();
        move |kind, x, y, ix, iy, iw, ih, pw, ph| {
            if let Some(ui) = main.upgrade() {
                ui.global::<CropState>().invoke_drag(kind, x, y, ix, iy, iw, ih, pw, ph);
                mirror_viewer_now();
            }
        }
    });
    crop.on_pick_aspect({
        let main = main.clone();
        move |i, pw, ph| {
            if let Some(ui) = main.upgrade() {
                ui.global::<CropState>().invoke_pick_aspect(i, pw, ph);
                mirror_viewer_now();
            }
        }
    });
    crop.on_swap({
        let main = main.clone();
        move |pw, ph| {
            if let Some(ui) = main.upgrade() {
                ui.global::<CropState>().invoke_swap(pw, ph);
                mirror_viewer_now();
            }
        }
    });
    crop.on_reset(move || {
        if let Some(ui) = main.upgrade() {
            ui.global::<CropState>().invoke_reset();
        }
        mirror_viewer_now();
    });
    window.on_toggle_fullscreen({
        let weak = window.as_weak();
        move || {
            if let Some(w) = weak.upgrade() {
                w.window().set_fullscreen(!w.window().is_fullscreen());
            }
        }
    });
    window.on_close_window({
        let state = Rc::downgrade(state);
        move || defer_close(&state, WindowRole::Viewer)
    });
    window.window().on_close_requested({
        let state = Rc::downgrade(state);
        move || {
            defer_close(&state, WindowRole::Viewer);
            slint::CloseRequestResponse::HideWindow
        }
    });
    let mut win = ViewerWin { window, watch: ProfileWatch::new(), profiled: false, crop_active: false, _scale_timer: scale_timer };
    win.window.global::<CropState>().set_aspects(ui.global::<CropState>().get_aspects());
    mirror_viewer(ui, &mut win);
    win.window.show().ok()?;
    crate::aux_window::skip_taskbar(win.window.window());
    Some(win)
}

// ------------------------------------------------------------------ opening and closing roles

fn open_role(state: &State, role: WindowRole) {
    let Some(ui) = ui_of(state) else { return };
    let already = state.try_borrow().map_or(true, |s| is_open(&s, role) && s.intent.has(role));
    if already {
        return;
    }
    {
        let Ok(mut s) = state.try_borrow_mut() else { return };
        let target = s.store.preferred_target(role).cloned().unwrap_or_else(|| s.intent.default_target(role));
        s.intent.set(role, target);
    }
    ensure_window(state, &ui, role);
    reconcile(state);
}

/// Creates the window of `role` when it is not there (the clean feed is placed by `reconcile`).
fn ensure_window(state: &State, ui: &MainWindow, role: WindowRole) {
    match role {
        WindowRole::Scopes => {
            if state.try_borrow().is_ok_and(|s| s.scopes.is_none()) {
                let Some(win) = new_scopes_window(state, ui) else { return };
                if let Ok(mut s) = state.try_borrow_mut() {
                    s.scopes = Some(win);
                }
                ui.global::<WorkspaceState>().set_scopes_window(true);
            }
            // The panel is in the window now, not docked as well (also when a layout just brought it back).
            set_docked_scopes(state, false);
        }
        WindowRole::Viewer => {
            if state.try_borrow().is_ok_and(|s| s.viewer.is_some()) {
                return;
            }
            let Some(win) = new_viewer_window(state, ui) else { return };
            if let Ok(mut s) = state.try_borrow_mut() {
                s.viewer = Some(win);
            }
            ui.set_viewer_detached(true);
            ui.global::<WorkspaceState>().set_viewer_window(true);
        }
        WindowRole::CleanFeed => {}
    }
}

/// Closes a window and takes it out of the workspace. `dock`: the Scopes go back to the docked panel.
fn close_role(state: &State, role: WindowRole, dock: bool) {
    let ui = ui_of(state);
    let (scopes, viewer) = {
        let Ok(mut s) = state.try_borrow_mut() else { return };
        s.intent.remove(role);
        s.pending.retain(|p| p.0 != role);
        match role {
            WindowRole::Scopes => (s.scopes.take(), None),
            WindowRole::Viewer => (None, s.viewer.take()),
            WindowRole::CleanFeed => {
                // Closed on purpose: a later workspace with the feed opens it again (no "closed by the user" memory).
                s.placed_clean = None;
                (None, None)
            }
        }
    };
    match role {
        WindowRole::Scopes => {
            if let Some(w) = scopes {
                let _ = w.window.hide();
                if let Some(ui) = &ui {
                    ui.global::<WorkspaceState>().set_scopes_window(false);
                }
                if dock {
                    set_docked_scopes(state, true);
                }
            }
        }
        WindowRole::Viewer => {
            if let Some(w) = viewer {
                let _ = w.window.hide();
                // The picture is made for the main window's display again.
                crate::render::set_viewer_override(None);
                if let Some(ui) = &ui {
                    ui.set_viewer_detached(false);
                    ui.global::<WorkspaceState>().set_viewer_window(false);
                }
            }
        }
        WindowRole::CleanFeed => crate::clean_feed::close_feed(),
    }
    if let Some(ui) = &ui {
        refresh_menu(state, ui);
    }
}

fn toggle_role(state: &State, role: WindowRole) {
    let open = state.try_borrow().is_ok_and(|s| is_open(&s, role));
    if open {
        close_role(state, role, true);
    } else {
        open_role(state, role);
    }
}

// ------------------------------------------------------------------ applying workspaces

/// Takes over a workspace. `panels`: also its panel layout (a chosen workspace); without, only the windows (the
/// session of the last run, whose panels `layout.json` keeps).
fn apply_spec(state: &State, spec: &WorkspaceSpec, panels: bool) {
    let Some(ui) = ui_of(state) else { return };
    {
        let Ok(mut s) = state.try_borrow_mut() else { return };
        if panels {
            let mut l = s.layout.borrow_mut();
            l.apply_panels(&spec.layout);
            crate::push_layout(&ui, &l);
            l.save(&s.layout_path);
        }
        // Windows that stay open on the same target are not placed again. A clean feed that is not open is not
        // "where it was": it is opened.
        let mut old = s.intent.clone();
        if !crate::clean_feed::is_open() {
            old.forget(WindowRole::CleanFeed);
        }
        let mut intent = Intent::from_spec(spec);
        intent.adopt_placement(&old);
        s.intent = intent;
    }
    for role in WindowRole::ALL {
        let open = state.try_borrow().is_ok_and(|s| is_open(&s, role));
        if spec.has(role) {
            ensure_window(state, &ui, role);
        } else if open {
            // The workspace decides the docked panel when it brings its panels; otherwise the window returns to it.
            close_role(state, role, !panels);
        }
    }
    reconcile(state);
    persist_session(state);
    refresh_menu(state, &ui);
}

fn apply_key(state: &State, key: &str) {
    let Some(ui) = ui_of(state) else { return };
    let spec = state.try_borrow().ok().and_then(|s| {
        let mut spec = s.store.resolve(key)?;
        if Preset::from_key(key).is_some() {
            if let Some(target) = s.store.preferred_target(WindowRole::Viewer) {
                if let Some(window) = spec.windows.iter_mut().find(|w| w.role == WindowRole::Viewer) {
                    window.target = target.clone();
                }
            }
        }
        Some(spec)
    });
    match spec {
        Some(spec) => {
            apply_spec(state, &spec, true);
            let name = Preset::from_key(key).map_or_else(|| key.trim().to_owned(), |p| p.name().to_owned());
            if !state.try_borrow().is_ok_and(|s| s.intent.in_fallback(WindowRole::CleanFeed)) {
                say(&ui, format!("Workspace: {name}"));
            }
        }
        None => say(&ui, format!("There is no workspace \"{key}\"")),
    }
}

/// Writes the windows of this session to the store when they changed (so the next start brings them back).
fn persist_session(state: &State) -> bool {
    let Ok(mut s) = state.try_borrow_mut() else { return false };
    if s.quiet {
        return false;
    }
    let spec = current_spec(&s);
    if s.last_session.as_ref() == Some(&spec.windows) {
        return false;
    }
    s.last_session = Some(spec.windows.clone());
    s.store.session = Some(spec);
    s.store.save(&s.store_path);
    true
}

fn save_store(state: &State) {
    if let Ok(s) = state.try_borrow() {
        s.store.save(&s.store_path);
    }
}

// ------------------------------------------------------------------ the periodic look

/// The clean feed has a life of its own (its monitor popup, its close button): the workspace follows it.
fn sync_clean_feed(state: &State, monitors: &[MonitorInfo]) {
    let open = crate::clean_feed::is_open();
    let actual = crate::clean_feed::current_monitor();
    let Ok(mut s) = state.try_borrow_mut() else { return };
    if !open {
        if s.intent.has(WindowRole::CleanFeed) {
            s.intent.remove(WindowRole::CleanFeed);
        }
        s.placed_clean = None;
        return;
    }
    // The display it really sits on (also when it was opened on the "default display").
    let index = actual.and_then(|id| monitors.iter().position(|m| m.id == id));
    let found = index.map(|i| &monitors[i]);
    // Only a move to another display that is still connected is the user's choice. A renumbered display (new id,
    // same monitor) is not, and neither is a move by the system because the feed's display vanished: the display
    // change decides that (`reconcile`, through `model::reconcile_outputs`).
    let user_choice = model::feed_moved_by_user(index, s.intent.placed_on(WindowRole::CleanFeed), s.placed_clean.as_deref(), monitors);
    // The display it was put on, under the id it has now (a renumbered display gets a new id).
    let placed_now: Option<String> = s.intent.placed_on(WindowRole::CleanFeed).and_then(|d| model::locate(d, monitors)).map(|i| monitors[i].id.clone());
    if !s.intent.has(WindowRole::CleanFeed) || user_choice {
        let target = match found {
            Some(m) => DisplayTarget::Display(DisplayRef::of(m)),
            None => s.intent.default_target(WindowRole::CleanFeed),
        };
        // It sits there already: the next reconcile keeps it there instead of placing it again.
        s.intent.adopt(WindowRole::CleanFeed, target.clone(), found.map(DisplayRef::of));
        s.placed_clean = found.map(|m| m.id.clone());
        s.store.prefer(WindowRole::CleanFeed, Some(target));
    } else if found.is_some_and(|m| placed_now.as_deref() == Some(m.id.as_str())) {
        // The same display under a new id (renumbered): remember the id it has now.
        s.placed_clean = placed_now;
    }
}

/// Every 2 seconds: a changed display list re-places the windows, windows outside every display come back, the
/// clean feed and the session are followed.
fn watch_displays(state: &State, ui: &MainWindow) {
    let monitors = display_profile::monitors();
    if monitors.is_empty() {
        reconcile(state);
        return;
    }
    let changed = {
        let Ok(mut s) = state.try_borrow_mut() else { return };
        let main = display_profile::monitor_of_window(ui.window()).and_then(|id| monitors.iter().position(|m| m.id == id));
        s.watch.observe(&monitors, main, Instant::now())
    };
    sync_clean_feed(state, &monitors);
    if changed {
        reconcile(state);
    }
    rescue_lost_windows(state, ui, &monitors);
    persist_session(state);
    refresh_menu(state, ui);
}

/// Windows outside every display come back onto the primary display once they stay there for two looks (a window in
/// the middle of being dragged, or a display that is still switching, does not count).
fn rescue_lost_windows(state: &State, ui: &MainWindow, monitors: &[MonitorInfo]) {
    if state.try_borrow().map_or(true, |s| s.quiet) || display_profile::mouse_down() {
        return;
    }
    let mut lost: Vec<(&'static str, Rescue)> = Vec::new();
    if let Some(r) = window_rescue(ui.window(), monitors) {
        lost.push(("Main window", r));
    }
    if let Ok(s) = state.try_borrow() {
        if let Some(r) = s.scopes.as_ref().and_then(|w| window_rescue(w.window.window(), monitors)) {
            lost.push(("Scopes", r));
        }
        if let Some(r) = s.viewer.as_ref().and_then(|w| window_rescue(w.window.window(), monitors)) {
            lost.push(("Viewer", r));
        }
    }
    if let Some(r) = crate::clean_feed::rescue_plan(monitors) {
        lost.push(("Clean feed", r));
    }
    let confirmed = {
        let Ok(mut s) = state.try_borrow_mut() else { return };
        s.debounce.confirm(lost.iter().map(|(n, _)| (*n).to_owned()).collect())
    };
    let mut moved = Vec::new();
    for (name, r) in lost.into_iter().filter(|(n, _)| confirmed.iter().any(|c| c == n)) {
        match name {
            "Main window" => apply_rescue(ui.window(), r),
            "Scopes" => {
                if let Ok(s) = state.try_borrow() {
                    if let Some(w) = &s.scopes {
                        apply_rescue(w.window.window(), r);
                    }
                }
            }
            "Viewer" => {
                if let Ok(s) = state.try_borrow() {
                    if let Some(w) = &s.viewer {
                        apply_rescue(w.window.window(), r);
                    }
                }
            }
            _ => crate::clean_feed::apply_rescue(r),
        }
        moved.push(name);
    }
    if !moved.is_empty() {
        say(ui, format!("{}: was outside every display, moved back onto the primary display", moved.join(", ")));
    }
}

fn tick(state: &State) {
    let Some(ui) = ui_of(state) else { return };
    let n = {
        let Ok(mut s) = state.try_borrow_mut() else { return };
        s.tick = s.tick.wrapping_add(1);
        let s = &mut *s;
        if let Some(w) = &s.scopes {
            mirror_scopes(&ui, w, false);
        }
        let look = s.tick % 3 == 0;
        if let Some(v) = &mut s.viewer {
            mirror_viewer(&ui, v);
            if look {
                // The picture is made for the display the viewer window is on.
                if v.watch.poll(v.window.window()).is_some() {
                    v.profiled = true;
                }
                if v.profiled {
                    crate::render::set_viewer_override(Some(display_profile::effective(v.watch.current())));
                }
            }
        }
        // A window just placed: a display with another scale may have changed its size.
        let mut next = Vec::new();
        for (role, size, left) in &s.pending {
            let window = match role {
                WindowRole::Scopes => s.scopes.as_ref().map(|w| w.window.window()),
                _ => s.viewer.as_ref().map(|w| w.window.window()),
            };
            let Some(w) = window else { continue };
            if w.is_fullscreen() || w.size() == PhysicalSize::new(size[0], size[1]) {
                continue;
            }
            w.set_size(PhysicalSize::new(size[0], size[1]));
            if *left > 1 {
                next.push((*role, *size, left - 1));
            }
        }
        s.pending = next;
        if look {
            // Colour management was switched, or the clean feed's display changed its profile.
            let secondary = hub_profile();
            if secondary != s.last_secondary {
                s.last_secondary = secondary;
                hub_sync(&s.ctx);
            }
        }
        s.tick
    };
    if n % 20 == 0 {
        watch_displays(state, &ui);
    }
}

// ------------------------------------------------------------------ dialogs

fn open_save(ui: &MainWindow) {
    let ws = ui.global::<WorkspaceState>();
    ws.set_error("".into());
    ws.set_save_name("".into());
    ws.set_manage_open(false);
    ws.set_save_open(true);
}

fn open_manage(state: &State, ui: &MainWindow) {
    let ws = ui.global::<WorkspaceState>();
    ws.set_error("".into());
    ws.set_rename_key("".into());
    ws.set_save_open(false);
    if let Ok(s) = state.try_borrow() {
        refresh_rows(ui, &s.store);
    }
    ws.set_manage_open(true);
}

fn wire_dialogs(state: &State, ui: &MainWindow) {
    let ws = ui.global::<WorkspaceState>();
    let (weak_state, weak_ui) = (Rc::downgrade(state), ui.as_weak());
    ws.on_close({
        let weak = weak_ui.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let ws = ui.global::<WorkspaceState>();
                ws.set_save_open(false);
                ws.set_manage_open(false);
                ws.set_rename_key("".into());
                ws.set_error("".into());
            }
        }
    });
    ws.on_save({
        let (state, weak) = (weak_state.clone(), weak_ui.clone());
        move |name| {
            let (Some(state), Some(ui)) = (state.upgrade(), weak.upgrade()) else { return };
            let result = {
                let Ok(mut s) = state.try_borrow_mut() else { return };
                if s.store.read_only {
                    Err("Workspaces are not saved this session: workspaces.json could not be read nor backed up (see the start message)".to_owned())
                } else {
                    let spec = current_spec(&s);
                    s.store.save_as(name.as_str(), spec)
                }
            };
            let ws = ui.global::<WorkspaceState>();
            match result {
                Ok(name) => {
                    save_store(&state);
                    ws.set_save_open(false);
                    ws.set_error("".into());
                    say(&ui, format!("Saved workspace \"{name}\""));
                    refresh_menu(&state, &ui);
                }
                Err(e) => ws.set_error(e.into()),
            }
        }
    });
    ws.on_apply({
        let state = weak_state.clone();
        move |key| {
            if let Some(state) = state.upgrade() {
                apply_key(&state, key.as_str());
            }
        }
    });
    ws.on_remove({
        let (state, weak) = (weak_state.clone(), weak_ui.clone());
        move |key| {
            let (Some(state), Some(ui)) = (state.upgrade(), weak.upgrade()) else { return };
            let removed = state.try_borrow_mut().is_ok_and(|mut s| s.store.delete(key.as_str()));
            if removed {
                save_store(&state);
                if let Ok(s) = state.try_borrow() {
                    refresh_rows(&ui, &s.store);
                }
                refresh_menu(&state, &ui);
                say(&ui, format!("Deleted workspace \"{key}\""));
            }
        }
    });
    ws.on_set_default({
        let (state, weak) = (weak_state.clone(), weak_ui.clone());
        move |key, on| {
            let (Some(state), Some(ui)) = (state.upgrade(), weak.upgrade()) else { return };
            let result = {
                let Ok(mut s) = state.try_borrow_mut() else { return };
                s.store.set_default(if on { Some(key.as_str()) } else { None })
            };
            match result {
                Ok(()) => {
                    save_store(&state);
                    if let Ok(s) = state.try_borrow() {
                        refresh_rows(&ui, &s.store);
                    }
                }
                Err(e) => ui.global::<WorkspaceState>().set_error(e.into()),
            }
        }
    });
    ws.on_start_rename({
        let weak = weak_ui.clone();
        move |key| {
            if let Some(ui) = weak.upgrade() {
                let ws = ui.global::<WorkspaceState>();
                ws.set_error("".into());
                ws.set_rename_text(key.clone());
                ws.set_rename_key(key);
            }
        }
    });
    ws.on_cancel_rename({
        let weak = weak_ui.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<WorkspaceState>().set_rename_key("".into());
            }
        }
    });
    ws.on_commit_rename({
        let (state, weak) = (weak_state, weak_ui);
        move |key, text| {
            let (Some(state), Some(ui)) = (state.upgrade(), weak.upgrade()) else { return };
            let result = {
                let Ok(mut s) = state.try_borrow_mut() else { return };
                s.store.rename(key.as_str(), text.as_str())
            };
            let ws = ui.global::<WorkspaceState>();
            match result {
                Ok(_) => {
                    save_store(&state);
                    ws.set_rename_key("".into());
                    ws.set_error("".into());
                    if let Ok(s) = state.try_borrow() {
                        refresh_rows(&ui, &s.store);
                    }
                    refresh_menu(&state, &ui);
                }
                Err(e) => ws.set_error(e.into()),
            }
        }
    });
}

// ------------------------------------------------------------------ entry points

fn active_state() -> Option<State> {
    ACTIVE.with(|a| a.borrow().as_ref().and_then(RcWeak::upgrade))
}

/// Labels of the open windows that sit on the primary display because their display is missing
/// (status bar "display missing"). Empty when there is none or the state is busy.
pub fn missing_display_windows() -> Vec<&'static str> {
    let Some(state) = active_state() else { return Vec::new() };
    let Ok(s) = state.try_borrow() else { return Vec::new() };
    // Bound first: an iterator borrowing `s` in the tail expression would outlive it (E0597).
    let names: Vec<&'static str> = WindowRole::ALL.into_iter().filter(|r| is_open(&s, *r) && s.intent.in_fallback(*r)).map(WindowRole::label).collect();
    names
}

/// Display occupied by the fullscreen detached viewer, if any.
pub fn fullscreen_viewer_monitor() -> Option<String> {
    let state = active_state()?;
    let s = state.try_borrow().ok()?;
    let window = s.viewer.as_ref()?.window.window();
    if window.is_fullscreen() { display_profile::monitor_of_window(window) } else { None }
}

/// Whether the Scopes window or the detached viewer has the keyboard focus (both are RawGraph: the clean
/// feed stays visible while the user works in them).
pub fn aux_focused() -> bool {
    let Some(state) = active_state() else { return false };
    let Ok(s) = state.try_borrow() else { return true };
    s.scopes.as_ref().is_some_and(|w| crate::aux_window::focused(w.window.window()))
        || s.viewer.as_ref().is_some_and(|w| crate::aux_window::focused(w.window.window()))
}

/// Runs a View-menu command. Called by `menu::run`.
pub fn run_command(ui: &MainWindow, cmd: Cmd) {
    let Some(state) = active_state() else { return };
    match cmd {
        Cmd::Apply(preset) => apply_key(&state, preset.slug()),
        Cmd::Save => open_save(ui),
        Cmd::Manage => open_manage(&state, ui),
        Cmd::ToggleScopes => toggle_role(&state, WindowRole::Scopes),
        Cmd::ToggleViewer => toggle_role(&state, WindowRole::Viewer),
    }
}

/// Runs an entry of the dynamic part of the View menu (a saved workspace, the display of a window).
pub fn run_dynamic(ui: &MainWindow, d: Dyn) {
    let Some(state) = active_state() else { return };
    match d {
        Dyn::ApplySaved(name) => apply_key(&state, &name),
        Dyn::Display(role, index) => {
            let monitors = display_profile::monitors();
            let target = index.and_then(|i| monitors.get(i)).map(|m| DisplayTarget::Display(DisplayRef::of(m)));
            if index.is_some() && target.is_none() {
                say(ui, "That display is not connected any more");
                return;
            }
            if let Some(i) = index {
                let main = display_profile::monitor_of_window(ui.window());
                let feed = crate::clean_feed::fullscreen_monitor();
                let viewer = fullscreen_viewer_monitor();
                let rows = model::occupied(&monitors, main.as_deref(), viewer.as_deref(), None, feed.as_deref(), role);
                if rows.get(i).is_none_or(|r| r.2.is_some()) {
                    say(ui, "That display is occupied or unavailable");
                    return;
                }
            }
            {
                let Ok(mut s) = state.try_borrow_mut() else { return };
                s.store.prefer(role, target.clone());
                let t = target.unwrap_or_else(|| s.intent.default_target(role));
                s.intent.set(role, t);
            }
            ensure_window(&state, ui, role);
            save_store(&state);
            reconcile(&state);
            refresh_menu(&state, ui);
        }
    }
}

/// The Scopes panel toggle while the Scopes live in a window: the window closes and the docked panel returns.
/// True when this handled the click.
pub fn intercept_scopes_toggle() -> bool {
    let Some(state) = active_state() else { return false };
    let open = state.try_borrow().is_ok_and(|s| s.scopes.is_some());
    if open {
        close_role(&state, WindowRole::Scopes, true);
    }
    open
}

/// Remembers the windows of this session and closes the extra windows. Call before `clean_feed::shutdown`.
pub fn shutdown() {
    let Some(state) = active_state() else { return };
    persist_session(&state);
    ACTIVE.with(|a| *a.borrow_mut() = None);
    let (scopes, viewer) = match state.try_borrow_mut() {
        Ok(mut s) => (s.scopes.take(), s.viewer.take()),
        Err(_) => (None, None),
    };
    if let Some(w) = scopes {
        let _ = w.window.hide();
    }
    if let Some(w) = viewer {
        let _ = w.window.hide();
        crate::render::set_viewer_override(None);
    }
}

/// Wires the View > Workspace commands and the dialogs, applies the start workspace and keeps the windows on the
/// displays. `requested`: the workspace named on the command line. `quiet`: a screenshot run, nothing is restored,
/// moved or remembered. The timer must be kept alive.
pub fn install(ui: &MainWindow, ctx: Shared, layout: Rc<RefCell<LayoutState>>, layout_path: PathBuf, requested: Option<String>, quiet: bool) -> slint::Timer {
    let store_path = layout_path.with_file_name("workspaces.json");
    let (store, note) = WorkspaceStore::load_checked(&store_path);
    let state: State = Rc::new(RefCell::new(Ws {
        store,
        store_path,
        intent: Intent::default(),
        watch: model::DisplayWatch::default(),
        scopes: None,
        viewer: None,
        placed_clean: None,
        last_session: None,
        pending: Vec::new(),
        debounce: model::RescueDebounce::default(),
        last_secondary: None,
        last_dynamic: None,
        note,
        quiet,
        tick: 0,
        ui: ui.as_weak(),
        ctx,
        layout,
        layout_path,
    }));
    ACTIVE.with(|a| *a.borrow_mut() = Some(Rc::downgrade(&state)));
    wire_dialogs(&state, ui);
    refresh_menu(&state, ui);
    if !quiet {
        // The window exists but is not shown yet: the start workspace waits until the main window has its display.
        let start = Rc::downgrade(&state);
        slint::Timer::single_shot(Duration::from_millis(500), move || {
            if let Some(state) = start.upgrade() {
                startup(&state, requested.as_deref());
            }
        });
    }
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || tick(&state));
    timer
}

/// `--workspace`, else the workspace marked Start, else the windows of the last session.
fn startup(state: &State, requested: Option<&str>) {
    let Some(ui) = ui_of(state) else { return };
    let mut notes: Vec<String> = Vec::new();
    let (spec, panels) = {
        let Ok(mut s) = state.try_borrow_mut() else { return };
        notes.extend(s.note.take());
        let asked = requested.and_then(|name| {
            let found = s.store.resolve(name);
            if found.is_none() {
                let known: Vec<String> = Preset::ALL.iter().map(|p| p.slug().to_owned()).chain(s.store.custom.iter().map(|w| w.name.clone())).collect();
                notes.push(format!("Unknown workspace \"{name}\" (known: {})", known.join(", ")));
            }
            found
        });
        match asked {
            Some(spec) => (Some(spec), true),
            // Not given, or unknown: the start workspace, then the last session.
            None => match s.store.default.as_deref().and_then(|d| s.store.resolve(d)) {
                Some(spec) => (Some(spec), true),
                None => (s.store.session.clone(), false),
            },
        }
    };
    if let Some(mut spec) = spec {
        if let Ok(s) = state.try_borrow() {
            // Only a preset's automatic slot follows the remembered display; a workspace the user saved with
            // a concrete display keeps it.
            if let Some(target) = s.store.preferred_target(WindowRole::Viewer) {
                if let Some(window) = spec.windows.iter_mut().find(|w| w.role == WindowRole::Viewer && matches!(w.target, DisplayTarget::Slot(_))) {
                    window.target = target.clone();
                }
            }
        }
        apply_spec(state, &spec, panels);
    }
    // Look at the displays right away, whatever came back (the clean feed may have reopened on its own).
    watch_displays(state, &ui);
    if !notes.is_empty() {
        say(&ui, notes.join("; "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_commands() {
        assert_eq!(parse_menu("view.ws.save"), Some(Cmd::Save));
        assert_eq!(parse_menu("view.ws.manage"), Some(Cmd::Manage));
        assert_eq!(parse_menu("view.scopes-window"), Some(Cmd::ToggleScopes));
        assert_eq!(parse_menu("view.viewer-window"), Some(Cmd::ToggleViewer));
        for p in Preset::ALL {
            assert_eq!(parse_menu(&p.menu_id()), Some(Cmd::Apply(p)));
        }
        assert_eq!(parse_menu("view.ws."), None);
        assert_eq!(parse_menu("view.ws.nothing"), None);
        assert_eq!(parse_menu("view.gallery"), None);
        // The dynamic ids are not static commands.
        assert_eq!(parse_menu("view.wsuser.Grading"), None);
    }

    #[test]
    fn dynamic_ids_and_preset_keys() {
        assert_eq!(parse_dynamic("view.wsuser.My grade"), Some(Dyn::ApplySaved("My grade".into())));
        assert_eq!(parse_dynamic("view.disp.viewer.auto"), Some(Dyn::Display(WindowRole::Viewer, None)));
        assert_eq!(parse_dynamic("view.disp.scopes.2"), Some(Dyn::Display(WindowRole::Scopes, Some(2))));
        assert_eq!(parse_dynamic("view.disp.scopes.x"), None);
        assert_eq!(parse_dynamic("view.disp.clean.0"), None);
        assert_eq!(parse_dynamic("view.ws.dual"), None);
        assert_eq!(preset_key("ws1"), Some(Preset::ALL[0]));
        assert_eq!(preset_key("ws5"), Some(Preset::ALL[4]));
        assert_eq!(preset_key("ws6"), None);
        assert_eq!(preset_key("ws0"), None);
        assert_eq!(preset_key("1"), None);
    }

    #[test]
    fn summary_names_the_windows_and_their_displays() {
        assert_eq!(spec_summary(&Preset::Single.spec()), "One window");
        assert_eq!(spec_summary(&Preset::DualScopes.spec()), "Viewer on display 2, Scopes on display 3");
        let mut spec = Preset::CleanOnly.spec();
        spec.windows[0].target = DisplayTarget::Display(DisplayRef { name: "DELL".into(), size: [1, 1], pos: [0, 0], device: None });
        assert_eq!(spec_summary(&spec), "Clean feed on DELL");
    }

    #[test]
    fn manage_rows_list_presets_then_saved_workspaces_and_mark_the_start_one() {
        let mut store = WorkspaceStore::default();
        store.save_as("Grading", Preset::DualScopes.spec()).unwrap();
        store.set_default(Some("grading")).unwrap();
        let rows = rows_of(&store);
        assert_eq!(rows.len(), Preset::ALL.len() + 1);
        assert!(rows[..Preset::ALL.len()].iter().all(|r| r.preset) && !rows[Preset::ALL.len()].preset);
        let last = rows.last().unwrap();
        assert_eq!((last.key.as_str(), last.name.as_str(), last.is_default), ("Grading", "Grading", true));
        assert!(rows.iter().filter(|r| r.is_default).count() == 1);
        store.set_default(Some("Dual")).unwrap();
        assert!(rows_of(&store).iter().any(|r| r.key == "dual" && r.is_default));
    }
}
