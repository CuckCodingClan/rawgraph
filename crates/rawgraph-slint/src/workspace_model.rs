//! Workspaces as plain data: the panel layout of the main window, the secondary windows (detached viewer, Scopes,
//! clean feed) with the display each one wants, the built-in presets, the user's saved workspaces, the matching of
//! remembered displays against the connected ones, the state machine that moves windows when a display disappears
//! or returns, and the rescue of a window that lies outside every display.
//!
//! Nothing here touches Slint; `workspaces.rs` feeds in the monitor list and carries out the resulting actions.
//! The shapes follow the egui app (`rawgraph-app/src/workspace.rs`) so a saved workspace means the same thing in
//! both; the panel part is the Slint app's own (`PanelLayout`).

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::display_profile::MonitorInfo;
use crate::layout::PanelLayout;

/// Classifies display choices. Output display arguments must be supplied only when the
/// corresponding window is fullscreen; the Scopes window never blocks a display.
/// The current role's own display is exempt, but another occupant still blocks it.
pub fn occupied(
    monitors: &[MonitorInfo],
    main_window_display: Option<&str>,
    viewer_display: Option<&str>,
    _scopes_display: Option<&str>,
    feed_display: Option<&str>,
    for_role: WindowRole,
) -> Vec<(String, String, Option<&'static str>)> {
    monitors.iter().map(|m| {
        let id = Some(m.id.as_str());
        let reason = if for_role != WindowRole::Scopes && main_window_display == id {
            Some("main window")
        } else if for_role != WindowRole::Viewer && viewer_display == id {
            Some("detached viewer")
        } else if for_role != WindowRole::CleanFeed && feed_display == id {
            Some("clean feed")
        } else {
            None
        };
        (m.id.clone(), m.name.clone(), reason)
    }).collect()
}

/// Select the requested display, or the next free non-main display in spatial order.
pub fn choose_free(monitors: &[MonitorInfo], main: Option<usize>, wanted: Option<usize>, blocked: &[usize]) -> Option<usize> {
    let free = |i: usize| Some(i) != main && !blocked.contains(&i);
    if let Some(i) = wanted.filter(|i| *i < monitors.len() && free(*i)) {
        return Some(i);
    }
    let others = other_monitors(monitors, main);
    let start = wanted.and_then(|i| others.iter().position(|m| *m == i)).unwrap_or(0);
    others.iter().cycle().skip(start).take(others.len()).copied().find(|i| free(*i))
}

/// What a secondary window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum WindowRole {
    /// The detached viewer of the dual workspaces.
    Viewer,
    /// The Scopes panel in its own window.
    Scopes,
    /// The image-only output.
    CleanFeed,
}

impl WindowRole {
    pub const ALL: [WindowRole; 3] = [WindowRole::Viewer, WindowRole::Scopes, WindowRole::CleanFeed];

    pub fn label(self) -> &'static str {
        match self {
            WindowRole::Viewer => "Viewer",
            WindowRole::Scopes => "Scopes",
            WindowRole::CleanFeed => "Clean feed",
        }
    }
}

fn size_of(m: &MonitorInfo) -> [u32; 2] {
    [m.rect[2].max(0) as u32, m.rect[3].max(0) as u32]
}

fn pos_of(m: &MonitorInfo) -> [i32; 2] {
    [m.rect[0], m.rect[1]]
}

/// A display as remembered in a saved workspace: name, resolution and position as the window system reports them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayRef {
    pub name: String,
    pub size: [u32; 2],
    pub pos: [i32; 2],
    /// Device identity (on Windows the monitor's device interface path, which survives the renumbering of the
    /// display names) where the platform has one.
    #[serde(default)]
    pub device: Option<String>,
}

/// Two device identities that are both known must be equal; an unknown one does not decide.
fn device_compatible(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    }
}

impl DisplayRef {
    pub fn of(m: &MonitorInfo) -> Self {
        Self { name: m.name.clone(), size: size_of(m), pos: pos_of(m), device: m.device.clone() }
    }

    /// Name, resolution and position equal, and no known device identity contradicts it.
    pub fn is_exactly(&self, m: &MonitorInfo) -> bool {
        self.name == m.name && self.size == size_of(m) && self.pos == pos_of(m) && device_compatible(&self.device, &m.device)
    }

    /// Both identities are known and equal: the same physical monitor, wherever it sits now.
    pub fn is_same_device(&self, m: &MonitorInfo) -> bool {
        self.device.is_some() && self.device == m.device
    }
}

/// Where a window wants to be.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayTarget {
    /// The n-th display counted from the main window's display (1 = the main display, 2 = the first other display
    /// from the left, ...). Presets use slots, so they work on any setup.
    Slot(u8),
    /// A specific display, matched by `plan`.
    Display(DisplayRef),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSpec {
    pub role: WindowRole,
    pub target: DisplayTarget,
}

/// A complete workspace: the panels of the main window and the secondary windows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceSpec {
    pub layout: PanelLayout,
    pub windows: Vec<WindowSpec>,
}

impl Default for WorkspaceSpec {
    fn default() -> Self {
        Preset::Single.spec()
    }
}

impl WorkspaceSpec {
    pub fn has(&self, role: WindowRole) -> bool {
        self.windows.iter().any(|w| w.role == role)
    }

    fn with(layout: PanelLayout, windows: &[(WindowRole, u8)]) -> Self {
        Self { layout, windows: windows.iter().map(|(role, n)| WindowSpec { role: *role, target: DisplayTarget::Slot(*n) }).collect() }
    }
}

/// The built-in workspaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Preset {
    Single,
    Dual,
    DualScopes,
    DualScopesClean,
    CleanOnly,
}

impl Preset {
    pub const ALL: [Preset; 5] = [Preset::Single, Preset::Dual, Preset::DualScopes, Preset::DualScopesClean, Preset::CleanOnly];

    /// Name used as the stored key.
    pub fn slug(self) -> &'static str {
        match self {
            Preset::Single => "single",
            Preset::Dual => "dual",
            Preset::DualScopes => "dual-scopes",
            Preset::DualScopesClean => "dual-scopes-clean",
            Preset::CleanOnly => "clean-feed",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Preset::Single => "Single",
            Preset::Dual => "Dual",
            Preset::DualScopes => "Dual + Scopes",
            Preset::DualScopesClean => "Dual + Scopes + Clean Feed",
            Preset::CleanOnly => "Clean Feed only",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Preset::Single => "One window: viewer, graph, controls and docked scopes.",
            Preset::Dual => "Viewer fullscreen on display 2; graph and controls stay on display 1.",
            Preset::DualScopes => "Dual, plus the scopes in their own window on display 3.",
            Preset::DualScopesClean => "Dual, scopes on display 3 and the clean feed on display 4.",
            Preset::CleanOnly => "Single, plus the clean feed fullscreen on display 2.",
        }
    }

    /// Id of the menu entry that applies this preset (`view.ws.<slug>`).
    #[cfg(test)]
    pub fn menu_id(self) -> String {
        format!("view.ws.{}", self.slug())
    }

    pub fn from_key(key: &str) -> Option<Preset> {
        let k = key.trim();
        Preset::ALL.into_iter().find(|p| p.slug().eq_ignore_ascii_case(k) || p.name().eq_ignore_ascii_case(k))
    }

    pub fn spec(self) -> WorkspaceSpec {
        use WindowRole::{CleanFeed, Scopes, Viewer};
        let single = PanelLayout::default();
        // The viewer is a window: the graph fills the main window, the right column gets a little more room.
        let dual = PanelLayout { right_frac: 0.26, ..PanelLayout::default() };
        let dual_scopes = PanelLayout { scopes: false, ..dual.clone() };
        match self {
            Preset::Single => WorkspaceSpec::with(single, &[]),
            Preset::Dual => WorkspaceSpec::with(dual, &[(Viewer, 2)]),
            Preset::DualScopes => WorkspaceSpec::with(dual_scopes, &[(Viewer, 2), (Scopes, 3)]),
            Preset::DualScopesClean => WorkspaceSpec::with(dual_scopes, &[(Viewer, 2), (Scopes, 3), (CleanFeed, 4)]),
            Preset::CleanOnly => WorkspaceSpec::with(single, &[(CleanFeed, 2)]),
        }
    }
}

/// A workspace saved by the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NamedWorkspace {
    pub name: String,
    pub spec: WorkspaceSpec,
}

/// Longest accepted name of a saved workspace, in characters.
pub const MAX_NAME: usize = 40;

/// Everything about workspaces that is stored (`workspaces.json` next to `layout.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceStore {
    pub custom: Vec<NamedWorkspace>,
    /// Key (preset slug or saved name) applied at start.
    pub default: Option<String>,
    /// The windows of the last session (manual changes included). Used at start when there is no default.
    pub session: Option<WorkspaceSpec>,
    /// The display the user chose for a window (used the next time that window opens by hand).
    pub preferred: Vec<WindowSpec>,
    /// Entries this build cannot read (a newer build wrote them): kept as they are and written back.
    #[serde(skip)]
    pub foreign: Vec<serde_json::Value>,
    /// Top-level keys this build does not know.
    #[serde(skip)]
    pub foreign_keys: serde_json::Map<String, serde_json::Value>,
    /// The file exists but could not be read nor backed up: saving would destroy it, so nothing is written.
    #[serde(skip)]
    pub read_only: bool,
}

impl WorkspaceStore {
    /// Looks a workspace up by preset slug/name or saved name (case-insensitive).
    pub fn resolve(&self, key: &str) -> Option<WorkspaceSpec> {
        if let Some(p) = Preset::from_key(key) {
            return Some(p.spec());
        }
        let k = key.trim();
        self.custom.iter().find(|w| w.name.eq_ignore_ascii_case(k)).map(|w| {
            let mut spec = w.spec.clone();
            spec.layout = spec.layout.sanitized();
            spec
        })
    }

    /// A name that can be used for a saved workspace: trimmed, 1..=MAX_NAME characters and not the name of a preset.
    pub fn check_name(name: &str) -> Result<String, String> {
        let n = name.trim();
        if n.is_empty() {
            return Err("Enter a name for the workspace".to_owned());
        }
        if n.chars().count() > MAX_NAME {
            return Err(format!("The name is longer than {MAX_NAME} characters"));
        }
        if n.chars().any(char::is_control) {
            return Err("The name contains control characters".to_owned());
        }
        if Preset::from_key(n).is_some() {
            return Err(format!("\"{n}\" is the name of a built-in workspace"));
        }
        Ok(n.to_owned())
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        self.custom.iter().position(|w| w.name.eq_ignore_ascii_case(name.trim()))
    }

