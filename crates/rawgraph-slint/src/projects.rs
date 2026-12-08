//! The Project Manager: search, projects most recent first (name, relative time, image count,
//! preview), a details sidebar and New / Open / Rename / Duplicate / Delete / Import / Export.
//! Behaviour reference: `rawgraph-app/src/app/library.rs`.
//!
//! The library has no modified time, image count or preview column, so a worker thread (its own
//! library connection) loads each project once per revision and sends the facts back. Duplicate,
//! import and export (project load/write, file dialogs) run on a worker as well; the UI thread only
//! does small queries (list, rename, delete, create). Opening writes pending Live Save edits first
//! (`App::open` flushes) and stays on the current project when that fails.
//!
//! Other code opens the manager with [`open`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use rawgraph_core::{ImageId, Mode, NodeData, NodeKind};
use rawgraph_project::library::{Library, ProjectInfo};
use rawgraph_project::{Project, ThumbCache, PROJECT_EXTENSION};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::app::App;
use crate::live_save::LiveSave;
use crate::thumbs;
use crate::{Ctx, MainWindow, ProjectRow, ProjectsState, Shared};

// ---- pure logic (tested below) ----

/// User-facing explanation of the format upgrade.
pub fn upgrade_text(old: u32, new: u32) -> String {
    format!("This project was saved with graph format {old}; this version uses {new}. It will be upgraded when you save. A backup of the original is kept.")
}

/// One project of the list with what is known about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub revision: u64,
    /// Last commit (or creation in this session); `None` = not known / never edited.
    pub modified_ms: Option<i64>,
    /// `None` until the worker has read the project.
    pub images: Option<usize>,
}

/// Facts the worker reads from a project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    pub modified_ms: Option<i64>,
    pub images: usize,
    pub folders: Vec<String>,
    /// File and content hash of the image that previews the project.
    pub preview: Option<(PathBuf, String)>,
}

pub fn describe(p: &Project) -> Meta {
    let preview = p.resume_image.and_then(|id| p.image(id)).or_else(|| p.images().first()).map(|e| (e.path.clone(), e.content_hash.clone()));
    Meta {
        modified_ms: p.history().last().map(|h| h.time_unix_ms),
        images: p.images().len(),
        folders: p.folders().iter().map(|f| f.path.display().to_string()).collect(),
        preview,
    }
}

/// Indices of the entries matching `query` (case-insensitive substring of the name), most recently
/// modified first; entries without a time follow, ordered by name.
pub fn visible(entries: &[Entry], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    let mut v: Vec<usize> = (0..entries.len()).filter(|&i| entries[i].name.to_lowercase().contains(&q)).collect();
    v.sort_by(|&a, &b| {
        let (x, y) = (&entries[a], &entries[b]);
        y.modified_ms.cmp(&x.modified_ms).then_with(|| x.name.to_lowercase().cmp(&y.name.to_lowercase())).then_with(|| x.id.cmp(&y.id))
    });
    v
}

/// "just now", "5 min ago", "2 h ago", "3 d ago", "1 mo ago", "2 y ago".
pub fn relative_time(now_ms: i64, then_ms: i64) -> String {
    let s = (now_ms - then_ms).max(0) / 1000;
    let (m, h, d) = (s / 60, s / 3600, s / 86_400);
    if s < 45 {
        "just now".into()
    } else if m < 60 {
        format!("{} min ago", m.max(1))
    } else if h < 24 {
        format!("{h} h ago")
    } else if d < 30 {
        format!("{d} d ago")
    } else if d < 365 {
        format!("{} mo ago", d / 30)
    } else {
        format!("{} y ago", d / 365)
    }
}

/// "2026-12-06 14:03 UTC".
pub fn format_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, rem % 3600 / 60)
}

fn images_text(n: usize) -> String {
    if n == 1 { "1 image".into() } else { format!("{n} images") }
}

fn row_meta(e: &Entry, now: i64) -> String {
    match (e.modified_ms, e.images) {
        (None, None) => "Loading…".into(),
        (None, Some(n)) => format!("Not edited yet · {}", images_text(n)),
        (Some(m), None) => relative_time(now, m),
        (Some(m), Some(n)) => format!("{} · {}", relative_time(now, m), images_text(n)),
    }
}

/// Arrow keys: the index in `visible_ids` to select next (like egui: none selected + Down = first,
/// none + Up = last, ends do not wrap).
pub fn step(visible_ids: &[String], current: Option<&str>, down: bool) -> Option<usize> {
    if visible_ids.is_empty() {
        return None;
    }
    let current = current.and_then(|c| visible_ids.iter().position(|i| i == c));
    Some(match (current, down) {
        (Some(i), true) => (i + 1).min(visible_ids.len() - 1),
        (Some(i), false) => i.saturating_sub(1),
        (None, true) => 0,
        (None, false) => visible_ids.len() - 1,
    })
}

