//! Workspaces in the Slint app: applying a preset or saved workspace (panels of the main window plus the extra
//! windows), the Scopes window, the detached viewer, the dialogs to save and manage workspaces, and the care for
//! displays that come and go. The decisions (matching, fallback, rescue) are plain data in `workspace_model`.
//!
//! The extra windows are separate Slint components, so they do not share globals with the main window:
//! * the Scopes window shows the very models of the main window's `ScopesState` and forwards every user action to it;
//! * the detached viewer gets its picture from the secondary render output (`hub_*` below), which the clean feed uses
//!   too, and forwards its keys to the main window.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak as RcWeak};
use std::time::{Duration, Instant};

use rawgraph_core::color::DisplayProfile;
use slint::{ComponentHandle, Image, ModelRc, PhysicalPosition, PhysicalSize, SharedString, VecModel};

use crate::display_profile::{self, MonitorInfo, ProfileWatch};
use crate::layout::LayoutState;
use crate::workspace_model::{self as model, DisplayRef, DisplayTarget, Intent, Preset, WindowRole, WindowSpec, WorkspaceSpec, WorkspaceStore};
use crate::{request_render, MainWindow, ScopesState, ScopesWindow, Shared, ViewerWindow, WorkspaceRow, WorkspaceState};

// ------------------------------------------------------------------ secondary render output

type Sink = Rc<dyn Fn(Image)>;

#[derive(Default)]
struct Hub {
    sinks: Vec<(WindowRole, Sink)>,
    profiles: Vec<(WindowRole, DisplayProfile)>,
    installed: bool,
}

thread_local! {
    static HUB: RefCell<Hub> = RefCell::new(Hub::default());
    static ACTIVE: RefCell<Option<RcWeak<RefCell<Ws>>>> = const { RefCell::new(None) };
}

/// The renderer makes ONE secondary picture (one display profile). Every window that shows it (clean feed, detached
/// viewer) registers here; the clean feed's profile wins when both are open.
const HUB_PRIORITY: [WindowRole; 2] = [WindowRole::CleanFeed, WindowRole::Viewer];

fn dispatch(image: Image) {
    let sinks: Vec<Sink> = HUB.with(|h| h.borrow().sinks.iter().map(|(_, s)| s.clone()).collect());
    for sink in sinks {
        sink(image.clone());
    }
}

/// Starts feeding `sink` with the secondary picture; `profile` is the profile of the window's display.
pub fn hub_open(role: WindowRole, profile: DisplayProfile, sink: impl Fn(Image) + 'static) {
    HUB.with(|h| {
        let mut h = h.borrow_mut();
        h.sinks.retain(|(r, _)| *r != role);
        h.sinks.push((role, Rc::new(sink)));
        h.profiles.retain(|(r, _)| *r != role);
        h.profiles.push((role, profile));
        if !h.installed {
            h.installed = true;
            crate::render::set_secondary_sink(dispatch);
        }
    });
}