    /// Saves (or replaces) a workspace; returns the stored name.
    pub fn save_as(&mut self, name: &str, spec: WorkspaceSpec) -> Result<String, String> {
        let name = Self::check_name(name)?;
        match self.index_of(&name) {
            Some(i) => self.custom[i] = NamedWorkspace { name: name.clone(), spec },
            None => self.custom.push(NamedWorkspace { name: name.clone(), spec }),
        }
        Ok(name)
    }

    pub fn rename(&mut self, old: &str, new: &str) -> Result<String, String> {
        let new = Self::check_name(new)?;
        let i = self.index_of(old).ok_or_else(|| format!("There is no workspace \"{old}\""))?;
        if let Some(j) = self.index_of(&new) {
            if j != i {
                return Err(format!("A workspace named \"{new}\" exists already"));
            }
        }
        let was_default = self.is_default(&self.custom[i].name);
        self.custom[i].name = new.clone();
        if was_default {
            self.default = Some(new.clone());
        }
        Ok(new)
    }

    pub fn delete(&mut self, name: &str) -> bool {
        let Some(i) = self.index_of(name) else { return false };
        let removed = self.custom.remove(i);
        if self.is_default(&removed.name) {
            self.default = None;
        }
        true
    }

    /// Sets (or clears) the workspace applied at start. The key must exist.
    pub fn set_default(&mut self, key: Option<&str>) -> Result<(), String> {
        match key {
            None => self.default = None,
            Some(k) => {
                if self.resolve(k).is_none() {
                    return Err(format!("There is no workspace \"{k}\""));
                }
                self.default = Some(Preset::from_key(k).map_or_else(|| k.trim().to_owned(), |p| p.slug().to_owned()));
            }
        }
        Ok(())
    }

    pub fn is_default(&self, key: &str) -> bool {
        let k = key.trim();
        let key = Preset::from_key(k).map_or_else(|| k.to_owned(), |p| p.slug().to_owned());
        self.default.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(&key))
    }

    /// Drops saved entries that cannot be used (empty or clashing names, duplicates) and clamps the layouts.
    pub fn sanitize(&mut self) {
        let mut seen: Vec<String> = Vec::new();
        self.custom.retain(|w| {
            let ok = Self::check_name(&w.name).is_ok() && !seen.iter().any(|s| s.eq_ignore_ascii_case(w.name.trim()));
            if ok {
                seen.push(w.name.trim().to_owned());
            }
            ok
        });
        for w in &mut self.custom {
            w.name = w.name.trim().to_owned();
            w.spec.layout = w.spec.layout.clone().sanitized();
            retain_usable_windows(&mut w.spec.windows);
        }
        if let Some(s) = &mut self.session {
            s.layout = s.layout.clone().sanitized();
            retain_usable_windows(&mut s.windows);
        }
        if let Some(d) = self.default.clone() {
            if self.resolve(&d).is_none() {
                self.default = None;
            }
        }
        retain_usable_windows(&mut self.preferred);
    }

    pub fn to_json(&self) -> String {
        let mut value = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
        if let Some(obj) = value.as_object_mut() {
            for (k, v) in &self.foreign_keys {
                obj.entry(k.clone()).or_insert_with(|| v.clone());
            }
            if let Some(list) = obj.get_mut("custom").and_then(|c| c.as_array_mut()) {
                list.extend(self.foreign.iter().cloned());
            }
        }
        serde_json::to_string_pretty(&value).unwrap_or_default()
    }

    /// Reads leniently: an entry that cannot be read (a window role or target from a newer build, a damaged value) is
    /// dropped and the rest is kept. Never fails; fields of the egui app's file that this app does not know are ignored.
    pub fn from_json(text: &str) -> Self {
        let value: serde_json::Value = serde_json::from_str(text).unwrap_or(serde_json::Value::Null);
        let mut store = WorkspaceStore::default();
        if let Some(list) = value.get("custom").and_then(|v| v.as_array()) {
            for e in list {
                match (e.get("name").and_then(|n| n.as_str()), e.get("spec")) {
                    (Some(name), Some(spec)) => store.custom.push(NamedWorkspace { name: name.to_owned(), spec: spec_from_value(spec) }),
                    _ => store.foreign.push(e.clone()),
                }
            }
        }
        if let Some(obj) = value.as_object() {
            store.foreign_keys = obj.iter().filter(|(k, _)| !matches!(k.as_str(), "custom" | "default" | "session" | "preferred")).map(|(k, v)| (k.clone(), v.clone())).collect();
        }
        store.default = value.get("default").and_then(|v| v.as_str()).map(str::to_owned);
        store.session = value.get("session").filter(|v| v.is_object()).map(spec_from_value);
        if let Some(list) = value.get("preferred").and_then(|v| v.as_array()) {
            store.preferred = windows_from_values(list);
        }
        store.sanitize();
        store
    }

    pub fn load(path: &std::path::Path) -> Self {
        Self::load_checked(path).0
    }

    /// Like `load`, with a note when an existing file could not be read: it is copied to `<name>.bad` first, so the
    /// next save does not destroy what the user had (and when even that fails nothing is saved at all).
    pub fn load_checked(path: &std::path::Path) -> (Self, Option<String>) {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => return Self::unreadable(path, &e.to_string()),
        };
        if serde_json::from_str::<serde_json::Value>(&text).ok().is_some_and(|v| v.is_object()) {
            return (Self::from_json(&text), None);
        }
        Self::unreadable(path, "it is not a workspace file")
    }

    fn unreadable(path: &std::path::Path, why: &str) -> (Self, Option<String>) {
        // A time stamp in the name: a second damaged file never overwrites the first backup.
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let bad = path.with_file_name(format!("{}.{stamp}.bad", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        let mut store = Self::default();
        let note = match std::fs::copy(path, &bad) {
            Ok(_) => format!("Workspaces could not be read ({why}); the file was kept as {}", bad.display()),
            Err(e) => {
                store.read_only = true;
                format!("Workspaces could not be read ({why}) nor backed up ({e}); they are not saved this time")
            }
        };
        (store, Some(note))
    }

    pub fn save(&self, path: &std::path::Path) {
        if self.read_only {
            return;
        }
        if let Err(e) = crate::layout::write_atomic(path, &self.to_json()) {
            eprintln!("workspaces not saved ({}): {e}", path.display());
        }
    }

    pub fn preferred_target(&self, role: WindowRole) -> Option<&DisplayTarget> {
        self.preferred.iter().find(|w| w.role == role).map(|w| &w.target)
    }

    /// Remembers (or with `None` forgets) the display chosen for a window.
    pub fn prefer(&mut self, role: WindowRole, target: Option<DisplayTarget>) {
        self.preferred.retain(|w| w.role != role);
        if let Some(target) = target {
            self.preferred.push(WindowSpec { role, target });
        }
    }
}

fn windows_from_values(list: &[serde_json::Value]) -> Vec<WindowSpec> {
    list.iter().filter_map(|w| serde_json::from_value::<WindowSpec>(w.clone()).ok()).collect()
}

fn spec_from_value(v: &serde_json::Value) -> WorkspaceSpec {
    WorkspaceSpec {
        layout: v.get("layout").and_then(|l| serde_json::from_value::<PanelLayout>(l.clone()).ok()).unwrap_or_default(),
        windows: v.get("windows").and_then(|w| w.as_array()).map(|a| windows_from_values(a)).unwrap_or_default(),
    }
}

/// Keeps the first window of each role and drops slots that cannot exist (0 and 1: display 1 is the main window's own).
fn retain_usable_windows(windows: &mut Vec<WindowSpec>) {
    let mut seen = Vec::new();
    windows.retain(|w| {
        if matches!(w.target, DisplayTarget::Slot(n) if n < 2) || seen.contains(&w.role) {
            return false;
        }
        seen.push(w.role);
        true
    });
}

// ----------------------------------------------------------------- display matching

/// How a window found its display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchKind {
    /// A display slot (presets).
    Slot,
    /// Name, resolution and position all equal.
    Exact,
    /// The same physical monitor (device identity), at another position or resolution.
    SameDevice,
    /// Same name (the position or resolution changed).
    SameName,
    /// Same resolution only.
    SameResolution,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    On { monitor: usize, how: MatchKind },
    /// The wanted display is not connected: the caller puts the window on the primary display.
    Fallback,
}

impl Placement {
    pub fn monitor(self) -> Option<usize> {
        match self {
            Placement::On { monitor, .. } => Some(monitor),
            Placement::Fallback => None,
        }
    }
}

/// The monitors other than the main window's, ordered left to right (then top to bottom).
fn other_monitors(monitors: &[MonitorInfo], main: Option<usize>) -> Vec<usize> {
    let mut v: Vec<usize> = (0..monitors.len()).filter(|i| Some(*i) != main).collect();
    v.sort_by_key(|i| (monitors[*i].rect[0], monitors[*i].rect[1], *i));
    v
}

fn distance2(a: [i32; 2], b: [i32; 2]) -> i64 {
    let dx = i64::from(a[0]) - i64::from(b[0]);
    let dy = i64::from(a[1]) - i64::from(b[1]);
    dx * dx + dy * dy
}

/// Finds the monitor for a remembered display. Order: exact (name, size, position), same name (same size preferred,
/// then nearest position), same resolution (nearest position), otherwise none. Monitors in `taken` are skipped by
/// the last two.
pub fn match_display(monitors: &[MonitorInfo], want: &DisplayRef, taken: &[usize]) -> Option<(usize, MatchKind)> {
    if let Some(i) = monitors.iter().position(|m| want.is_exactly(m)) {
        return Some((i, MatchKind::Exact));
    }
    if let Some(i) = monitors.iter().position(|m| want.is_same_device(m)) {
        return Some((i, MatchKind::SameDevice));
    }
    let free = |i: &usize| !taken.contains(i);
    let by_name = (0..monitors.len())
        .filter(free)
        .filter(|i| monitors[*i].name == want.name)
        .min_by_key(|i| (size_of(&monitors[*i]) != want.size, distance2(pos_of(&monitors[*i]), want.pos), *i));
    if let Some(i) = by_name {
        return Some((i, MatchKind::SameName));
    }
    (0..monitors.len())
        .filter(free)
        .filter(|i| size_of(&monitors[*i]) == want.size)
        .min_by_key(|i| (distance2(pos_of(&monitors[*i]), want.pos), *i))
        .map(|i| (i, MatchKind::SameResolution))
}