/// The selection to show: the current one while it matches the search, else the open project, else
/// the first match. Actions only ever apply to a visible selection (egui guard).
pub fn settle_selection(entries: &[Entry], query: &str, selected: Option<&str>, active: Option<&str>) -> Option<String> {
    let vis = visible(entries, query);
    let ok = |id: &str| vis.iter().any(|&i| entries[i].id == id);
    selected.filter(|s| ok(s)).or(active.filter(|a| ok(a))).map(str::to_owned).or_else(|| vis.first().map(|&i| entries[i].id.clone()))
}

/// `base`, or `base 2`, `base 3` … when the name is taken.
pub fn unique_name(base: &str, names: &[String]) -> String {
    let taken = |n: &str| names.iter().any(|x| x.trim().eq_ignore_ascii_case(n));
    if !taken(base) {
        return base.to_owned();
    }
    (2..).map(|n| format!("{base} {n}")).find(|n| !taken(n)).unwrap_or_else(|| base.to_owned())
}

/// `path` with the project extension added when it has none.
pub fn with_package_extension(path: &Path) -> PathBuf {
    if path.extension().is_some_and(|e| e == PROJECT_EXTENSION) {
        path.to_path_buf()
    } else {
        let mut s = path.as_os_str().to_owned();
        s.push(format!(".{PROJECT_EXTENSION}"));
        PathBuf::from(s)
    }
}

/// A new project: Source -> Develop -> Export with everything at its defaults (egui `fresh_project`).
pub fn fresh_project() -> Result<Project, String> {
    let mut g = rawgraph_core::Graph::new();
    let src = g.add_node(NodeKind::Source, [0.0, 40.0]);
    let preset = rawgraph_core::graph::develop_preset().map_err(|e| format!("{e:?}"))?;
    let develop = g.insert_macro(&preset, [240.0, 40.0]).map_err(|e| format!("{e:?}"))?;
    let output = g.add_node(NodeKind::Export, [480.0, 40.0]);
    if let Some(n) = g.node_mut(src) {
        let mode = n.mode;
        n.mode = Mode::All;
        let _ = n.set_data(ImageId(0), Some(NodeData::Folder(String::new())));
        n.mode = mode;
    }
    for pair in [src, develop, output].windows(2) {
        g.connect(pair[0], pair[1], 0).map_err(|e| format!("{e:?}"))?;
    }
    let mut p = Project::new();
    p.graph = g;
    Ok(p)
}

impl App {
    /// Leaves no project open (the open one was deleted).
    pub fn close_project(&mut self) {
        self.project = None;
        self.name.clear();
        self.image = None;
        self.node = None;
        self.collection = None;
        self.dirty = false;
        self.gesture = false;
        self.live = LiveSave::default();
    }
}

fn is_open(app: &App, id: &str) -> bool {
    app.project.as_ref().is_some_and(|p| p.uuid() == id)
}

/// Opens `id` after writing pending edits. `Ok(false)`: it is already the open project.
pub fn open_project(app: &mut App, id: &str) -> Result<bool, String> {
    if is_open(app, id) {
        return Ok(false);
    }
    let name = app.list()?.into_iter().find(|i| i.id == id).map(|i| i.name).ok_or("Project no longer exists")?;
    app.open(id, &name)?;
    Ok(true)
}

/// New project (unique name "New project", "New project 2", …), opened after the pending edits are written.
/// Returns its id.
pub fn create_and_open(app: &mut App) -> Result<String, String> {
    app.flush()?;
    let names: Vec<String> = app.list()?.into_iter().map(|i| i.name).collect();
    let name = unique_name("New project", &names);
    let created = app.library.create_from(&name, fresh_project()?).map_err(|e| e.to_string())?;
    let id = created.uuid().to_owned();
    app.open(&id, &name)?;
    Ok(id)
}

/// Renames; an empty name is refused. Returns the stored name.
pub fn rename(app: &mut App, id: &str, name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Project name cannot be empty".into());
    }
    app.library.rename(id, name).map_err(|e| e.to_string())?;
    if is_open(app, id) {
        app.name = name.to_owned();
    }
    Ok(name.to_owned())
}

/// Deletes after the user confirmed. Deleting the open project closes it (its unsaved edits are
/// dropped); returns whether that happened.
pub fn delete(app: &mut App, id: &str) -> Result<bool, String> {
    let was_open = is_open(app, id);
    app.library.delete(id).map_err(|e| e.to_string())?;
    if was_open {
        app.close_project();
    }
    Ok(was_open)
}

/// Copies the saved state of `id` as "<name> copy". Returns the new id.
pub fn duplicate_in(lib: &mut Library, id: &str) -> Result<String, String> {
    let name = lib.list().map_err(|e| e.to_string())?.into_iter().find(|i| i.id == id).map(|i| i.name).ok_or("Project no longer exists")?;
    lib.duplicate(id, &format!("{name} copy")).map(|p| p.uuid().to_owned()).map_err(|e| e.to_string())
}