pub fn hub_close(role: WindowRole) {
    HUB.with(|h| {
        let mut h = h.borrow_mut();
        h.sinks.retain(|(r, _)| *r != role);
        h.profiles.retain(|(r, _)| *r != role);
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

/// The profile the secondary picture is made with (`None`: nobody listens, no secondary picture).
pub fn hub_profile() -> Option<DisplayProfile> {
    HUB.with(|h| {
        let h = h.borrow();
        HUB_PRIORITY.iter().find_map(|role| h.profiles.iter().find(|(r, _)| r == role).map(|(_, p)| p.clone()))
    })
}

/// Tells the renderer what the listeners need and asks for a new picture.
pub fn hub_sync(ctx: &Shared) {
    if let Ok(c) = ctx.try_borrow() {
        c.renderer.set_secondary(hub_profile());
        request_render(&c);
    }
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

// ------------------------------------------------------------------ state

struct ScopesWin {
    window: ScopesWindow,
    /// Last area and plot sizes the window reported; they are repeated to the main window's panel every tick (the
    /// hidden docked panel reports its own, empty area when it hides).
    area: Rc<Cell<Option<(f32, f32)>>>,
    plots: Rc<RefCell<Vec<(i32, f32, f32)>>>,
    readout: String,
}

struct ViewerWin {
    window: ViewerWindow,
    watch: ProfileWatch,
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

// ------------------------------------------------------------------ placing windows

/// Puts a window on a display: centred at `fraction` of its size, or fullscreen.
fn place_window(w: &slint::Window, m: &MonitorInfo, fullscreen: bool, fraction: f32, cascade: u32) {
    w.set_fullscreen(false);
    let r = model::centred_on(m, fraction, cascade);
    w.set_size(PhysicalSize::new(r.size[0], r.size[1]));
    w.set_position(PhysicalPosition::new(r.pos[0], r.pos[1]));
    if fullscreen {
        w.set_fullscreen(true);
    }
}

/// Brings a window that lies outside every display back (see `model::rescue`). True when it moved.
fn rescue_window(w: &slint::Window, monitors: &[MonitorInfo]) -> bool {
    let size = w.size();
    if w.is_fullscreen() || w.is_minimized() || w.is_maximized() || size.width == 0 || size.height == 0 {
        return false;
    }
    let pos = w.position();
    let Some(r) = model::rescue([pos.x, pos.y], [size.width, size.height], monitors) else { return false };
    if r.size != [size.width, size.height] {
        w.set_size(PhysicalSize::new(r.size[0], r.size[1]));
    }
    w.set_position(PhysicalPosition::new(r.pos[0], r.pos[1]));
    true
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
    let (actions, primary) = {
        let Ok(mut s) = state.try_borrow_mut() else { return };
        let main = main_index(&s.watch, &ui, &monitors);
        let actions = s.intent.reconcile(&monitors, main);
        (actions, monitors.iter().position(|m| m.primary).or(main).unwrap_or(0))
    };
    let mut notes = Vec::new();
    for a in &actions {
        place(state, &monitors, a, primary);
        notes.extend(model::describe(a));
    }
    if !notes.is_empty() {
        say(&ui, notes.join("; "));
    }
}

fn place(state: &State, monitors: &[MonitorInfo], a: &model::Action, primary: usize) {
    let (fullscreen, own, spare) = match a.role {
        WindowRole::Viewer => (true, 0.9, 0.8),
        WindowRole::CleanFeed => (true, 0.6, 0.6),
        WindowRole::Scopes => (false, 0.9, 0.5),
    };
    let (index, fullscreen, fraction, cascade) = match a.placement.monitor() {
        Some(i) => (i, fullscreen, own, 0),
        None => {
            // Windows on the primary display step diagonally, in the order Viewer, Scopes, Clean feed.
            let before = state.try_borrow().map_or(0, |s| WindowRole::ALL.iter().take_while(|r| **r != a.role).filter(|r| s.intent.in_fallback(**r) && is_open(&s, **r)).count());
            (primary, false, spare, before as u32 + 1)
        }
    };
    let Some(m) = monitors.get(index) else { return };
    match a.role {
        WindowRole::CleanFeed => {
            let own = a.placement.monitor().is_some();
            if own && crate::clean_feed::is_open() && crate::clean_feed::current_monitor().as_deref() == Some(m.id.as_str()) {
                return;
            }
            crate::clean_feed::open_on(&m.id, fullscreen);
            if let Ok(mut s) = state.try_borrow_mut() {
                s.placed_clean = Some(m.id.clone());
            }
        }
        WindowRole::Scopes | WindowRole::Viewer => {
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
            place_window(window, m, fullscreen || (a.role == WindowRole::Scopes && window.is_fullscreen()), fraction, cascade);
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
fn mirror_scopes(main: &MainWindow, win: &mut ScopesWin, full: bool) {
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
    let readout = a.get_readout().to_string();
    if full || readout != win.readout {
        b.set_readout(readout.as_str().into());
        b.set_spans(a.get_spans());
        win.readout = readout;
    }
    // Repeat what the window measured (the docked panel is hidden and reports an empty area).
    if let Some((w, h)) = win.area.get() {
        a.invoke_set_area(w, h);
    }
    for &(slot, w, h) in win.plots.borrow().iter() {
        a.invoke_plot_size(slot, w, h);
    }
}

fn new_scopes_window(state: &State, ui: &MainWindow) -> Option<ScopesWin> {
    let window = ScopesWindow::new().ok()?;
    let area = Rc::new(Cell::new(None));
    let plots: Rc<RefCell<Vec<(i32, f32, f32)>>> = Rc::new(RefCell::new(Vec::new()));
    let main = ui.as_weak();
    let st = window.global::<ScopesState>();
    macro_rules! forward {
        ($on:ident, $invoke:ident, |$($arg:ident),*|) => {
            st.$on({
                let main = main.clone();
                move |$($arg),*| {
                    if let Some(ui) = main.upgrade() { ui.global::<ScopesState>().$invoke($($arg),*); }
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
        let (main, area) = (main.clone(), area.clone());
        move |w, h| {
            area.set(Some((w, h)));
            if let Some(ui) = main.upgrade() {
                ui.global::<ScopesState>().invoke_set_area(w, h);
            }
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
    let mut win = ScopesWin { window, area, plots, readout: String::new() };
    mirror_scopes(ui, &mut win, true);
    win.window.show().ok()?;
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

fn new_viewer_window(state: &State, ui: &MainWindow) -> Option<ViewerWin> {
    let window = ViewerWindow::new().ok()?;
    let scale_timer = crate::viewer::wire_logic(&window);
    window.set_photo(ui.get_photo());
    window.set_image_id(ui.get_gallery_selected());
    window.set_zoom_percent(ui.get_zoom_percent());
    window.set_click_zoom(ui.get_click_zoom());
    let main = ui.as_weak();
    window.on_key({
        let main = main.clone();
        move |text| main.upgrade().is_some_and(|ui| ui.invoke_gallery_key(text))
    });
    window.on_navigate({
        let main = main.clone();
        move |step| {
            if let Some(ui) = main.upgrade() {
                ui.invoke_viewer_navigate(step);
            }
        }
    });
    window.on_toggle_mask(move || {
        if let Some(ui) = main.upgrade() {
            ui.invoke_toggle_mask();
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
        move || defer_close(&state, WindowRole::Viewer)
    });
    window.window().on_close_requested({
        let state = Rc::downgrade(state);
        move || {
            defer_close(&state, WindowRole::Viewer);
            slint::CloseRequestResponse::HideWindow
        }
    });
    window.show().ok()?;
    let weak = window.as_weak();
    // The sRGB picture until the window's display (and its profile) is known: the next tick finds it.
    hub_open(WindowRole::Viewer, DisplayProfile::srgb(), move |image| {
        if let Some(w) = weak.upgrade() {
            w.set_photo(image);
        }
    });
    Some(ViewerWin { window, watch: ProfileWatch::new(), _scale_timer: scale_timer })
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
            if state.try_borrow().is_ok_and(|s| s.scopes.is_some()) {
                return;
            }
            let Some(win) = new_scopes_window(state, ui) else { return };
            if let Ok(mut s) = state.try_borrow_mut() {
                s.scopes = Some(win);
            }
            // The panel is in the window now, not docked as well.
            set_docked_scopes(state, false);
            ui.global::<WorkspaceState>().set_scopes_window(true);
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
            if let Ok(s) = state.try_borrow() {
                hub_sync(&s.ctx);
            }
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
        match role {
            WindowRole::Scopes => (s.scopes.take(), None),
            WindowRole::Viewer => (None, s.viewer.take()),
            WindowRole::CleanFeed => (None, None),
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
                hub_close(WindowRole::Viewer);
                if let Some(ui) = &ui {
                    ui.set_viewer_detached(false);
                    ui.global::<WorkspaceState>().set_viewer_window(false);
                }
                if let Ok(s) = state.try_borrow() {
                    hub_sync(&s.ctx);
                }
            }
        }
        WindowRole::CleanFeed => crate::clean_feed::close_feed(),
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
        // Windows that stay open on the same target are not placed again.
        let mut intent = Intent::from_spec(spec);
        intent.adopt_placement(&s.intent);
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
    let _ = persist_session(state);
}

fn apply_key(state: &State, key: &str) {
    let Some(ui) = ui_of(state) else { return };
    let spec = state.try_borrow().ok().and_then(|s| s.store.resolve(key));
    match spec {
        Some(spec) => {
            apply_spec(state, &spec, true);
            let name = Preset::from_key(key).map_or_else(|| key.trim().to_owned(), |p| p.name().to_owned());
            say(&ui, format!("Workspace: {name}"));
        }
        None => say(&ui, format!("There is no workspace \"{key}\"")),
    }
}

/// Writes the windows of this session to the store when they changed (so the next start brings them back).
fn persist_session(state: &State) -> bool {
    let Ok(mut s) = state.try_borrow_mut() else { return false };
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
    let id = crate::clean_feed::current_monitor();
    let Ok(mut s) = state.try_borrow_mut() else { return };
    if !open {
        if s.intent.has(WindowRole::CleanFeed) {
            s.intent.remove(WindowRole::CleanFeed);
            s.placed_clean = None;
        }
        return;
    }
    let chosen = id.filter(|i| !i.is_empty()).and_then(|i| monitors.iter().find(|m| m.id == i));
    let changed = chosen.is_some_and(|m| s.placed_clean.as_deref() != Some(m.id.as_str()));
    if !s.intent.has(WindowRole::CleanFeed) || changed {
        let target = match chosen {
            Some(m) => DisplayTarget::Display(DisplayRef::of(m)),
            None => s.intent.default_target(WindowRole::CleanFeed),
        };
        s.intent.set(WindowRole::CleanFeed, target.clone());
        s.placed_clean = chosen.map(|m| m.id.clone());
        s.store.prefer(WindowRole::CleanFeed, Some(target));
    }
}

/// Every 2 seconds: a changed display list re-places the windows, windows outside every display come back, the
/// clean feed and the session are followed.
fn watch_displays(state: &State, ui: &MainWindow) {
    let monitors = display_profile::monitors();
    if monitors.is_empty() {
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
    let mut notes = Vec::new();
    if rescue_window(ui.window(), &monitors) {
        notes.push("Main window".to_owned());
    }
    if let Ok(s) = state.try_borrow() {
        for (name, window) in [("Scopes", s.scopes.as_ref().map(|w| w.window.window())), ("Viewer", s.viewer.as_ref().map(|w| w.window.window()))] {
            if window.is_some_and(|w| rescue_window(w, &monitors)) {
                notes.push(name.to_owned());
            }
        }
    }
    if crate::clean_feed::rescue(&monitors) {
        notes.push("Clean feed".to_owned());
    }
    if !notes.is_empty() {
        say(ui, format!("{}: was outside every display, moved back onto the primary display", notes.join(", ")));
    }
    persist_session(state);
}

fn tick(state: &State) {
    let Some(ui) = ui_of(state) else { return };
    let n = {
        let Ok(mut s) = state.try_borrow_mut() else { return };
        s.tick = s.tick.wrapping_add(1);
        let s = &mut *s;
        if let Some(w) = &mut s.scopes {
            mirror_scopes(&ui, w, false);
        }
        if let Some(v) = &mut s.viewer {
            v.window.set_image_id(ui.get_gallery_selected());
            if let Some(profile) = v.watch.poll(v.window.window()) {
                hub_set_profile(WindowRole::Viewer, display_profile::effective(&profile));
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
                let spec = current_spec(&s);
                s.store.save_as(name.as_str(), spec)
            };
            let ws = ui.global::<WorkspaceState>();
            match result {
                Ok(name) => {
                    save_store(&state);
                    ws.set_save_open(false);
                    ws.set_error("".into());
                    say(&ui, format!("Saved workspace \"{name}\""));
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
                }
                Err(e) => ws.set_error(e.into()),
            }
        }
    });
}

// ------------------------------------------------------------------ entry points

/// Runs a View-menu command. Called by `menu::run`.
pub fn run_command(ui: &MainWindow, cmd: Cmd) {
    let Some(state) = ACTIVE.with(|a| a.borrow().as_ref().and_then(RcWeak::upgrade)) else { return };
    match cmd {
        Cmd::Apply(preset) => apply_key(&state, preset.slug()),
        Cmd::Save => open_save(ui),
        Cmd::Manage => open_manage(&state, ui),
        Cmd::ToggleScopes => toggle_role(&state, WindowRole::Scopes),
        Cmd::ToggleViewer => toggle_role(&state, WindowRole::Viewer),
    }
}

/// The Scopes panel toggle while the Scopes live in a window: the window closes and the docked panel returns.
/// True when this handled the click.
pub fn intercept_scopes_toggle() -> bool {
    let Some(state) = ACTIVE.with(|a| a.borrow().as_ref().and_then(RcWeak::upgrade)) else { return false };
    let open = state.try_borrow().is_ok_and(|s| s.scopes.is_some());
    if open {
        close_role(&state, WindowRole::Scopes, true);
    }
    open
}

/// Remembers the windows of this session and closes the extra windows. Call before `clean_feed::shutdown`.
pub fn shutdown() {
    let Some(state) = ACTIVE.with(|a| a.borrow().as_ref().and_then(RcWeak::upgrade)) else { return };
    persist_session(&state);
    for role in [WindowRole::Scopes, WindowRole::Viewer] {
        let (scopes, viewer) = {
            let Ok(mut s) = state.try_borrow_mut() else { continue };
            if role == WindowRole::Scopes { (s.scopes.take(), None) } else { (None, s.viewer.take()) }
        };
        if let Some(w) = scopes {
            let _ = w.window.hide();
        }
        if let Some(w) = viewer {
            let _ = w.window.hide();
        }
    }
}

/// Wires the View > Workspace commands and the dialogs, applies the start workspace and keeps the windows on the
/// displays. `requested`: the workspace named on the command line. The timer must be kept alive.
pub fn install(ui: &MainWindow, ctx: Shared, layout: Rc<RefCell<LayoutState>>, layout_path: PathBuf, requested: Option<String>) -> slint::Timer {
    let store_path = layout_path.with_file_name("workspaces.json");
    let store = WorkspaceStore::load(&store_path);
    let state: State = Rc::new(RefCell::new(Ws {
        store,
        store_path,
        intent: Intent::default(),
        watch: model::DisplayWatch::default(),
        scopes: None,
        viewer: None,
        placed_clean: None,
        last_session: None,
        tick: 0,
        ui: ui.as_weak(),
        ctx,
        layout,
        layout_path,
    }));
    ACTIVE.with(|a| *a.borrow_mut() = Some(Rc::downgrade(&state)));
    wire_dialogs(&state, ui);
    // The window exists but is not shown yet: the start workspace waits until the main window has its display.
    let start = Rc::downgrade(&state);
    slint::Timer::single_shot(Duration::from_millis(500), move || {
        if let Some(state) = start.upgrade() {
            startup(&state, requested.as_deref());
        }
    });
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || tick(&state));
    timer
}

/// `--workspace`, else the workspace marked Start, else the windows of the last session.
fn startup(state: &State, requested: Option<&str>) {
    let Some(ui) = ui_of(state) else { return };
    let (spec, panels) = {
        let Ok(s) = state.try_borrow() else { return };
        let asked = requested.map(|name| (name, s.store.resolve(name)));
        match asked {
            Some((_, Some(spec))) => (Some(spec), true),
            Some((name, None)) => {
                let known: Vec<String> = Preset::ALL.iter().map(|p| p.slug().to_owned()).chain(s.store.custom.iter().map(|w| w.name.clone())).collect();
                say(&ui, format!("Unknown workspace \"{name}\" (known: {})", known.join(", ")));
                (None, false)
            }
            None => match s.store.default.as_deref().and_then(|d| s.store.resolve(d)) {
                Some(spec) => (Some(spec), true),
                None => (s.store.session.clone(), false),
            },
        }
    };
    if let Some(spec) = spec {
        apply_spec(state, &spec, panels);
    }
    // Look at the displays right away, whatever came back (the clean feed may have reopened on its own).
    watch_displays(state, &ui);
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
    }

    #[test]
    fn summary_names_the_windows_and_their_displays() {
        assert_eq!(spec_summary(&Preset::Single.spec()), "One window");
        assert_eq!(spec_summary(&Preset::DualScopes.spec()), "Viewer on display 2, Scopes on display 3");
        let mut spec = Preset::CleanOnly.spec();
        spec.windows[0].target = DisplayTarget::Display(DisplayRef { name: "DELL".into(), size: [1, 1], pos: [0, 0] });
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