/// Decides the display of every window. `main` is the monitor of the main window.
///
/// Remembered displays resolve first, in four passes (exact, same device, same name, same resolution), so a window with a better
/// match is never robbed by a looser match of another window. Slots follow: slot n starts at the n-th display other
/// than the main one and moves on to the next free display when that one is used by another window. A looser match
/// or a slot never takes the main display.
#[cfg(test)]
pub fn plan(windows: &[WindowSpec], monitors: &[MonitorInfo], main: Option<usize>) -> Vec<(WindowRole, Placement)> {
    plan_held(windows, monitors, main, &[])
}

/// `plan` with the placement of some windows decided already (`held`, from `reconcile_outputs`): they keep it and
/// their displays are taken for the others. A held Scopes window still makes room for a new fullscreen output.
/// Without held windows this is `plan`.
fn plan_held(windows: &[WindowSpec], monitors: &[MonitorInfo], main: Option<usize>, held: &[(WindowRole, Placement)]) -> Vec<(WindowRole, Placement)> {
    let held_of = |role: WindowRole| held.iter().find(|(r, _)| *r == role).map(|(_, p)| *p);
    let mut out: Vec<(WindowRole, Placement)> = windows.iter().map(|w| (w.role, held_of(w.role).unwrap_or(Placement::Fallback))).collect();
    let fixed: Vec<bool> = windows.iter().map(|w| held_of(w.role).is_some()).collect();
    let mut taken: Vec<usize> = main.into_iter().chain(held.iter().filter_map(|(_, p)| p.monitor())).collect();
    // Exact and same-device matches are deliberate (they may sit on the main display).
    for pass in [MatchKind::Exact, MatchKind::SameDevice] {
        for (i, w) in windows.iter().enumerate() {
            let DisplayTarget::Display(want) = &w.target else { continue };
            if fixed[i] || out[i].1 != Placement::Fallback {
                continue;
            }
            let found = if pass == MatchKind::Exact { monitors.iter().position(|m| want.is_exactly(m)) } else { monitors.iter().position(|m| want.is_same_device(m)) };
            if let Some(m) = found {
                out[i].1 = Placement::On { monitor: m, how: pass };
                taken.push(m);
            }
        }
    }
    for pass in [MatchKind::SameName, MatchKind::SameResolution] {
        for (i, w) in windows.iter().enumerate() {
            let DisplayTarget::Display(want) = &w.target else { continue };
            if fixed[i] || out[i].1 != Placement::Fallback {
                continue;
            }
            if let Some((m, how)) = match_display(monitors, want, &taken) {
                if how == pass {
                    out[i].1 = Placement::On { monitor: m, how };
                    taken.push(m);
                }
            }
        }
    }
    let others = other_monitors(monitors, main);
    let mut slots: Vec<(u8, usize)> = windows
        .iter()
        .enumerate()
        .filter(|(i, _)| !fixed[*i])
        .filter_map(|(i, w)| if let DisplayTarget::Slot(n) = w.target { Some((n, i)) } else { None })
        .collect();
    slots.sort_unstable();
    for (n, i) in slots {
        let Some(start) = usize::from(n).checked_sub(2) else { continue };
        if let Some(m) = others.iter().skip(start).copied().find(|m| !taken.contains(m)) {
            out[i].1 = Placement::On { monitor: m, how: MatchKind::Slot };
            taken.push(m);
        }
    }
    // Fullscreen outputs must not overlap. Scopes are normal windows and do not
    // reserve a display; resolve them after the fullscreen outputs. Held outputs were checked by
    // `reconcile_outputs` already: they keep their display and block it.
    let mut blocked: Vec<usize> = held.iter().filter(|(r, _)| is_fullscreen_output(*r)).filter_map(|(_, p)| p.monitor()).collect();
    // A Scopes window that stays is not pushed away while another display is free (only its wanted display is).
    let scopes_held: Option<usize> = held.iter().find(|(r, _)| *r == WindowRole::Scopes).and_then(|(_, p)| p.monitor());
    for role in [WindowRole::Viewer, WindowRole::CleanFeed] {
        if held_of(role).is_some() {
            continue;
        }
        if let Some((_, placement)) = out.iter_mut().find(|(r, _)| *r == role) {
            let wanted = placement.monitor();
            let chosen = if wanted.is_some() && choose_free(monitors, main, wanted, &blocked) == wanted {
                wanted
            } else {
                let avoid: Vec<usize> = blocked.iter().copied().chain(scopes_held).collect();
                choose_free(monitors, main, wanted, &avoid).or_else(|| choose_free(monitors, main, wanted, &blocked))
            };
            // A window that may stay keeps its placement (and how it was matched): only a collision moves it.
            if chosen != wanted {
                *placement = chosen.map_or(Placement::Fallback, |monitor| Placement::On { monitor, how: MatchKind::Slot });
            }
            if let Some(i) = chosen { blocked.push(i); }
        }
    }
    if let Some((_, placement)) = out.iter_mut().find(|(r, _)| *r == WindowRole::Scopes) {
        if placement.monitor().is_some_and(|i| blocked.contains(&i)) {
            *placement = choose_free(monitors, None, main, &blocked)
                .map_or(Placement::Fallback, |monitor| Placement::On { monitor, how: MatchKind::Slot });
        }
    }
    out
}

// ------------------------------------------------------------- outputs on changed displays

/// Viewer and clean feed are fullscreen outputs: no two share a display, and none sits on the main window's display.
/// The Scopes window is a normal window and may share any display that no fullscreen output uses.
pub fn is_fullscreen_output(role: WindowRole) -> bool {
    matches!(role, WindowRole::Viewer | WindowRole::CleanFeed)
}

/// Why the clean feed is closed when it has to leave its display and no other one is free.
pub const NO_FREE_DISPLAY: &str = "no free display";

/// An output window: its role, the display it wants and the display it sits on (as it was when the window was put
/// there; `None` while it is not placed yet or stands in on the primary display).
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub role: WindowRole,
    pub target: DisplayTarget,
    pub on: Option<DisplayRef>,
}

/// What `reconcile_outputs` decides for an output after the displays changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputAction {
    /// Its display is still connected (perhaps renumbered, moved or at another resolution) and nothing else claims
    /// it: the window stays and follows the display's new bounds. The index is the display's place in the new list.
    Stay(usize),
    /// Its display is gone or now collides (or it had none yet): it goes to this display.
    MoveTo(usize),
    /// No display is free: a window on the primary display until its display returns (Viewer, Scopes).
    StandIn,
    /// No display is free: the clean feed closes, with the reason.
    Close(&'static str),
}

impl OutputAction {
    pub fn placement(self) -> Placement {
        match self {
            OutputAction::Stay(monitor) => Placement::On { monitor, how: MatchKind::SameDevice },
            OutputAction::MoveTo(monitor) => Placement::On { monitor, how: MatchKind::Slot },
            OutputAction::StandIn | OutputAction::Close(_) => Placement::Fallback,
        }
    }
}

/// The display in `monitors` that `d` describes, by identity rather than by index: the device path when it is known
/// (on both sides); otherwise the same name, resolution and position; otherwise the only display with that name, or
/// with that name and the old position or the old resolution. `None`: the display is gone (or cannot be told apart
/// from another one).
pub fn locate(d: &DisplayRef, monitors: &[MonitorInfo]) -> Option<usize> {
    if d.device.is_some() && monitors.iter().any(|m| m.device.is_some()) {
        return monitors.iter().position(|m| d.is_same_device(m));
    }
    if let Some(i) = monitors.iter().position(|m| d.is_exactly(m)) {
        return Some(i);
    }
    let named = |i: &usize| monitors[*i].name == d.name;
    let n = monitors.len();
    only_one((0..n).filter(named))
        .or_else(|| only_one((0..n).filter(|i| named(i) && pos_of(&monitors[*i]) == d.pos)))
        .or_else(|| only_one((0..n).filter(|i| named(i) && size_of(&monitors[*i]) == d.size)))
}

fn only_one(mut found: impl Iterator<Item = usize>) -> Option<usize> {
    match (found.next(), found.next()) {
        (Some(i), None) => Some(i),
        _ => None,
    }
}

/// The outputs that may stay where they are: their display is still connected and they do not collide. Fullscreen
/// outputs are checked first (Viewer before clean feed), so the Scopes window yields to them.
fn held_outputs(outputs: &[Output], monitors: &[MonitorInfo], main: Option<usize>) -> Vec<(WindowRole, Placement)> {
    let mut stays: Vec<(WindowRole, Placement)> = Vec::new();
    let mut claimed: Vec<usize> = Vec::new();
    for role in [WindowRole::Viewer, WindowRole::CleanFeed, WindowRole::Scopes] {
        let Some(o) = outputs.iter().find(|o| o.role == role) else { continue };
        let Some(i) = o.on.as_ref().and_then(|d| locate(d, monitors)) else { continue };
        if claimed.contains(&i) || (is_fullscreen_output(role) && Some(i) == main) {
            continue;
        }
        if is_fullscreen_output(role) {
            claimed.push(i);
        }
        stays.push((role, Placement::On { monitor: i, how: MatchKind::SameDevice }));
    }
    stays
}

/// Decides, after the set of displays changed (`monitors` is the new list, `main` the main window's display in it),
/// what happens to every output. An output that sits on a display only moves when that display is gone, or when it
/// now collides: a fullscreen output on the main window's display or on the display of another fullscreen output
/// (Viewer before clean feed), the Scopes window on a fullscreen output's display. Everything else stays where it is,
/// whatever index its display has now. The display list before the change is not needed: each output carries the
/// identity of its display (`Output::on`). Outputs that move, and outputs without a display yet, are placed like
/// `plan` places them (their target first, then the next free display).
pub fn reconcile_outputs(outputs: &[Output], monitors: &[MonitorInfo], main: Option<usize>) -> Vec<(WindowRole, OutputAction)> {
    let stays = held_outputs(outputs, monitors, main);
    let windows: Vec<WindowSpec> = outputs.iter().map(|o| WindowSpec { role: o.role, target: o.target.clone() }).collect();
    let planned = plan_held(&windows, monitors, main, &stays);
    outputs
        .iter()
        .map(|o| {
            let placement = planned.iter().find(|(r, _)| *r == o.role).map_or(Placement::Fallback, |(_, p)| *p);
            let stay_at = stays.iter().find(|(r, _)| *r == o.role).and_then(|(_, p)| p.monitor());
            let action = match placement.monitor() {
                Some(i) if Some(i) == stay_at => OutputAction::Stay(i),
                Some(i) => OutputAction::MoveTo(i),
                None if o.role == WindowRole::CleanFeed => OutputAction::Close(NO_FREE_DISPLAY),
                None => OutputAction::StandIn,
            };
            (o.role, action)
        })
        .collect()
}