/// Writes a copy of the saved project to a package file; the library is not changed.
pub fn export_to(lib: &Library, id: &str, path: &Path) -> Result<PathBuf, String> {
    let path = with_package_extension(path);
    lib.load(id).and_then(|p| p.save(&path)).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Adds a package as a new, independent library project. Returns (id, name).
pub fn import_from(lib: &mut Library, path: &Path) -> Result<(String, String), String> {
    let project = Project::load(path).map_err(|e| format!("Cannot import {}: {e}", path.display()))?;
    let name = path.file_stem().map(|s| s.to_string_lossy().trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| "Imported project".to_owned());
    let copy = lib.create_from(&name, project).map_err(|e| format!("Cannot import {}: {e}", path.display()))?;
    Ok((copy.uuid().to_owned(), name))
}

// ---- UI state (UI thread only) ----

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    /// Per project: the revision the facts were read at, and the facts.
    meta: HashMap<String, (u64, Meta)>,
    images: HashMap<String, slint::Image>,
    /// Projects created, duplicated or imported in this session count as modified then.
    touched: HashMap<String, i64>,
    query: String,
    selected: Option<String>,
    active: Option<String>,
    renaming: bool,
    confirm_delete: Option<String>,
    pending_upgrade: Option<String>,
    busy: bool,
    message: (String, bool),
    lib_path: PathBuf,
    cache: Option<Arc<ThumbCache>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    static CTX: RefCell<Option<std::rc::Weak<RefCell<Ctx>>>> = const { RefCell::new(None) };
}

/// Bumped for every refresh that starts a scan; an older scan stops and its results are dropped.
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn build_entries(list: Vec<ProjectInfo>, meta: &HashMap<String, (u64, Meta)>, touched: &HashMap<String, i64>) -> Vec<Entry> {
    list.into_iter()
        .map(|i| {
            let m = meta.get(&i.id).filter(|(rev, _)| *rev == i.revision).map(|(_, m)| m);
            let modified_ms = [m.and_then(|m| m.modified_ms), touched.get(&i.id).copied()].into_iter().flatten().max();
            Entry { images: m.map(|m| m.images), modified_ms, id: i.id, name: i.name, revision: i.revision }
        })
        .collect()
}

fn rebuild(s: &mut State) {
    let infos: Vec<ProjectInfo> = s.entries.iter().map(|e| ProjectInfo { id: e.id.clone(), name: e.name.clone(), revision: e.revision }).collect();
    let entries = build_entries(infos, &s.meta, &s.touched);
    s.entries = entries;
}

fn set_message(text: &str, warn: bool) {
    STATE.with(|s| s.borrow_mut().message = (text.to_owned(), warn));
}

/// The selected entry when it matches the search.
fn selected_entry() -> Option<Entry> {
    STATE.with(|s| {
        let s = s.borrow();
        let vis = visible(&s.entries, &s.query);
        vis.into_iter().map(|i| &s.entries[i]).find(|e| s.selected.as_deref() == Some(e.id.as_str())).cloned()
    })
}

/// Opens the Project Manager over the window (writes pending Live Save edits first so the list is current).
pub fn open(ui: &MainWindow, ctx: &Shared) {
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    let _ = c.app.flush();
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.query.clear();
        s.renaming = false;
        s.confirm_delete = None;
        s.message = (String::new(), false);
    });
    refresh(ui, &c);
    ui.set_picking(true);
}

/// Wires the manager's callbacks. `cache` is the thumbnail cache (previews come from it first).
pub fn install(ui: &MainWindow, ctx: &Shared, library_path: &Path, cache: Option<Arc<ThumbCache>>) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.lib_path = library_path.to_path_buf();
        s.cache = cache;
    });
    CTX.with(|c| *c.borrow_mut() = Some(Rc::downgrade(ctx)));
    let st = ui.global::<ProjectsState>();
    let weak = ui.as_weak();
    macro_rules! bind {
        ($on:ident, |$ui:ident, $c:ident $(, $arg:ident : $ty:ty)*| $body:expr) => {{
            let (ctx, weak) = (ctx.clone(), weak.clone());
            st.$on(move |$($arg: $ty),*| run(&ctx, &weak, |$ui, $c| $body));
        }};
    }
    bind!(on_query_changed, |ui, c, q: slint::SharedString| {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.query = q.to_string();
            let sel = settle_selection(&s.entries, &s.query, s.selected.as_deref(), s.active.as_deref());
            s.selected = sel;
            s.renaming = false;
        });
        let _ = &c;
        push_ui(ui);
    });
    bind!(on_select, |ui, c, index: i32| {
        select_row(index);
        let _ = &c;
        push_ui(ui);
    });
    bind!(on_activate, |ui, c, index: i32| {
        select_row(index);
        if let Some(e) = selected_entry() {
            do_open(ui, c, &e.id);
        }
    });
    bind!(on_step, |ui, c, delta: i32| {
        let _ = &c;
        let blocked = STATE.with(|s| {
            let s = s.borrow();
            s.renaming || s.confirm_delete.is_some()
        });
        if !blocked {
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                let ids: Vec<String> = visible(&s.entries, &s.query).into_iter().map(|i| s.entries[i].id.clone()).collect();
                if let Some(i) = step(&ids, s.selected.as_deref(), delta > 0) {
                    s.selected = Some(ids[i].clone());
                }
            });
            push_ui(ui);
        }
    });
    bind!(on_accept_upgrade, |ui, c| {
        if let Some(id) = STATE.with(|s| s.borrow_mut().pending_upgrade.take()) {
            push_ui(ui);
            open_confirmed(ui, c, &id);
        }
    });
    bind!(on_cancel_upgrade, |ui, c| {
        let _ = &c;
        STATE.with(|s| s.borrow_mut().pending_upgrade = None);
        push_ui(ui);
    });
    bind!(on_open_selected, |ui, c| {
        if let Some(e) = selected_entry() {
            do_open(ui, c, &e.id);
        }
    });
    bind!(on_create, |ui, c| {
        if let Some(why) = crate::rename::running_reason() {
            return fail(ui, &why);
        }
        match create_and_open(&mut c.app) {
            Ok(id) => {
                STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    s.touched.insert(id.clone(), now_ms());
                    s.selected = Some(id);
                    s.message = (String::new(), false);
                });
                crate::show_project(ui, c);
                refresh(ui, c);
            }
            Err(e) => fail(ui, &e),
        }
    });
    bind!(on_start_rename, |ui, c| {
        let _ = &c;
        if let Some(e) = selected_entry() {
            STATE.with(|s| s.borrow_mut().renaming = true);
            ui.global::<ProjectsState>().set_rename_text(e.name.into());
            push_ui(ui);
        }
    });
    bind!(on_commit_rename, |ui, c, text: slint::SharedString| {
        let Some(e) = selected_entry() else { return };
        if text.trim() == e.name {
            STATE.with(|s| s.borrow_mut().renaming = false);
            push_ui(ui);
            return;
        }
        match rename(&mut c.app, &e.id, &text) {
            Ok(name) => {
                if is_open(&c.app, &e.id) {
                    ui.set_project_name(name.clone().into());
                }
                STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    s.renaming = false;
                    s.message = (format!("Renamed to {name}"), false);
                });
                refresh(ui, c);
            }
            Err(msg) => fail(ui, &msg),
        }
    });
    bind!(on_cancel_rename, |ui, c| {
        let _ = &c;
        STATE.with(|s| s.borrow_mut().renaming = false);
        push_ui(ui);
    });
    bind!(on_duplicate, |ui, c| {
        let Some(e) = selected_entry() else { return };
        if STATE.with(|s| s.borrow().busy) {
            return;
        }
        // The saved state is copied: write the open project's pending edits first.
        if is_open(&c.app, &e.id) {
            if let Err(msg) = c.app.flush() {
                return fail(ui, &msg);
            }
        }
        spawn_job(ui, Job::Duplicate(e.id));
    });
    bind!(on_ask_delete, |ui, c| {
        let Some(e) = selected_entry() else { return };
        let mut text = format!("Delete \"{}\" and all its saved revisions? This cannot be undone.", e.name);
        if is_open(&c.app, &e.id) {
            text.push_str(" It is open now; any unsaved changes are lost.");
        }
        STATE.with(|s| s.borrow_mut().confirm_delete = Some(e.id));
        ui.global::<ProjectsState>().set_confirm_text(text.into());
        push_ui(ui);
    });
    bind!(on_cancel_delete, |ui, c| {
        let _ = &c;
        STATE.with(|s| s.borrow_mut().confirm_delete = None);
        push_ui(ui);
    });
    bind!(on_confirm_delete_now, |ui, c| {
        let Some(id) = STATE.with(|s| s.borrow_mut().confirm_delete.take()) else { return };
        do_delete(ui, c, &id);
    });
    bind!(on_import_package, |ui, c| {
        let _ = &c;
        if !STATE.with(|s| s.borrow().busy) {
            spawn_job(ui, Job::Import);
        }
    });
    bind!(on_export_package, |ui, c| {
        let Some(e) = selected_entry() else { return };
        if STATE.with(|s| s.borrow().busy) {
            return;
        }
        // Unsaved edits of the open project belong in the copy.
        if is_open(&c.app, &e.id) {
            if let Err(msg) = c.app.flush() {
                return fail(ui, &msg);
            }
        }
        spawn_job(ui, Job::Export { id: e.id, name: e.name });
    });
}

use std::rc::Rc;

fn run(ctx: &Shared, weak: &slint::Weak<MainWindow>, f: impl FnOnce(&MainWindow, &mut Ctx)) {
    let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
    f(&ui, &mut c);
}

fn fail(ui: &MainWindow, text: &str) {
    set_message(text, true);
    ui.set_status(text.into());
    push_ui(ui);
}

fn select_row(index: i32) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let ids: Vec<String> = visible(&s.entries, &s.query).into_iter().map(|i| s.entries[i].id.clone()).collect();
        if let Some(id) = usize::try_from(index).ok().and_then(|i| ids.get(i)) {
            s.selected = Some(id.clone());
            s.renaming = false;
        }
    });
}