/// Whether the clean feed was moved by the user (its own display menu) rather than by the system. `actual`: the
/// display it sits on now; `placed`: the display the workspace put it on; `placed_id`: that display's id when it was
/// placed. While the placed display is still connected, only another display counts as a choice (a renumbered
/// display is not one). When the placed display is gone the system moved the window: the display change decides
/// (`reconcile_outputs`), not this. Without a known placement the display id decides, as before.
pub fn feed_moved_by_user(actual: Option<usize>, placed: Option<&DisplayRef>, placed_id: Option<&str>, monitors: &[MonitorInfo]) -> bool {
    let Some(now) = actual.filter(|i| *i < monitors.len()) else { return false };
    match placed {
        Some(d) => locate(d, monitors).is_some_and(|was| was != now),
        None => placed_id != Some(monitors[now].id.as_str()),
    }
}

// ------------------------------------------------------------- disconnect / reconnect

/// What happened to a window when the monitor list was reconciled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// First placement on a display.
    Placed,
    /// First placement, but the wanted display is not connected: it sits on the primary display.
    Missing,
    /// Its display vanished.
    Lost,
    /// Its display is back.
    Restored,
    /// It moved to another display (rearranged or replaced).
    Moved,
    /// Its own display changed position or resolution; nothing to tell, only to remember.
    Refreshed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Action {
    pub role: WindowRole,
    pub placement: Placement,
    pub change: Change,
    /// The window is closed instead of placed (the clean feed without a free display), with the reason.
    pub closed: Option<&'static str>,
}

/// The windows the application wants (`windows`, the intended layout - never changed by a fallback) and where each
/// really sits (`placed`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Intent {
    pub windows: Vec<WindowSpec>,
    placed: Vec<(WindowRole, Option<DisplayRef>)>,
}

impl Intent {
    pub fn from_spec(spec: &WorkspaceSpec) -> Self {
        Self { windows: spec.windows.clone(), placed: Vec::new() }
    }

    pub fn has(&self, role: WindowRole) -> bool {
        self.windows.iter().any(|w| w.role == role)
    }

    /// Takes over where the windows of `old` sit, for windows with an unchanged target (a new workspace that keeps a
    /// window where it is must not move it).
    pub fn adopt_placement(&mut self, old: &Intent) {
        for w in &self.windows {
            if old.target(w.role) == Some(&w.target) {
                if let Some(p) = old.placed.iter().find(|(r, _)| *r == w.role) {
                    self.placed.push(p.clone());
                }
            }
        }
    }

    pub fn target(&self, role: WindowRole) -> Option<&DisplayTarget> {
        self.windows.iter().find(|w| w.role == role).map(|w| &w.target)
    }

    /// Adds a window (or changes the target of an existing one) and forgets where it sat, so the next `reconcile`
    /// places it.
    pub fn set(&mut self, role: WindowRole, target: DisplayTarget) {
        match self.windows.iter_mut().find(|w| w.role == role) {
            Some(w) => w.target = target,
            None => self.windows.push(WindowSpec { role, target }),
        }
        self.placed.retain(|(r, _)| *r != role);
    }

    /// Forgets where a window sits (it is not there any more), so the next `reconcile` places it again.
    pub fn forget(&mut self, role: WindowRole) {
        self.placed.retain(|(r, _)| *r != role);
    }

    /// The display a window was put on (`None`: not placed, or standing in on the primary display).
    pub fn placed_on(&self, role: WindowRole) -> Option<&DisplayRef> {
        self.placed.iter().find(|(r, _)| *r == role).and_then(|(_, d)| d.as_ref())
    }

    /// Takes over a window that already sits on a display (the user put it there): it wants that display now, and
    /// the next `reconcile` leaves it there while the display stays connected.
    pub fn adopt(&mut self, role: WindowRole, target: DisplayTarget, on: Option<DisplayRef>) {
        self.set(role, target);
        if let Some(d) = on {
            self.placed.push((role, Some(d)));
        }
    }

    pub fn remove(&mut self, role: WindowRole) {
        self.windows.retain(|w| w.role != role);
        self.placed.retain(|(r, _)| *r != role);
    }

    /// The first slot from 2 up that no other window asks for.
    pub fn free_slot(&self, except: WindowRole) -> u8 {
        (2u8..=8).find(|n| !self.windows.iter().any(|w| w.role != except && w.target == DisplayTarget::Slot(*n))).unwrap_or(2)
    }

    /// The default target of a window opened by hand: the first display slot no other window uses.
    pub fn default_target(&self, role: WindowRole) -> DisplayTarget {
        DisplayTarget::Slot(self.free_slot(role))
    }

    /// True while a window sits on the primary display because its display is missing.
    pub fn in_fallback(&self, role: WindowRole) -> bool {
        self.placed.iter().any(|(r, d)| *r == role && d.is_none())
    }

    /// Compares where the windows should be for the current monitors with where they sit and returns what must move.
    /// A window whose display is still connected stays on it (`reconcile_outputs`), even when the display was
    /// renumbered, moved or changed its resolution; only a lost display or a collision moves it. An empty monitor
    /// list means "unknown" (enumeration unavailable) and changes nothing.
    pub fn reconcile(&mut self, monitors: &[MonitorInfo], main: Option<usize>) -> Vec<Action> {
        if monitors.is_empty() {
            return Vec::new();
        }
        let outputs: Vec<Output> = self
            .windows
            .iter()
            .map(|w| Output {
                role: w.role,
                target: w.target.clone(),
                on: self.placed.iter().find(|(r, _)| *r == w.role).and_then(|(_, d)| d.clone()),
            })
            .collect();
        let mut actions = Vec::new();
        for (role, decision) in reconcile_outputs(&outputs, monitors, main) {
            let placement = decision.placement();
            let now = placement.monitor().map(|m| DisplayRef::of(&monitors[m]));
            let before = self.placed.iter().find(|(r, _)| *r == role).map(|(_, d)| d.clone());
            let change = match (before, &now) {
                (None, Some(_)) => Change::Placed,
                (None, None) => Change::Missing,
                (Some(old), new) if old == *new => continue,
                // Its display is still there (renumbered, moved or at another resolution): follow it, no notice.
                (Some(Some(_)), Some(_)) if matches!(decision, OutputAction::Stay(_)) => Change::Refreshed,
                (Some(Some(_)), None) => Change::Lost,
                (Some(None), Some(_)) => Change::Restored,
                (Some(Some(old)), Some(new)) => {
                    if same_display(&old, new, monitors) {
                        Change::Refreshed
                    } else {
                        Change::Moved
                    }
                }
                (Some(None), None) => continue,
            };
            self.placed.retain(|(r, _)| *r != role);
            self.placed.push((role, now));
            let closed = match decision {
                OutputAction::Close(reason) => Some(reason),
                _ => None,
            };
            actions.push(Action { role, placement, change, closed });
        }
        actions
    }
}

/// True when `new` is the monitor `old` described, whose position or resolution has changed: the same device
/// identity, or - without identities - the same name when only one connected monitor carries it.
fn same_display(old: &DisplayRef, new: &DisplayRef, monitors: &[MonitorInfo]) -> bool {
    if old.device.is_some() && new.device.is_some() {
        return old.device == new.device;
    }
    old.name == new.name && monitors.iter().filter(|m| m.name == new.name).count() == 1
}

/// The preset or saved workspace the current layout equals (panels and windows), if any: its slug or name.
pub fn active_key(store: &WorkspaceStore, current: &WorkspaceSpec) -> Option<String> {
    let same = |spec: &WorkspaceSpec| spec.windows == current.windows && spec.layout.clone().sanitized() == current.layout.clone().sanitized();
    Preset::ALL
        .into_iter()
        .find(|p| same(&p.spec()))
        .map(|p| p.slug().to_owned())
        .or_else(|| store.custom.iter().find(|w| same(&w.spec)).map(|w| w.name.clone()))
}

/// Text for the status bar.
pub fn describe(action: &Action) -> Option<String> {
    let name = action.role.label();
    match action.change {
        Change::Placed | Change::Refreshed => None,
        Change::Missing => Some(format!("{name}: its display is not connected, shown on the primary display for now")),
        Change::Lost => Some(format!("{name}: its display was disconnected, moved to the primary display")),
        Change::Restored => Some(format!("{name}: its display is back, moved there again")),
        Change::Moved => Some(format!("{name}: moved to another display")),
    }
}

/// How long the main window must stay on a new display before the windows are re-planned (dragging across displays
/// must not make the secondary windows jump around).
pub const MAIN_MOVE_DEBOUNCE: Duration = Duration::from_millis(1000);

/// Decides when the monitor situation has changed enough to reconcile the windows again: the list of displays, the
/// primary display or (debounced) the display of the main window.
#[derive(Debug, Default)]
pub struct DisplayWatch {
    seen: bool,
    ids: Vec<String>,
    rects: Vec<String>,
    primary: Option<usize>,
    main: Option<String>,
    pending: Option<(String, Instant)>,
}

impl DisplayWatch {
    /// `main` is the index of the display the main window sits on now, if known. Returns true when the windows must be
    /// reconciled. An empty list (enumeration failed) never triggers.
    pub fn observe(&mut self, monitors: &[MonitorInfo], main: Option<usize>, now: Instant) -> bool {
        if monitors.is_empty() {
            return false;
        }
        let ids: Vec<String> = monitors.iter().map(|m| m.id.clone()).collect();
        let primary = monitors.iter().position(|m| m.primary);
        // Moving or resizing a display changes its rectangle: the windows are placed again too.
        let rects: Vec<String> = monitors.iter().map(|m| format!("{}{:?}", m.id, m.rect)).collect();
        if !self.seen || ids != self.ids || primary != self.primary || rects != self.rects {
            self.seen = true;
            self.main = main.map(|i| monitors[i].id.clone()).or_else(|| self.main.take().filter(|m| ids.contains(m)));
            self.ids = ids;
            self.rects = rects;
            self.primary = primary;
            self.pending = None;
            return true;
        }
        // Unknown (the window was not shown yet): keep the last display.
        let Some(main_id) = main.map(|i| monitors[i].id.clone()) else { return false };
        if self.main.as_ref() == Some(&main_id) {
            self.pending = None;
            return false;
        }
        match &self.pending {
            Some((id, since)) if *id == main_id => {
                if now.duration_since(*since) >= MAIN_MOVE_DEBOUNCE {
                    self.main = Some(main_id);
                    self.pending = None;
                    false
                } else {
                    false
                }
            }
            _ => {
                self.pending = Some((main_id, now));
                false
            }
        }
    }