fn do_open(ui: &MainWindow, c: &mut Ctx, id: &str) {
    if let Some(why) = crate::rename::running_reason() {
        return fail(ui, &why);
    }
    if !is_open(&c.app, id) {
        match c.app.library.load(id) {
            Ok(p) if p.needs_upgrade() => {
                let st = ui.global::<ProjectsState>();
                st.set_upgrade_text(upgrade_text(p.saved_format(), rawgraph_core::GRAPH_FORMAT_VERSION).into());
                let notes: Vec<slint::SharedString> = if p.upgrade_notes().is_empty() {
                    vec!["No node conversions were needed.".into()]
                } else {
                    p.upgrade_notes().iter().map(|n| n.as_str().into()).collect()
                };
                st.set_upgrade_notes(ModelRc::new(VecModel::from(notes)));
                STATE.with(|s| s.borrow_mut().pending_upgrade = Some(id.to_owned()));
                push_ui(ui);
                return;
            }
            Err(e) => return fail(ui, &format!("Cannot open the project: {e}")),
            _ => {}
        }
    }
    open_confirmed(ui, c, id);
}

fn open_confirmed(ui: &MainWindow, c: &mut Ctx, id: &str) {
    match open_project(&mut c.app, id) {
        Ok(true) => crate::show_project(ui, c),
        Ok(false) => ui.set_picking(false),
        Err(e) => fail(ui, &format!("Cannot open the project: {e}")),
    }
}

fn do_delete(ui: &MainWindow, c: &mut Ctx, id: &str) {
    if let Some(why) = crate::rename::running_reason() {
        return fail(ui, &why);
    }
    match delete(&mut c.app, id) {
        Ok(was_open) => {
            if was_open {
                c.provider.set_images(&[]);
                ui.set_project_name("".into());
                ui.set_photo(slint::Image::default());
                crate::show_project(ui, c);
                crate::refresh_params(ui, &c.app);
            }
            STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.touched.remove(id);
                s.meta.remove(id);
                s.images.remove(id);
                s.selected = None;
                s.message = ("Project deleted".into(), false);
            });
            ui.set_status("Project deleted".into());
            refresh(ui, c);
        }
        Err(e) => fail(ui, &format!("Cannot delete: {e}")),
    }
}

/// Reloads the list (cheap query), settles the selection, starts the facts scan and shows everything.
pub fn refresh(ui: &MainWindow, c: &Ctx) {
    let list = c.app.list();
    let active = c.app.project.as_ref().map(|p| p.uuid().to_owned());
    let todo = STATE.with(|s| {
        let mut s = s.borrow_mut();
        match list {
            Ok(l) => {
                let entries = build_entries(l, &s.meta, &s.touched);
                s.entries = entries;
            }
            Err(e) => s.message = (format!("Cannot list projects: {e}"), true),
        }
        s.active = active;
        let sel = settle_selection(&s.entries, &s.query, s.selected.as_deref(), s.active.as_deref());
        s.selected = sel;
        s.entries.iter().filter(|e| e.images.is_none()).map(|e| e.id.clone()).collect::<Vec<_>>()
    });
    spawn_scan(ui, todo);
    push_ui(ui);
}

fn refresh_shared(ui: &MainWindow) {
    if let Some(ctx) = CTX.with(|c| c.borrow().as_ref().and_then(std::rc::Weak::upgrade)) {
        if let Ok(c) = ctx.try_borrow() {
            refresh(ui, &c);
        }
    }
}

// ---- workers ----

fn spawn_scan(ui: &MainWindow, todo: Vec<String>) {
    if todo.is_empty() {
        return;
    }
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let (path, cache) = STATE.with(|s| {
        let s = s.borrow();
        (s.lib_path.clone(), s.cache.clone())
    });
    let weak = ui.as_weak();
    let _ = std::thread::Builder::new().name("rawgraph-project-meta".into()).spawn(move || {
        let Ok(lib) = Library::open(&path) else { return };
        for id in todo {
            if GENERATION.load(Ordering::SeqCst) != generation {
                return;
            }
            let Ok(p) = lib.load(&id) else { continue };
            let meta = describe(&p);
            let revision = p.revision();
            let thumb = meta.preview.as_ref().and_then(|(file, hash)| {
                thumbs::fetch(cache.as_deref(), hash, || rawgraph_io::load_thumbnail_in(file, thumbs::SIZE, thumbs::THUMB_SPACE).map_err(|e| e.to_string())).ok()
            });
            let _ = weak.upgrade_in_event_loop(move |ui| meta_ready(&ui, generation, id, revision, meta, thumb));
        }
    });
}

fn meta_ready(ui: &MainWindow, generation: u64, id: String, revision: u64, meta: Meta, thumb: Option<thumbs::Rgba>) {
    if GENERATION.load(Ordering::SeqCst) != generation {
        return;
    }
    let image = thumb.map(|t| thumbs::display_image(&t));
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(image) = image {
            s.images.insert(id.clone(), image);
        }
        s.meta.insert(id, (revision, meta));
        rebuild(&mut s);
    });
    push_ui(ui);
}

enum Job {
    Duplicate(String),
    Import,
    Export { id: String, name: String },
}

struct Done {
    select: Option<String>,
    info: String,
}

fn spawn_job(ui: &MainWindow, job: Job) {
    let path = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.busy = true;
        s.message = ("Working…".into(), false);
        s.lib_path.clone()
    });
    push_ui(ui);
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new().name("rawgraph-project-job".into()).spawn(move || {
        let result = run_job(&path, job);
        let _ = weak.upgrade_in_event_loop(move |ui| job_done(&ui, result));
    });
    if spawned.is_err() {
        STATE.with(|s| s.borrow_mut().busy = false);
        fail(ui, "Cannot start the background job");
    }
}

fn run_job(path: &Path, job: Job) -> Result<Done, String> {
    let cancelled = || Ok(Done { select: None, info: String::new() });
    let open = || Library::open(path).map_err(|e| e.to_string());
    match job {
        Job::Duplicate(id) => {
            let id = duplicate_in(&mut open()?, &id)?;
            Ok(Done { select: Some(id), info: "Duplicated the saved state of the project".into() })
        }
        Job::Import => {
            let Some(file) = rfd::FileDialog::new().set_title("Import project").add_filter("RawGraph project", &[PROJECT_EXTENSION]).pick_file() else { return cancelled() };
            // An unfinished save beside the package is not a plain failure: the window offers the rollback.
            let (id, name) = import_from(&mut open()?, &file).inspect_err(|_| crate::recovery::note_import_failure(&file))?;
            Ok(Done { select: Some(id), info: format!("Imported {name} into the library") })
        }
        Job::Export { id, name } => {
            let Some(file) = rfd::FileDialog::new().set_title("Export project").add_filter("RawGraph project", &[PROJECT_EXTENSION]).set_file_name(format!("{name}.{PROJECT_EXTENSION}")).save_file() else { return cancelled() };
            let out = export_to(&open()?, &id, &file).map_err(|e| format!("Cannot export: {e}"))?;
            Ok(Done { select: None, info: format!("Exported a copy to {}", out.display()) })
        }
    }
}

fn job_done(ui: &MainWindow, result: Result<Done, String>) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.busy = false;
        match result {
            Ok(d) => {
                if let Some(id) = d.select {
                    s.touched.insert(id.clone(), now_ms());
                    s.selected = Some(id);
                }
                s.message = (d.info, false);
            }
            Err(e) => s.message = (e, true),
        }
    });
    refresh_shared(ui);
    if let Some(file) = crate::recovery::take_import_unfinished() {
        crate::recovery::ask_unfinished(ui, file.clone(), crate::recovery::Retry::Import(file));
    }
}

// ---- showing the state ----