    /// Index of the settled main display in `monitors`.
    pub fn main_index(&self, monitors: &[MonitorInfo]) -> Option<usize> {
        let id = self.main.as_ref()?;
        monitors.iter().position(|m| &m.id == id)
    }
}

// ------------------------------------------------------------- a window outside every display

/// The strip at the top of a window (its title bar) that must stay reachable.
const GRAB_STRIP: u32 = 40;
/// Least width / height of that strip that has to lie on a display for the window to count as reachable.
const GRAB_MIN: (i64, i64) = (48, 24);

/// Remembers which windows lay outside every display at the last look: a window is only brought back when it is
/// still there at the next look (a drag across a gap between displays, or a display that is still switching, passes).
#[derive(Debug, Default)]
pub struct RescueDebounce {
    last: Vec<String>,
}

impl RescueDebounce {
    /// `now`: the windows that are unreachable now. Returns those that were unreachable at the previous look too.
    pub fn confirm(&mut self, now: Vec<String>) -> Vec<String> {
        let both = now.iter().filter(|n| self.last.contains(n)).cloned().collect();
        self.last = now;
        both
    }
}

/// Where a window has to go (and how big it may stay) after its display vanished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rescue {
    pub pos: [i32; 2],
    pub size: [u32; 2],
}

fn overlap(a: (i64, i64, i64, i64), b: (i64, i64, i64, i64)) -> (i64, i64) {
    let w = (a.0 + a.2).min(b.0 + b.2) - a.0.max(b.0);
    let h = (a.1 + a.3).min(b.1 + b.3) - a.1.max(b.1);
    (w.max(0), h.max(0))
}

/// True when enough of the window's title strip lies on one display to grab it. An empty monitor list means
/// "unknown" and counts as reachable.
pub fn is_reachable(pos: [i32; 2], size: [u32; 2], monitors: &[MonitorInfo]) -> bool {
    if monitors.is_empty() {
        return true;
    }
    let strip = (i64::from(pos[0]), i64::from(pos[1]), i64::from(size[0]), i64::from(size[1].min(GRAB_STRIP)));
    let need = (GRAB_MIN.0.min(strip.2), GRAB_MIN.1.min(strip.3));
    monitors.iter().any(|m| {
        let r = (i64::from(m.rect[0]), i64::from(m.rect[1]), i64::from(m.rect[2]), i64::from(m.rect[3]));
        let (w, h) = overlap(strip, r);
        w >= need.0 && h >= need.1
    })
}

/// `None` while the window is reachable; otherwise its new place: centred on the primary display (the first one when
/// none is marked primary), made smaller when it does not fit there.
pub fn rescue(pos: [i32; 2], size: [u32; 2], monitors: &[MonitorInfo]) -> Option<Rescue> {
    if is_reachable(pos, size, monitors) {
        return None;
    }
    let m = monitors.iter().find(|m| m.primary).or_else(|| monitors.first())?;
    let size = [size[0].min(m.rect[2].max(1) as u32), size[1].min(m.rect[3].max(1) as u32)];
    let x = m.rect[0] + (m.rect[2] - size[0] as i32) / 2;
    let y = m.rect[1] + (m.rect[3] - size[1] as i32) / 2;
    Some(Rescue { pos: [x, y], size })
}