fn push_ui(ui: &MainWindow) {
    let now = now_ms();
    STATE.with(|s| {
        let s = s.borrow();
        let vis = visible(&s.entries, &s.query);
        let rows: Vec<ProjectRow> = vis
            .iter()
            .map(|&i| {
                let e = &s.entries[i];
                ProjectRow {
                    id: e.id.clone().into(),
                    name: e.name.clone().into(),
                    meta: row_meta(e, now).into(),
                    active: s.active.as_deref() == Some(e.id.as_str()),
                    selected: s.selected.as_deref() == Some(e.id.as_str()),
                    has_thumb: s.images.contains_key(&e.id),
                    thumb: s.images.get(&e.id).cloned().unwrap_or_default(),
                }
            })
            .collect();
        let st = ui.global::<ProjectsState>();
        // Same rows in the same order: update in place (keeps the scroll position while facts arrive).
        let model = st.get_rows();
        let same = model.row_count() == rows.len() && rows.iter().enumerate().all(|(i, r)| model.row_data(i).is_some_and(|old| old.id == r.id));
        if same {
            for (i, r) in rows.into_iter().enumerate() {
                model.set_row_data(i, r);
            }
        } else {
            st.set_rows(ModelRc::new(VecModel::from(rows)));
        }
        let sel = vis.iter().map(|&i| &s.entries[i]).find(|e| s.selected.as_deref() == Some(e.id.as_str()));
        st.set_has_selection(sel.is_some());
        st.set_selected_index(vis.iter().position(|&i| s.selected.as_deref() == Some(s.entries[i].id.as_str())).map_or(-1, |i| i as i32));
        if let Some(e) = sel {
            let meta = s.meta.get(&e.id).filter(|(rev, _)| *rev == e.revision).map(|(_, m)| m);
            st.set_d_name(e.name.clone().into());
            st.set_d_modified(e.modified_ms.map_or_else(|| "Not edited yet".to_owned(), |m| format!("{} ({})", relative_time(now, m), format_utc(m))).into());
            st.set_d_images(e.images.map_or_else(|| "…".to_owned(), images_text).into());
            st.set_d_revision(format!("r{}", e.revision).into());
            st.set_d_folders(match meta {
                Some(m) if !m.folders.is_empty() => m.folders.join("\n"),
                Some(_) => "None".into(),
                None => "…".into(),
            }.into());
            st.set_d_open(s.active.as_deref() == Some(e.id.as_str()));
            st.set_d_has_thumb(s.images.contains_key(&e.id));
            st.set_d_thumb(s.images.get(&e.id).cloned().unwrap_or_default());
        }
        st.set_renaming(s.renaming && sel.is_some());
        st.set_confirm_delete(s.confirm_delete.is_some());
        st.set_confirm_upgrade(s.pending_upgrade.is_some());
        st.set_busy(s.busy);
        st.set_message(s.message.0.clone().into());
        st.set_message_warn(s.message.1);
        let empty = if s.entries.is_empty() {
            "No projects yet."
        } else if vis.is_empty() {
            "No matching projects."
        } else {
            ""
        };
        st.set_empty_text(empty.into());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_message_names_both_formats() {
        assert_eq!(upgrade_text(6, 7), "This project was saved with graph format 6; this version uses 7. It will be upgraded when you save. A backup of the original is kept.");
    }

    fn entry(id: &str, name: &str, modified: Option<i64>) -> Entry {
        Entry { id: id.into(), name: name.into(), revision: 0, modified_ms: modified, images: None }
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rawgraph-slint-projects-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn app_with(dir: &Path, names: &[&str]) -> (App, Vec<String>) {
        let mut lib = Library::open(&dir.join("projects.sqlite3")).unwrap();
        let ids = names.iter().map(|n| lib.create(n).unwrap().uuid().to_owned()).collect();
        (App::new(lib), ids)
    }

    #[test]
    fn list_is_most_recent_first_then_by_name_and_filters_case_insensitively() {
        let entries = vec![entry("a", "Alpha", Some(100)), entry("b", "beta", Some(300)), entry("c", "Gamma", None), entry("d", "alpine", None), entry("e", "Delta", Some(200))];
        let names = |q: &str| visible(&entries, q).into_iter().map(|i| entries[i].name.clone()).collect::<Vec<_>>();
        assert_eq!(names(""), ["beta", "Delta", "Alpha", "alpine", "Gamma"]);
        assert_eq!(names("AL"), ["Alpha", "alpine"]);
        assert_eq!(names("  beta "), ["beta"]);
        assert!(names("zzz").is_empty());
    }

    #[test]
    fn relative_time_format() {
        let now = 10_000_000_000_i64;
        let ago = |s: i64| relative_time(now, now - s * 1000);
        assert_eq!(ago(0), "just now");
        assert_eq!(ago(30), "just now");
        assert_eq!(ago(50), "1 min ago");
        assert_eq!(ago(5 * 60), "5 min ago");
        assert_eq!(ago(59 * 60), "59 min ago");
        assert_eq!(ago(2 * 3600), "2 h ago");
        assert_eq!(ago(23 * 3600 + 59 * 60), "23 h ago");
        assert_eq!(ago(3 * 86_400), "3 d ago");
        assert_eq!(ago(45 * 86_400), "1 mo ago");
        assert_eq!(ago(800 * 86_400), "2 y ago");
        assert_eq!(relative_time(now, now + 5000), "just now", "a time in the future is not negative");
    }

    #[test]
    fn utc_dates() {
        assert_eq!(format_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_utc(1_700_000_000_000), "2023-11-14 22:13 UTC");
        assert_eq!(format_utc(951_782_400_000), "2000-02-29 00:00 UTC");
    }

    #[test]
    fn arrows_follow_egui() {
        let ids: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        assert_eq!(step(&ids, None, true), Some(0));
        assert_eq!(step(&ids, None, false), Some(2));
        assert_eq!(step(&ids, Some("b"), true), Some(2));
        assert_eq!(step(&ids, Some("c"), true), Some(2), "no wrap");
        assert_eq!(step(&ids, Some("a"), false), Some(0));
        assert_eq!(step(&ids, Some("gone"), true), Some(0));
        assert_eq!(step(&[], Some("a"), true), None);
    }

    #[test]
    fn selection_only_counts_while_it_matches_the_search() {
        let entries = vec![entry("a", "Alpha", Some(1)), entry("b", "Beta", Some(2))];
        assert_eq!(settle_selection(&entries, "", Some("a"), Some("b")).as_deref(), Some("a"));
        assert_eq!(settle_selection(&entries, "", None, Some("a")).as_deref(), Some("a"), "the open project is the default");
        assert_eq!(settle_selection(&entries, "", None, None).as_deref(), Some("b"), "else the most recent");
        assert_eq!(settle_selection(&entries, "alp", Some("b"), Some("b")).as_deref(), Some("a"), "a hidden selection is dropped");
        assert_eq!(settle_selection(&entries, "zzz", Some("a"), None), None);
    }

    #[test]
    fn names_stay_unique_and_packages_get_their_extension() {
        let names: Vec<String> = ["New project", "new project 2"].map(String::from).to_vec();
        assert_eq!(unique_name("New project", &[]), "New project");
        assert_eq!(unique_name("New project", &names), "New project 3");
        assert_eq!(with_package_extension(Path::new("/x/a")), PathBuf::from("/x/a.rawgraph"));
        assert_eq!(with_package_extension(Path::new("/x/a.rawgraph")), PathBuf::from("/x/a.rawgraph"));
    }

    #[test]
    fn deleting_the_open_project_closes_it_and_deleting_another_does_not() {
        let dir = scratch("delete");
        let (mut app, ids) = app_with(&dir, &["One", "Two"]);
        app.open(&ids[0], "One").unwrap();
        app.touch();
        assert!(!delete(&mut app, &ids[1]).unwrap(), "another project: the open one stays");
        assert!(app.project.is_some() && app.dirty);
        assert!(delete(&mut app, &ids[0]).unwrap(), "the open project is reported closed");
        assert!(app.project.is_none() && !app.dirty && app.name.is_empty() && app.image.is_none() && app.node.is_none());
        assert!(app.list().unwrap().is_empty());
        assert!(delete(&mut app, &ids[0]).is_err(), "already gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_writes_pending_edits_first_and_the_open_project_is_a_no_op() {
        let dir = scratch("open");
        let (mut app, ids) = app_with(&dir, &["One", "Two"]);
        assert!(open_project(&mut app, &ids[0]).unwrap());
        assert!(!open_project(&mut app, &ids[0]).unwrap(), "already open");
        app.touch();
        assert!(open_project(&mut app, &ids[1]).unwrap());
        assert_eq!(app.name, "Two");
        assert_eq!(app.library.load(&ids[0]).unwrap().revision(), 1, "the edit of the first project was written before the switch");
        assert!(open_project(&mut app, "missing").is_err());
        assert_eq!(app.name, "Two", "a failed open keeps the current project");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_trims_refuses_empty_and_updates_the_open_name() {
        let dir = scratch("rename");
        let (mut app, ids) = app_with(&dir, &["One", "Two"]);
        app.open(&ids[0], "One").unwrap();
        assert_eq!(rename(&mut app, &ids[0], "  Shoot  ").unwrap(), "Shoot");
        assert_eq!(app.name, "Shoot");
        assert!(rename(&mut app, &ids[0], "   ").is_err());
        assert_eq!(rename(&mut app, &ids[1], "Other").unwrap(), "Other");
        assert_eq!(app.name, "Shoot", "renaming another project leaves the open name");
        let names: Vec<String> = app.list().unwrap().into_iter().map(|i| i.name).collect();
        assert_eq!(names, ["Other", "Shoot"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_project_is_opened_with_the_default_graph_and_a_unique_name() {
        let dir = scratch("create");
        let (mut app, ids) = app_with(&dir, &["New project"]);
        app.open(&ids[0], "New project").unwrap();
        app.touch();
        let id = create_and_open(&mut app).unwrap();
        assert_eq!(app.name, "New project 2");
        assert_eq!(app.project.as_ref().unwrap().uuid(), id);
        let kinds: Vec<NodeKind> = app.graph().unwrap().nodes().map(|n| n.kind).collect();
        assert!(kinds.contains(&NodeKind::Source) && kinds.contains(&NodeKind::Export));
        assert_eq!(app.library.load(&ids[0]).unwrap().revision(), 1, "the previous project's edit was written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_export_and_import_make_independent_projects() {
        let dir = scratch("package");
        let mut lib = Library::open(&dir.join("projects.sqlite3")).unwrap();
        let mut p = lib.create("Shoot").unwrap();
        lib.save(&mut p, "edit").unwrap();
        let id = p.uuid().to_owned();
        let copy = duplicate_in(&mut lib, &id).unwrap();
        assert_ne!(copy, id);
        assert!(lib.list().unwrap().iter().any(|i| i.id == copy && i.name == "Shoot copy" && i.revision == 0));
        let file = export_to(&lib, &id, &dir.join("out")).unwrap();
        assert_eq!(file, dir.join("out.rawgraph"));
        assert!(file.is_file());
        let (imported, name) = import_from(&mut lib, &file).unwrap();
        assert_eq!(name, "out");
        assert!(imported != id && imported != copy);
        assert_eq!(lib.list().unwrap().len(), 3);
        assert!(import_from(&mut lib, &dir.join("missing.rawgraph")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn describe_reads_time_and_image_count() {
        let dir = scratch("describe");
        let mut lib = Library::open(&dir.join("projects.sqlite3")).unwrap();
        let mut p = lib.create("Shoot").unwrap();
        let fresh = describe(&p);
        assert_eq!((fresh.modified_ms, fresh.images, fresh.preview.is_none()), (None, 0, true));
        lib.save(&mut p, "edit").unwrap();
        let saved = describe(&lib.load(p.uuid()).unwrap());
        assert!(saved.modified_ms.is_some_and(|t| t > 1_600_000_000_000));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