/// Where a window of `fraction` of a display's size sits on it: centred, stepped diagonally by `cascade` (windows that
/// share the primary display must not hide each other).
pub fn centred_on(m: &MonitorInfo, fraction: f32, cascade: u32) -> Rescue {
    let f = fraction.clamp(0.2, 1.0);
    let size = [((m.rect[2] as f32 * f) as u32).max(1), ((m.rect[3] as f32 * f) as u32).max(1)];
    let step = 32 * cascade as i32;
    let x = (m.rect[0] + (m.rect[2] - size[0] as i32) / 2 + step).min(m.rect[0] + m.rect[2] - size[0] as i32).max(m.rect[0]);
    let y = (m.rect[1] + (m.rect[3] - size[1] as i32) / 2 + step).min(m.rect[1] + m.rect[3] - size[1] as i32).max(m.rect[1]);
    Rescue { pos: [x, y], size }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(id: &str, name: &str, rect: [i32; 4], primary: bool) -> MonitorInfo {
        MonitorInfo { id: id.into(), name: name.into(), rect, primary, device: None }
    }

    fn setup() -> Vec<MonitorInfo> {
        vec![mon("d1", "Left", [0, 0, 1920, 1080], true), mon("d2", "Right", [1920, 0, 2560, 1440], false), mon("d3", "Far", [4480, 0, 1920, 1080], false)]
    }

    #[test]
    fn free_display_choice_skips_occupied_and_reports_exhaustion() {
        let monitors = setup();
        assert_eq!(choose_free(&monitors, Some(0), Some(1), &[1]), Some(2));
        assert_eq!(choose_free(&monitors, Some(0), Some(1), &[1, 2]), None);
    }

    #[test]
    fn occupancy_excludes_own_output_and_ignores_scopes() {
        let monitors = setup();
        let reasons = |role| occupied(&monitors, Some("d1"), Some("d2"), Some("d3"), Some("d3"), role)
            .into_iter().map(|(_, _, reason)| reason).collect::<Vec<_>>();
        assert_eq!(reasons(WindowRole::CleanFeed), vec![Some("main window"), Some("detached viewer"), None]);
        assert_eq!(reasons(WindowRole::Viewer), vec![Some("main window"), None, Some("clean feed")]);
        assert!(occupied(&monitors, None, None, Some("d2"), None, WindowRole::Viewer).iter().all(|r| r.2.is_none()));
        assert!(occupied(&[], None, None, None, None, WindowRole::Viewer).is_empty());
    }

    // ------------------------------------------------------------- presets and the store

    #[test]
    fn presets_have_the_documented_windows() {
        assert!(Preset::Single.spec().windows.is_empty());
        let roles = |p: Preset| p.spec().windows.iter().map(|w| w.role).collect::<Vec<_>>();
        assert_eq!(roles(Preset::Dual), vec![WindowRole::Viewer]);
        assert_eq!(roles(Preset::DualScopes), vec![WindowRole::Viewer, WindowRole::Scopes]);
        assert_eq!(roles(Preset::DualScopesClean), vec![WindowRole::Viewer, WindowRole::Scopes, WindowRole::CleanFeed]);
        assert_eq!(roles(Preset::CleanOnly), vec![WindowRole::CleanFeed]);
        // Scopes in a window are not docked as well.
        assert!(!Preset::DualScopes.spec().layout.scopes);
        assert!(Preset::Dual.spec().layout.scopes);
        for p in Preset::ALL {
            assert_eq!(Preset::from_key(p.slug()), Some(p));
            assert_eq!(Preset::from_key(&p.name().to_uppercase()), Some(p));
            assert_eq!(p.spec().layout, p.spec().layout.sanitized());
        }
    }

    #[test]
    fn names_are_checked() {
        assert_eq!(WorkspaceStore::check_name("  Colour grade  ").unwrap(), "Colour grade");
        assert!(WorkspaceStore::check_name("   ").is_err());
        assert!(WorkspaceStore::check_name(&"x".repeat(MAX_NAME + 1)).is_err());
        assert!(WorkspaceStore::check_name(&"x".repeat(MAX_NAME)).is_ok());
        assert!(WorkspaceStore::check_name("a\nb").is_err());
        assert!(WorkspaceStore::check_name("dual").is_err());
        assert!(WorkspaceStore::check_name("Dual + Scopes").is_err());
    }

    #[test]
    fn save_replace_rename_delete_and_default() {
        let mut s = WorkspaceStore::default();
        let spec = Preset::DualScopes.spec();
        assert_eq!(s.save_as(" Grading ", spec.clone()).unwrap(), "Grading");
        // Same name (any case) replaces.
        let other = Preset::Dual.spec();
        s.save_as("grading", other.clone()).unwrap();
        assert_eq!(s.custom.len(), 1);
        assert_eq!(s.resolve("GRADING"), Some(other));
        assert!(s.save_as("Single", spec.clone()).is_err());

        s.save_as("Review", spec).unwrap();
        assert!(s.set_default(Some("grading")).is_ok());
        assert!(s.is_default("Grading"));
        assert_eq!(s.rename("grading", "Colour").unwrap(), "Colour");
        assert!(s.is_default("Colour"), "the default follows a rename");
        assert!(s.rename("Colour", "review").is_err(), "a name in use");
        assert!(s.rename("nothing", "x").is_err());
        assert!(s.rename("Colour", "dual").is_err());
        assert!(s.rename("Colour", "COLOUR").is_ok(), "the own name in another case is fine");

        assert!(s.set_default(Some("missing")).is_err());
        assert!(s.set_default(Some("Dual + Scopes")).is_ok());
        assert_eq!(s.default.as_deref(), Some("dual-scopes"), "a preset is stored by its slug");
        assert!(s.is_default("dual-scopes") && s.is_default("Dual + Scopes"));
        s.set_default(Some("review")).unwrap();
        assert!(s.delete("REVIEW"));
        assert_eq!(s.default, None, "deleting the default clears it");
        assert!(!s.delete("review"));
        assert_eq!(s.custom.len(), 1);
    }

    #[test]
    fn store_round_trips_through_json_and_a_file() {
        let mut s = WorkspaceStore::default();
        let mut spec = Preset::DualScopesClean.spec();
        spec.layout.graph_frac = 0.45;
        spec.windows[1].target = DisplayTarget::Display(DisplayRef { name: "Right".into(), size: [2560, 1440], pos: [1920, 0], device: None });
        s.save_as("Studio", spec.clone()).unwrap();
        s.set_default(Some("Studio")).unwrap();
        s.session = Some(Preset::Dual.spec());
        s.prefer(WindowRole::Scopes, Some(DisplayTarget::Slot(3)));
        assert_eq!(WorkspaceStore::from_json(&s.to_json()), s);

        let dir = std::env::temp_dir().join(format!("rawgraph-workspaces-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workspaces.json");
        s.save(&path);
        assert_eq!(WorkspaceStore::load(&path), s);
        assert_eq!(WorkspaceStore::load(&dir.join("missing.json")), WorkspaceStore::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_and_foreign_files_load_leniently() {
        assert_eq!(WorkspaceStore::from_json(""), WorkspaceStore::default());
        assert_eq!(WorkspaceStore::from_json("garbage"), WorkspaceStore::default());
        assert_eq!(WorkspaceStore::from_json("[1,2]"), WorkspaceStore::default());
        // One unreadable window (a role of a newer build), a wild number and a name clash: the rest survives.
        let text = r#"{
            "custom": [
              {"name": "Good", "spec": {"layout": {"graph_frac": 9, "gallery": false},
                 "windows": [{"role":"Scopes","target":{"Slot":3}}, {"role":"Hologram","target":{"Slot":2}}, {"role":"Viewer","target":{"Slot":1}}]}},
              {"name": "good", "spec": {}},
              {"name": "dual", "spec": {}},
              {"spec": {}},
              {"name": "NoSpec"}
            ],
            "default": "missing",
            "session": {"windows": [{"role":"CleanFeed","target":{"Slot":2}}, {"role":"CleanFeed","target":{"Slot":4}}]}
        }"#;
        let s = WorkspaceStore::from_json(text);
        assert_eq!(s.custom.len(), 1);
        let good = &s.custom[0];
        assert_eq!(good.name, "Good");
        assert_eq!(good.spec.windows, vec![WindowSpec { role: WindowRole::Scopes, target: DisplayTarget::Slot(3) }]);
        assert!(!good.spec.layout.gallery);
        assert_eq!(good.spec.layout.graph_frac, crate::layout::GRAPH_RANGE.1);
        assert_eq!(s.default, None, "a default that does not exist is dropped");
        assert_eq!(s.session.unwrap().windows.len(), 1, "one window per role");
    }

    #[test]
    fn a_file_of_the_egui_app_still_loads() {
        // The egui store has more fields (device identity, scopes_pos, its own panel sizes): they are ignored, the
        // names, windows and the default are kept.
        let text = r#"{"custom":[{"name":"Edit","spec":{"layout":{"show_filmstrip":true,"filmstrip_w":232.0,"scopes_pos":"BottomRight"},
            "windows":[{"role":"Viewer","target":{"Display":{"name":"DELL","size":[2560,1440],"pos":[1920,0],"device":"x"}}}]}}],
            "default":"Edit","preferred":[{"role":"Scopes","target":{"Slot":3}}]}"#;
        let s = WorkspaceStore::from_json(text);
        assert_eq!(s.custom.len(), 1);
        assert_eq!(s.custom[0].spec.layout, PanelLayout::default());
        assert!(matches!(&s.custom[0].spec.windows[0].target, DisplayTarget::Display(d) if d.name == "DELL" && d.size == [2560, 1440]));
        assert_eq!(s.default.as_deref(), Some("Edit"));
        assert_eq!(s.preferred_target(WindowRole::Scopes), Some(&DisplayTarget::Slot(3)));
    }

    #[test]
    fn resolve_sanitizes_saved_layouts_and_prefers_presets() {
        let mut s = WorkspaceStore::default();
        let mut spec = Preset::Single.spec();
        spec.layout.graph_frac = 7.0;
        s.custom.push(NamedWorkspace { name: "Wild".into(), spec });
        assert_eq!(s.resolve("wild").unwrap().layout.graph_frac, crate::layout::GRAPH_RANGE.1);
        assert_eq!(s.resolve(" Single "), Some(Preset::Single.spec()));
        assert_eq!(s.resolve("nope"), None);
    }

    #[test]
    fn foreign_entries_survive_a_round_trip() {
        let text = r#"{"custom":[{"name":"Mine","spec":{}},{"name":"Future","spec":{},"gadget":{"x":1}},{"weird":true}],
            "tomorrow":{"a":[1,2]},"default":null}"#;
        let s = WorkspaceStore::from_json(text);
        assert_eq!(s.custom.len(), 2);
        let again: serde_json::Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(again["tomorrow"]["a"][1], 2);
        let custom = again["custom"].as_array().unwrap();
        assert!(custom.iter().any(|e| e.get("weird").is_some()), "an entry that cannot be read is written back as it was");
        assert_eq!(WorkspaceStore::from_json(&s.to_json()), s);
    }

    #[test]
    fn an_unreadable_file_is_backed_up_and_never_silently_replaced() {
        let dir = std::env::temp_dir().join(format!("rawgraph-ws-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workspaces.json");
        std::fs::write(&path, "{ this is not json").unwrap();
        let (store, note) = WorkspaceStore::load_checked(&path);
        assert_eq!(store.custom.len(), 0);
        assert!(note.unwrap().contains(".bad"));
        let backups: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.to_string_lossy().ends_with(".bad")).collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), "{ this is not json");
        // A missing file is no problem and no note; saving leaves no temporary file.
        let (_, none) = WorkspaceStore::load_checked(&dir.join("nothing.json"));
        assert!(none.is_none());
        let mut s = WorkspaceStore::default();
        s.save_as("A", Preset::Dual.spec()).unwrap();
        s.save(&path);
        assert_eq!(WorkspaceStore::load(&path), s);
        assert!(std::fs::read_dir(&dir).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
        // When the file could not be backed up, nothing is written.
        let guarded = WorkspaceStore { read_only: true, ..WorkspaceStore::default() };
        guarded.save(&dir.join("never.json"));
        assert!(!dir.join("never.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn device_identity_tells_identical_monitors_apart_and_follows_a_monitor() {
        let mut a = mon("a", "Same", [0, 0, 1920, 1080], true);
        let mut b = mon("b", "Same", [1920, 0, 1920, 1080], false);
        a.device = Some("dev-a".into());
        b.device = Some("dev-b".into());
        let want = DisplayRef::of(&b);
        assert!(want.is_exactly(&b) && !want.is_exactly(&a));
        // The monitors swapped places: the device still finds its monitor.
        let mut swapped = vec![b.clone(), a.clone()];
        swapped[0].rect = [0, 0, 1920, 1080];
        swapped[1].rect = [1920, 0, 1920, 1080];
        assert_eq!(match_display(&swapped, &want, &[]), Some((0, MatchKind::SameDevice)));
        // A resolution change of a monitor with a known device is a refresh, not a move.
        let mut intent = Intent::from_spec(&WorkspaceSpec { layout: PanelLayout::default(), windows: vec![WindowSpec { role: WindowRole::Viewer, target: DisplayTarget::Display(want) }] });
        let ms = vec![a.clone(), b.clone()];
        intent.reconcile(&ms, Some(0));
        b.rect = [1920, 0, 1280, 720];
        let act = intent.reconcile(&[a, b], Some(0));
        assert_eq!(act[0].change, Change::Refreshed);
        // An old file without device identities still reads.
        let r: DisplayRef = serde_json::from_str(r#"{"name":"X","size":[1,2],"pos":[3,4]}"#).unwrap();
        assert_eq!(r.device, None);
    }

    #[test]
    fn rescue_waits_for_a_second_look() {
        let mut d = RescueDebounce::default();
        assert!(d.confirm(vec!["Scopes".into()]).is_empty());
        assert_eq!(d.confirm(vec!["Scopes".into(), "Viewer".into()]), vec!["Scopes".to_owned()]);
        assert_eq!(d.confirm(vec!["Viewer".into()]), vec!["Viewer".to_owned()]);
        assert!(d.confirm(vec![]).is_empty());
        assert!(d.confirm(vec!["Viewer".into()]).is_empty(), "it came back in between");
    }

    #[test]
    fn the_active_workspace_is_found_by_its_content() {
        let mut store = WorkspaceStore::default();
        assert_eq!(active_key(&store, &Preset::DualScopes.spec()), Some("dual-scopes".to_owned()));
        let mut mine = Preset::Dual.spec();
        mine.layout.graph_frac = 0.5;
        store.save_as("Mine", mine.clone()).unwrap();
        assert_eq!(active_key(&store, &mine), Some("Mine".to_owned()));
        mine.layout.graph_frac = 0.55;
        assert_eq!(active_key(&store, &mine), None);
    }

    #[test]
    fn a_forgotten_window_is_placed_again() {
        let m = setup();
        let mut i = Intent::from_spec(&Preset::CleanOnly.spec());
        i.reconcile(&m, Some(0));
        assert!(i.reconcile(&m, Some(0)).is_empty());
        i.forget(WindowRole::CleanFeed);
        assert_eq!(i.reconcile(&m, Some(0))[0].change, Change::Placed);
    }

    // ------------------------------------------------------------- display matching

    fn win(role: WindowRole, target: DisplayTarget) -> WindowSpec {
        WindowSpec { role, target }
    }

    #[test]
    fn slots_count_displays_other_than_the_main_one_from_the_left() {
        let m = setup();
        let w = [win(WindowRole::Viewer, DisplayTarget::Slot(2)), win(WindowRole::Scopes, DisplayTarget::Slot(3))];
        let p = plan(&w, &m, Some(0));
        assert_eq!(p[0].1.monitor(), Some(1));
        assert_eq!(p[1].1.monitor(), Some(2));
        // Main window on the right display: slot 2 is the left one.
        let p = plan(&w, &m, Some(1));
        assert_eq!((p[0].1.monitor(), p[1].1.monitor()), (Some(0), Some(2)));
        // Not enough displays: the window falls back.
        let p = plan(&w, &m[..2], Some(0));
        assert_eq!((p[0].1.monitor(), p[1].1), (Some(1), Placement::Fallback));
    }

    #[test]
    fn two_windows_never_share_a_display_by_slot() {
        let m = setup();
        let w = [win(WindowRole::Viewer, DisplayTarget::Slot(2)), win(WindowRole::CleanFeed, DisplayTarget::Slot(2))];
        let p = plan(&w, &m, Some(0));
        assert_eq!((p[0].1.monitor(), p[1].1.monitor()), (Some(1), Some(2)));
    }

    #[test]
    fn remembered_displays_match_exactly_then_by_name_then_by_resolution() {
        let m = setup();
        let exact = DisplayRef::of(&m[2]);
        assert_eq!(match_display(&m, &exact, &[]), Some((2, MatchKind::Exact)));
        let moved = DisplayRef { name: "Far".into(), size: [1920, 1080], pos: [9000, 0], device: None };
        assert_eq!(match_display(&m, &moved, &[]), Some((2, MatchKind::SameName)));
        let renamed = DisplayRef { name: "Other".into(), size: [2560, 1440], pos: [0, 0], device: None };
        assert_eq!(match_display(&m, &renamed, &[]), Some((1, MatchKind::SameResolution)));
        assert_eq!(match_display(&m, &renamed, &[1]), None);
        let nothing = DisplayRef { name: "Other".into(), size: [800, 600], pos: [0, 0], device: None };
        assert_eq!(match_display(&m, &nothing, &[]), None);
    }

    #[test]
    fn a_better_match_is_not_robbed_by_a_looser_one() {
        // Two identical monitors: each window keeps its own by position.
        let m = vec![mon("a", "Same", [0, 0, 1920, 1080], true), mon("b", "Same", [1920, 0, 1920, 1080], false), mon("c", "Same", [3840, 0, 1920, 1080], false)];
        let w = [win(WindowRole::Viewer, DisplayTarget::Display(DisplayRef::of(&m[2]))), win(WindowRole::Scopes, DisplayTarget::Display(DisplayRef::of(&m[1])))];
        let p = plan(&w, &m, Some(0));
        assert_eq!((p[0].1.monitor(), p[1].1.monitor()), (Some(2), Some(1)));
    }

    // ------------------------------------------------------------- display loss

    #[test]
    fn a_window_follows_its_display_away_and_back() {
        let all = setup();
        let w = WorkspaceSpec::with(PanelLayout::default(), &[(WindowRole::Viewer, 2), (WindowRole::Scopes, 3)]);
        let mut intent = Intent::from_spec(&w);
        let first = intent.reconcile(&all, Some(0));
        assert!(first.iter().all(|a| a.change == Change::Placed));
        assert_eq!(intent.reconcile(&all, Some(0)), vec![], "nothing changed");

        // The third display is unplugged: Scopes go to the primary display, the intent keeps wanting display 3.
        let two = &all[..2];
        let lost = intent.reconcile(two, Some(0));
        assert_eq!(lost.len(), 1);
        assert_eq!((lost[0].role, lost[0].change, lost[0].placement), (WindowRole::Scopes, Change::Lost, Placement::Fallback));
        assert!(intent.in_fallback(WindowRole::Scopes) && !intent.in_fallback(WindowRole::Viewer));
        assert_eq!(intent.target(WindowRole::Scopes), Some(&DisplayTarget::Slot(3)));
        assert!(describe(&lost[0]).unwrap().contains("primary display"));

        // It comes back: the window returns.
        let back = intent.reconcile(&all, Some(0));
        assert_eq!((back[0].role, back[0].change, back[0].placement.monitor()), (WindowRole::Scopes, Change::Restored, Some(2)));
        assert!(!intent.in_fallback(WindowRole::Scopes));
    }

    #[test]
    fn a_window_whose_display_is_missing_at_the_start_is_reported_once() {
        let one = &setup()[..1];
        let w = WorkspaceSpec::with(PanelLayout::default(), &[(WindowRole::CleanFeed, 2)]);
        let mut intent = Intent::from_spec(&w);
        let a = intent.reconcile(one, Some(0));
        assert_eq!((a[0].change, a[0].placement), (Change::Missing, Placement::Fallback));
        assert!(intent.reconcile(one, Some(0)).is_empty());
        assert!(intent.reconcile(&[], Some(0)).is_empty(), "no monitor list: unknown, nothing moves");
    }

    #[test]
    fn a_resized_display_refreshes_its_window_without_a_notice() {
        let mut m = setup();
        let w = WorkspaceSpec::with(PanelLayout::default(), &[(WindowRole::Viewer, 2)]);
        let mut intent = Intent::from_spec(&w);
        intent.reconcile(&m, Some(0));
        m[1].rect = [1920, 0, 1920, 1080];
        let a = intent.reconcile(&m, Some(0));
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].change, Change::Refreshed);
        assert_eq!(describe(&a[0]), None);
    }

    #[test]
    fn a_new_workspace_keeps_windows_that_stay_where_they_are() {
        let m = setup();
        let mut intent = Intent::from_spec(&Preset::DualScopes.spec());
        intent.reconcile(&m, Some(0));
        let mut next = Intent::from_spec(&Preset::DualScopesClean.spec());
        next.adopt_placement(&intent);
        let a = next.reconcile(&m, Some(0));
        // Three displays: the viewer stays on 2. The clean feed (fullscreen) never goes onto the main window's
        // display, so it takes display 3 and the Scopes window (a normal window) moves next to the main window.
        assert!(a.iter().all(|x| x.role != WindowRole::Viewer), "the viewer stays where it is");
        let feed = a.iter().find(|x| x.role == WindowRole::CleanFeed).expect("the clean feed is new");
        assert_eq!(feed.placement.monitor(), Some(2));
        let scopes = a.iter().find(|x| x.role == WindowRole::Scopes).expect("the scopes make room");
        assert_eq!(scopes.placement.monitor(), Some(0));
        assert_eq!(a.len(), 2);
    }

    #[test]
    fn with_enough_displays_only_the_clean_feed_is_new() {
        let mut m = setup();
        m.push(mon("d4", "Fourth", [6400, 0, 1920, 1080], false));
        let mut intent = Intent::from_spec(&Preset::DualScopes.spec());
        intent.reconcile(&m, Some(0));
        let mut next = Intent::from_spec(&Preset::DualScopesClean.spec());
        next.adopt_placement(&intent);
        let a = next.reconcile(&m, Some(0));
        assert_eq!(a.len(), 1, "only the clean feed is new");
        assert_eq!(a[0].role, WindowRole::CleanFeed);
        assert_eq!(a[0].placement.monitor(), Some(3));
    }

    #[test]
    fn free_slots_and_targets() {
        let mut i = Intent::from_spec(&Preset::Dual.spec());
        assert_eq!(i.default_target(WindowRole::Scopes), DisplayTarget::Slot(3));
        assert_eq!(i.default_target(WindowRole::Viewer), DisplayTarget::Slot(2), "its own slot does not count");
        i.set(WindowRole::Scopes, DisplayTarget::Slot(3));
        assert!(i.has(WindowRole::Scopes));
        i.remove(WindowRole::Viewer);
        assert!(!i.has(WindowRole::Viewer));
        assert_eq!(i.default_target(WindowRole::CleanFeed), DisplayTarget::Slot(2));
    }

    #[test]
    fn the_watch_triggers_on_display_changes_and_debounces_the_main_window() {
        let m = setup();
        let mut w = DisplayWatch::default();
        let t0 = Instant::now();
        assert!(w.observe(&m, Some(0), t0), "first look");
        assert!(!w.observe(&m, Some(0), t0 + Duration::from_secs(2)));
        assert!(w.observe(&m[..2], Some(0), t0 + Duration::from_secs(4)), "a display vanished");
        assert!(!w.observe(&[], Some(0), t0 + Duration::from_secs(6)), "an empty list never triggers");
        let mut moved = m[..2].to_vec();
        moved[1].rect[2] = 1280;
        assert!(w.observe(&moved, Some(0), t0 + Duration::from_secs(8)), "a display changed its resolution");
        // The main window changes its display: only after it stayed for the debounce time.
        assert!(!w.observe(&moved, Some(1), t0 + Duration::from_secs(10)));
        assert!(!w.observe(&moved, Some(1), t0 + Duration::from_millis(10_500)));
        assert!(!w.observe(&moved, Some(1), t0 + Duration::from_millis(11_100)));
        assert_eq!(w.main_index(&moved), Some(1));
        // Dragging over and back again within the debounce time changes nothing.
        assert!(!w.observe(&moved, Some(0), t0 + Duration::from_secs(20)));
        assert!(!w.observe(&moved, Some(1), t0 + Duration::from_millis(20_300)));
        assert!(!w.observe(&moved, Some(1), t0 + Duration::from_secs(30)));
    }

    // ------------------------------------------------------------- outputs on changed displays

    fn dev(id: &str, name: &str, rect: [i32; 4], primary: bool) -> MonitorInfo {
        MonitorInfo { device: Some(format!("dev-{id}")), ..mon(id, name, rect, primary) }
    }

    /// Main window on `d1`, viewer on `d2`, clean feed on `d3`, Scopes on `d4`, all with device identities.
    fn four() -> Vec<MonitorInfo> {
        vec![
            dev("d1", "Main", [0, 0, 1920, 1080], true),
            dev("d2", "Left", [1920, 0, 1920, 1080], false),
            dev("d3", "Feed", [3840, 0, 1920, 1080], false),
            dev("d4", "Side", [5760, 0, 1920, 1080], false),
        ]
    }

    fn outputs_on(m: &[MonitorInfo]) -> Vec<Output> {
        let on = |i: usize| Some(DisplayRef::of(&m[i]));
        vec![
            Output { role: WindowRole::Viewer, target: DisplayTarget::Slot(2), on: on(1) },
            Output { role: WindowRole::CleanFeed, target: DisplayTarget::Display(DisplayRef::of(&m[2])), on: on(2) },
            Output { role: WindowRole::Scopes, target: DisplayTarget::Slot(4), on: on(3) },
        ]
    }

    fn action(a: &[(WindowRole, OutputAction)], role: WindowRole) -> OutputAction {
        a.iter().find(|(r, _)| *r == role).map(|(_, x)| *x).expect("every output gets a decision")
    }

    #[test]
    fn unplugging_an_unrelated_display_moves_nothing() {
        let mut m = four();
        let outputs = outputs_on(&m);
        // A fifth display comes and goes again: the others keep their places.
        m.push(dev("d5", "Extra", [7680, 0, 1920, 1080], false));
        let a = reconcile_outputs(&outputs, &m, Some(0));
        assert!(a.iter().all(|(_, x)| matches!(x, OutputAction::Stay(_))), "{a:?}");
        m.pop();
        let a = reconcile_outputs(&outputs, &m, Some(0));
        assert_eq!(a, vec![(WindowRole::Viewer, OutputAction::Stay(1)), (WindowRole::CleanFeed, OutputAction::Stay(2)), (WindowRole::Scopes, OutputAction::Stay(3))]);
        // Unplugging the Scopes display does not touch the fullscreen outputs.
        let three = m[..3].to_vec();
        let a = reconcile_outputs(&outputs, &three, Some(0));
        assert_eq!(action(&a, WindowRole::Viewer), OutputAction::Stay(1));
        assert_eq!(action(&a, WindowRole::CleanFeed), OutputAction::Stay(2));
        assert_eq!(action(&a, WindowRole::Scopes), OutputAction::StandIn, "no free display for the Scopes window: it stands in");
    }

    #[test]
    fn unplugging_the_feed_display_moves_it_to_a_free_one_or_closes_it() {
        let m = four();
        let outputs = outputs_on(&m);
        // The feed's display goes: the Scopes display is the only free one (Scopes are no fullscreen output); the
        // Scopes window makes room only when nothing else is free.
        let without_feed = vec![m[0].clone(), m[1].clone(), m[3].clone()];
        let a = reconcile_outputs(&outputs, &without_feed, Some(0));
        assert_eq!(action(&a, WindowRole::Viewer), OutputAction::Stay(1));
        assert_eq!(action(&a, WindowRole::CleanFeed), OutputAction::MoveTo(2));
        assert_eq!(action(&a, WindowRole::Scopes), OutputAction::MoveTo(0), "the Scopes window goes next to the main window");
        // With a spare display the Scopes window is left alone.
        let mut spare = without_feed.clone();
        spare.push(dev("d5", "Spare", [7680, 0, 1920, 1080], false));
        let a = reconcile_outputs(&outputs, &spare, Some(0));
        assert_eq!(action(&a, WindowRole::CleanFeed), OutputAction::MoveTo(3));
        assert_eq!(action(&a, WindowRole::Scopes), OutputAction::Stay(2));
        // Only the main window's and the viewer's displays are left: the feed closes and says why.
        let a = reconcile_outputs(&outputs, &m[..2], Some(0));
        assert_eq!(action(&a, WindowRole::Viewer), OutputAction::Stay(1));
        assert_eq!(action(&a, WindowRole::CleanFeed), OutputAction::Close(NO_FREE_DISPLAY));
    }

    #[test]
    fn renumbered_displays_keep_their_outputs() {
        let m = four();
        let outputs = outputs_on(&m);
        // Docking: the same monitors come back in another order and under other GDI names (ids), positions unchanged.
        let mut renumbered = vec![m[3].clone(), m[2].clone(), m[0].clone(), m[1].clone()];
        for (n, d) in renumbered.iter_mut().enumerate() {
            d.id = format!("\\\\.\\DISPLAY{}", n + 1);
        }
        let a = reconcile_outputs(&outputs, &renumbered, Some(2));
        assert_eq!(a, vec![(WindowRole::Viewer, OutputAction::Stay(3)), (WindowRole::CleanFeed, OutputAction::Stay(1)), (WindowRole::Scopes, OutputAction::Stay(0))]);
        // Through the intent: nothing to do, nothing to tell.
        let spec = WorkspaceSpec { layout: PanelLayout::default(), windows: outputs.iter().map(|o| WindowSpec { role: o.role, target: o.target.clone() }).collect() };
        let mut intent = Intent::from_spec(&spec);
        let first = intent.reconcile(&m, Some(0));
        assert_eq!(first.iter().map(|x| x.placement.monitor()).collect::<Vec<_>>(), vec![Some(1), Some(2), Some(3)]);
        assert!(intent.reconcile(&renumbered, Some(2)).is_empty(), "the windows stay; the display refs are unchanged");
    }

    #[test]
    fn a_new_resolution_of_the_feed_display_keeps_the_feed_there() {
        let mut m = four();
        let outputs = outputs_on(&m);
        m[2].rect = [3840, 0, 3840, 2160];
        let a = reconcile_outputs(&outputs, &m, Some(0));
        assert_eq!(action(&a, WindowRole::CleanFeed), OutputAction::Stay(2));
        // The intent reports a refresh (the window takes the new bounds), no notice.
        let mut intent = Intent::default();
        intent.adopt(WindowRole::CleanFeed, outputs[1].target.clone(), outputs[1].on.clone());
        let r = intent.reconcile(&m, Some(0));
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].role, r[0].change, r[0].placement.monitor()), (WindowRole::CleanFeed, Change::Refreshed, Some(2)));
        assert_eq!(describe(&r[0]), None);
        assert!(intent.reconcile(&m, Some(0)).is_empty());
        // Without device identities (macOS, Linux) the same: the only display of that name is the same one.
        let mut plain = setup();
        let feed = Output { role: WindowRole::CleanFeed, target: DisplayTarget::Slot(2), on: Some(DisplayRef::of(&plain[2])) };
        plain[2].rect = [4480, 0, 1280, 720];
        assert_eq!(reconcile_outputs(&[feed], &plain, Some(0)), vec![(WindowRole::CleanFeed, OutputAction::Stay(2))]);
    }

    #[test]
    fn the_main_window_landing_on_the_feed_display_moves_the_feed_away() {
        let m = four();
        let outputs = outputs_on(&m);
        // The main window's display vanished and the system put the main window onto the feed's display.
        let rest = m[1..].to_vec();
        let a = reconcile_outputs(&outputs, &rest, Some(1));
        assert_eq!(action(&a, WindowRole::Viewer), OutputAction::Stay(0));
        assert_eq!(action(&a, WindowRole::CleanFeed), OutputAction::MoveTo(2), "onto the Scopes display, the only free one");
        assert_eq!(action(&a, WindowRole::Scopes), OutputAction::MoveTo(1), "the Scopes window makes room, next to the main window");
        // No display left for it: it closes.
        let a = reconcile_outputs(&outputs[..2], &m[1..3], Some(1));
        assert_eq!(action(&a, WindowRole::CleanFeed), OutputAction::Close(NO_FREE_DISPLAY));
        // Two fullscreen outputs on one display (renumbering mixed them up): the viewer keeps it, the feed moves.
        let clash = vec![outputs[0].clone(), Output { on: outputs[0].on.clone(), ..outputs[1].clone() }];
        let a = reconcile_outputs(&clash, &m, Some(0));
        assert_eq!(action(&a, WindowRole::Viewer), OutputAction::Stay(1));
        assert_eq!(action(&a, WindowRole::CleanFeed), OutputAction::MoveTo(2), "back to the display it wants");
    }

    #[test]
    fn locating_a_display_uses_its_identity_not_its_index() {
        let m = four();
        let feed = DisplayRef::of(&m[2]);
        assert_eq!(locate(&feed, &m), Some(2));
        assert_eq!(locate(&feed, &[m[2].clone()]), Some(0));
        // Another monitor took its place and name: a known device identity says it is not the same one.
        let mut other = m[2].clone();
        other.device = Some("dev-new".into());
        assert_eq!(locate(&feed, &[m[0].clone(), other]), None);
        // Without identities two monitors of the same name are told apart by position, else not at all.
        let a = mon("a", "Same", [0, 0, 1920, 1080], true);
        let b = mon("b", "Same", [1920, 0, 1920, 1080], false);
        let want = DisplayRef { pos: [1920, 0], size: [2560, 1440], ..DisplayRef::of(&b) };
        assert_eq!(locate(&want, &[a.clone(), b.clone()]), Some(1));
        let lost = DisplayRef { pos: [9000, 0], size: [800, 600], ..DisplayRef::of(&b) };
        assert_eq!(locate(&lost, &[a, b]), None);
    }

    #[test]
    fn only_a_move_to_another_connected_display_is_the_users_choice() {
        let m = four();
        let placed = DisplayRef::of(&m[2]);
        assert!(!feed_moved_by_user(Some(2), Some(&placed), Some("d3"), &m));
        assert!(feed_moved_by_user(Some(3), Some(&placed), Some("d3"), &m), "picked in its own display menu");
        // Renumbered: the same display under a new id is no choice.
        let mut renamed = m.clone();
        renamed[2].id = "d9".into();
        assert!(!feed_moved_by_user(Some(2), Some(&placed), Some("d3"), &renamed));
        // Its display vanished and the system moved it: the display change decides, not this.
        let gone = vec![m[0].clone(), m[1].clone(), m[3].clone()];
        assert!(!feed_moved_by_user(Some(2), Some(&placed), Some("d3"), &gone));
        // Opened from its own menu, never placed by a workspace: the id decides.
        assert!(feed_moved_by_user(Some(1), None, Some("d3"), &m));
        assert!(!feed_moved_by_user(Some(2), None, Some("d3"), &m));
        assert!(!feed_moved_by_user(None, Some(&placed), Some("d3"), &m));
    }

    // ------------------------------------------------------------- a window outside every display

    #[test]
    fn a_window_on_a_display_is_reachable() {
        let m = setup();
        assert!(is_reachable([100, 100], [800, 600], &m));
        // Straddling two displays counts as long as a part of the title bar lies on one.
        assert!(is_reachable([1800, 100], [800, 600], &m));
        // Mostly off the left edge, but 200 px still on the display.
        assert!(is_reachable([-600, 100], [800, 600], &m));
        assert!(is_reachable([0, 0], [10_000, 10_000], &m));
        assert!(is_reachable([-5000, -5000], [800, 600], &[]), "unknown monitor list");
    }

    #[test]
    fn a_window_outside_every_display_is_unreachable() {
        let m = setup()[..2].to_vec();
        // The third display was at x 4480.
        assert!(!is_reachable([4600, 100], [800, 600], &m));
        assert!(!is_reachable([-900, 100], [800, 600], &m), "only 0 px left");
        assert!(is_reachable([-700, 100], [800, 600], &m), "100 px is enough to grab");
        assert!(!is_reachable([-760, 100], [800, 600], &m), "40 px is too little to grab");
        assert!(!is_reachable([100, -2000], [800, 600], &m));
        assert!(!is_reachable([100, 1500], [800, 600], &[mon("d1", "Left", [0, 0, 1920, 1080], true)]), "below the display");
        // A title bar that is cut off from above cannot be grabbed.
        assert!(!is_reachable([100, -30], [800, 600], &m));
    }

    #[test]
    fn a_lost_window_is_centred_on_the_primary_display() {
        let m = setup()[..2].to_vec();
        let r = rescue([4600, 100], [800, 600], &m).unwrap();
        assert_eq!(r, Rescue { pos: [560, 240], size: [800, 600] });
        assert_eq!(rescue([100, 100], [800, 600], &m), None);
        // Too big for the display: it shrinks to it.
        let r = rescue([9000, 0], [3000, 2000], &m).unwrap();
        assert_eq!(r, Rescue { pos: [0, 0], size: [1920, 1080] });
        // No primary display marked: the first one. No display at all: nothing to do.
        let mut none = m.clone();
        none[0].primary = false;
        assert_eq!(rescue([9000, 0], [800, 600], &none).unwrap().pos, [560, 240]);
        assert_eq!(rescue([9000, 0], [800, 600], &[]), None);
        // The rescued place is reachable.
        let r = rescue([-9000, -9000], [640, 480], &m).unwrap();
        assert!(is_reachable(r.pos, r.size, &m));
        // A primary display that does not start at 0,0.
        let shifted = vec![mon("p", "P", [-1920, 200, 1920, 1080], true)];
        let r = rescue([500, 500], [800, 600], &shifted).unwrap();
        assert_eq!(r.pos, [-1360, 440]);
    }

    #[test]
    fn centred_windows_cascade_and_stay_on_their_display() {
        let m = mon("d", "D", [100, 50, 1000, 800], true);
        assert_eq!(centred_on(&m, 0.5, 0), Rescue { pos: [350, 250], size: [500, 400] });
        assert_eq!(centred_on(&m, 0.5, 2), Rescue { pos: [414, 314], size: [500, 400] });
        let far = centred_on(&m, 0.9, 50);
        assert!(far.pos[0] + far.size[0] as i32 <= 1100 && far.pos[1] + far.size[1] as i32 <= 850);
        assert_eq!(centred_on(&m, 5.0, 0).size, [1000, 800]);
    }
}
