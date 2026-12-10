//! Top-menu commands that were greyed out until #120, and the window-level keyboard shortcuts:
//! File > Open folder… (binds the folder to a Source, the folder sync scans it), Import graph… /
//! Export graph… (graph JSON), Open demo images, Clear thumbnail cache… (with a confirmation),
//! Library > Last scan report, View > Fit, and Ctrl+N / Ctrl+S / Ctrl+Shift+O / D / C / K and K.
//! The decisions (key -> command, report text, graph import, file names) are pure and tested;
//! the dialogs live in ui/file_cmds.slint (`FileCmdsState`).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Weak;
use std::sync::Arc;
use std::time::Duration;

use rawgraph_core::{Graph, ImageId, Mode, NodeData, NodeId, NodeKind};
use rawgraph_project::{Project, ThumbCache};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::folder_sync::LastScan;

// The demo picture generator (port of the egui app's testimages.rs), only used from here.
#[path = "testimages.rs"]
mod testimages;
use crate::graph_glue;
use crate::{Ctx, FileCmdsState, KeywordsState, MainWindow, Shared};

/// File name ending of an exported graph.
pub const GRAPH_EXT: &str = ".rawgraph.json";
/// Name of the library project the demo images open in.
pub const DEMO_NAME: &str = "Demo images";
/// What `window_key` returns for K (not a menu id: the keyword field takes the focus).
pub const KEYWORDS_KEY: &str = "keywords.focus";

struct State {
    ctx: Option<Weak<RefCell<Ctx>>>,
    cache: Option<Arc<ThumbCache>>,
    demo_dir: PathBuf,
    demo_busy: bool,
}

thread_local! {
    static ST: RefCell<State> = const { RefCell::new(State { ctx: None, cache: None, demo_dir: PathBuf::new(), demo_busy: false }) };
}

/// The window-level shortcut of a key press: a top-menu id, or [`KEYWORDS_KEY`] for K. Ctrl+Alt
/// (AltGr on Windows) is never a shortcut here. Windows delivers Ctrl+letter as a control character.
pub fn window_key(text: &str, ctrl: bool, shift: bool, alt: bool) -> Option<&'static str> {
    if alt {
        return None;
    }
    if ctrl {
        return match (crate::graph_input::ctrl_letter(text)?, shift) {
            ('n', false) => Some("file.new-project"),
            ('s', false) => Some("file.save"),
            ('o', true) => Some("file.open-folder"),
            ('d', true) => Some("view.viewer-window"),
            ('c', true) => Some("view.clean-feed"),
            ('k', true) => Some("view.scopes-window"),
            _ => None,
        };
    }
    (!shift && text.eq_ignore_ascii_case("k")).then_some(KEYWORDS_KEY)
}

/// Appends `ext` unless the name already ends with it; a trailing `strip` (e.g. `.json` for
/// `.rawgraph.json`) is replaced.
pub fn ensure_extension(path: PathBuf, ext: &str, strip: Option<&str>) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "untitled".to_owned());
    if name.to_lowercase().ends_with(ext) {
        return path;
    }
    let mut stem = name;
    if let Some(s) = strip.and_then(|s| stem.strip_suffix(s)) {
        stem = s.to_owned();
    }
    path.with_file_name(format!("{stem}{ext}"))
}

/// Reads an exported graph. A damaged group structure is repaired (the notes say what changed),
/// a graph of a newer format is refused.
pub fn parse_graph(text: &str) -> Result<(Graph, Vec<String>), String> {
    Graph::from_json_repaired(text).map_err(|e| e.to_string())
}

/// Status line of a finished graph import.
pub fn import_message(path: &Path, notes: &[String]) -> String {
    match notes {
        [] => format!("Imported graph from {}", path.display()),
        [one] => format!("Imported graph from {} \u{b7} repaired: {one}", path.display()),
        [first, rest @ ..] => format!("Imported graph from {} \u{b7} {} repairs: {first} \u{2026}", path.display(), rest.len() + 1),
    }
}

/// "1.5 MB" / "300 KB".
pub fn size_text(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else {
        format!("{} KB", bytes >> 10)
    }
}

/// Summary line and failed-file lines of Library > Last scan report.
pub fn report_text(report: Option<&LastScan>) -> (String, Vec<String>) {
    let Some(r) = report else {
        return ("No folder scan has finished since RawGraph started.".to_owned(), Vec::new());
    };
    let summary = format!(
        "Scan {}: {} added, {} unchanged, {} relinked, {} updated, {} failed",
        if r.cancelled { "cancelled" } else { "finished" },
        r.added,
        r.unchanged,
        r.relinked,
        r.updated,
        r.failed.len()
    );
    let failed = r.failed.iter().map(|(path, why)| format!("{}: {why}", path.display())).collect();
    (summary, failed)
}

/// Is `n` a Source with no folder and no files yet (a fresh one)?
fn is_empty_source(n: &rawgraph_core::Node) -> bool {
    n.kind.is_source() && match n.data(ImageId(0)) {
        Some(NodeData::Folder(f)) => f.is_empty(),
        None => true,
        Some(_) => false,
    }
}

/// The Source Open folder binds to: the selected Source (an intentional choice), else a Source
/// that has nothing yet; `None`: a new Source is added.
pub fn bind_target(graph: &Graph, selected: Option<NodeId>) -> Option<NodeId> {
    if let Some(id) = selected.filter(|id| graph.node(*id).is_some_and(|n| n.kind.is_source())) {
        return Some(id);
    }
    let fresh = |want_folder: bool| {
        graph.nodes().find(|n| is_empty_source(n) && matches!(n.data(ImageId(0)), Some(NodeData::Folder(_))) == want_folder).map(|n| n.id)
    };
    fresh(true).or_else(|| fresh(false))
}

/// Where a new Source goes: under the lowest node of the graph, at the left edge.
pub fn new_source_pos(graph: &Graph) -> [f32; 2] {
    let x = graph.nodes().map(|n| n.pos[0]).fold(f32::INFINITY, f32::min);
    let y = graph.nodes().map(|n| n.pos[1]).fold(f32::NEG_INFINITY, f32::max);
    if x.is_finite() && y.is_finite() { [x, y + 160.0] } else { [0.0, 300.0] }
}

/// A new library project whose Source reads `folder` (the demo images).
pub fn demo_project(folder: &Path) -> Project {
    let mut p = Project::new();
    let src = p.graph.nodes().find(|n| n.kind.is_source()).map(|n| n.id);
    if let Some(n) = src.and_then(|id| p.graph.node_mut(id)) {
        crate::source_controls::write_folder(n, Some(folder.to_string_lossy().into_owned()));
    }
    p
}

/// Wires the dialogs and the window keys. `library_path`: the library file (the demo images are
/// written next to it); `cache`: the disk thumbnail cache.
pub fn install(ui: &MainWindow, ctx: &Shared, library_path: &Path, cache: Option<Arc<ThumbCache>>) {
    let demo_dir = library_path.parent().map(PathBuf::from).unwrap_or_default().join("demo");
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.ctx = Some(std::rc::Rc::downgrade(ctx));
        s.cache = cache;
        s.demo_dir = demo_dir;
    });
    let state = ui.global::<FileCmdsState>();
    state.on_window_key({
        let weak = ui.as_weak();
        move |text, ctrl, shift, alt| {
            let Some(ui) = weak.upgrade() else { return false };
            handle_window_key(&ui, text.as_str(), ctrl, shift, alt)
        }
    });
    state.on_clear_confirm({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            clear_thumbs(&ui);
        }
    });
}

fn handle_window_key(ui: &MainWindow, text: &str, ctrl: bool, shift: bool, alt: bool) -> bool {
    let Some(id) = window_key(text, ctrl, shift, alt) else { return false };
    if id == KEYWORDS_KEY {
        return focus_keywords(ui);
    }
    // Run after the key event (a file dialog must not open inside the key handler).
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_menu_action(SharedString::from(id));
        }
    });
    true
}

fn shared() -> Option<Shared> {
    ST.with(|s| s.borrow().ctx.as_ref().and_then(Weak::upgrade))
}

/// K: the add field of the keywords section takes the focus (an image must be selected; with a
/// Timelapse node selected K stays its keyframe key). The Metadata panel opens when it is hidden.
fn focus_keywords(ui: &MainWindow) -> bool {
    let Some(ctx) = shared() else { return false };
    let wanted = match ctx.try_borrow() {
        Ok(c) => c.app.image.is_some() && crate::timelapse::timelapse_node(&c.app).is_none(),
        Err(_) => false,
    };
    if !wanted {
        return false;
    }
    if !ui.get_show_metadata() {
        ui.invoke_menu_action("view.metadata".into());
        // The section shows from the next frame: ask then.
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(32), move || {
            if let Some(ui) = weak.upgrade() {
                request_keyword_focus(&ui);
            }
        });
        return true;
    }
    request_keyword_focus(ui);
    true
}

/// Sets `KeywordsState.focus-request` (the section focuses its field and resets the flag). A flag
/// left set (the section did not see the change) is cleared first and set again a moment later.
pub fn request_keyword_focus(ui: &MainWindow) {
    let k = ui.global::<KeywordsState>();
    if !k.get_focus_request() {
        k.set_focus_request(true);
        return;
    }
    k.set_focus_request(false);
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(16), move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<KeywordsState>().set_focus_request(true);
        }
    });
}

fn has_project(ctx: &Shared) -> bool {
    ctx.try_borrow().is_ok_and(|c| c.app.project.is_some())
}

/// File > Open folder… (Ctrl+Shift+O): the folder goes to the selected Source, a fresh Source or
/// a new one; the folder sync notices the new folder at once and scans it.
pub fn open_folder(ui: &MainWindow, ctx: &Shared) {
    if let Some(why) = crate::rename::running_reason() {
        return ui.set_status(why.into());
    }
    if !has_project(ctx) {
        return ui.set_status("Open or create a project first".into());
    }
    // The dialog must not run while the context is borrowed.
    let Some(dir) = rfd::FileDialog::new().set_title("Open folder").pick_folder() else { return };
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    let c = &mut *c;
    let Some(id) = bind_open_folder(c, &dir) else { return };
    c.graph.sel.replace(id);
    c.app.select(None, Some(id));
    graph_glue::graph_edited(ui, c);
    ui.set_node_title(c.app.node_title().into());
    crate::refresh_gallery(ui, c);
    graph_glue::say(ui, c, format!("Scanning {}", dir.display()));
}

pub(crate) fn bind_open_folder(c: &mut Ctx, dir: &Path) -> Option<NodeId> {
    let selected = c.graph.sel.primary().or(c.app.node);
    let g = c.app.graph()?;
    let id = match bind_target(g, selected) {
        Some(id) => id,
        None => {
            let at = new_source_pos(g);
            let id = c.app.add_node(NodeKind::Source, at)?;
            if let Some(group) = c.graph.nav.level() {
                if let Err(e) = c.app.edit_graph(|g| g.adopt(group, &[id]).map_err(|e| e.to_string())) {
                    c.app.status = e;
                }
            }
            id
        }
    };
    c.app.set_source_folder_for(id, Some(dir.to_string_lossy().into_owned()));
    // Subfolders are included (as the egui app did); the Source card can turn that off.
    let _ = c.app.edit_graph(|g| {
        if let Some(n) = g.node_mut(id) {
            let mode = n.mode;
            n.mode = Mode::All;
            n.set_param("subfolders", ImageId(0), 1.0);
            n.mode = mode;
        }
        Ok(())
    });
    Some(id)
}

/// File > Import graph…: replaces the graph of the open project (one undo step).
pub fn import_graph(ui: &MainWindow, ctx: &Shared) {
    if !has_project(ctx) {
        return ui.set_status("Open or create a project first".into());
    }
    let Some(path) = rfd::FileDialog::new().set_title("Import graph").add_filter("RawGraph graph", &["json"]).pick_file() else { return };
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    let c = &mut *c;
    let loaded = std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| parse_graph(&t));
    match loaded {
        Ok((graph, notes)) => {
            c.app.replace_graph(graph);
            c.graph.nav.clear();
            c.graph.saved_views.clear();
            c.graph.sel.clear();
            c.graph.wire = None;
            if let Some(n) = c.app.node {
                c.graph.sel.replace(n);
            }
            graph_glue::graph_edited(ui, c);
            graph_glue::fit_now(ui, c);
            ui.set_node_title(c.app.node_title().into());
            crate::refresh_gallery(ui, c);
            graph_glue::say(ui, c, import_message(&path, &notes));
        }
        Err(e) => graph_glue::say(ui, c, format!("Cannot import {}: {e}", path.display())),
    }
}

/// File > Export graph…: writes the graph of the open project as JSON.
pub fn export_graph(ui: &MainWindow, ctx: &Shared) {
    if !has_project(ctx) {
        return ui.set_status("Open or create a project first".into());
    }
    let Some(path) = rfd::FileDialog::new()
        .set_title("Export graph")
        .set_file_name(format!("graph{GRAPH_EXT}"))
        .add_filter("RawGraph graph (*.rawgraph.json)", &["json"])
        .save_file()
    else {
        return;
    };
    let path = ensure_extension(path, GRAPH_EXT, Some(".json"));
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    let c = &mut *c;
    let Some(text) = c.app.graph().map(Graph::to_json) else { return };
    let msg = match std::fs::write(&path, text) {
        Ok(()) => format!("Exported graph to {}", path.display()),
        Err(e) => format!("Cannot export {}: {e}", path.display()),
    };
    graph_glue::say(ui, c, msg);
}

/// File > Open demo images: writes the three test pictures (once, in the background) and opens
/// the "Demo images" project that reads them.
pub fn open_demo(ui: &MainWindow) {
    if let Some(why) = crate::rename::running_reason() {
        return ui.set_status(why.into());
    }
    let dir = ST.with(|s| {
        let mut s = s.borrow_mut();
        if s.demo_busy {
            return None;
        }
        s.demo_busy = true;
        Some(s.demo_dir.clone())
    });
    let Some(dir) = dir else { return ui.set_status("The demo images are being prepared\u{2026}".into()) };
    ui.set_status("Preparing the demo images\u{2026}".into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let result = testimages::write_all(&dir);
        let _ = weak.upgrade_in_event_loop(move |ui| demo_ready(&ui, result));
    });
}

fn demo_ready(ui: &MainWindow, result: Result<PathBuf, String>) {
    ST.with(|s| s.borrow_mut().demo_busy = false);
    let folder = match result {
        Ok(f) => f,
        Err(e) => return ui.set_status(e.into()),
    };
    let Some(ctx) = shared() else { return };
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    let c = &mut *c;
    if let Err(e) = c.app.flush() {
        return ui.set_status(e.into());
    }
    let existing = c.app.list().ok().and_then(|l| l.into_iter().find(|p| p.name == DEMO_NAME)).map(|p| p.id);
    let id = match existing {
        Some(id) => id,
        None => match c.app.library.create_from(DEMO_NAME, demo_project(&folder)) {
            Ok(p) => p.uuid().to_owned(),
            Err(e) => return ui.set_status(e.to_string().into()),
        },
    };
    match c.app.open(&id, DEMO_NAME) {
        Ok(()) => {
            crate::show_project(ui, c);
            crate::projects::refresh(ui, c);
            graph_glue::say(ui, c, "Opened the demo images (three synthetic test pictures)".into());
        }
        Err(e) => ui.set_status(e.into()),
    }
}

/// File > Clear thumbnail cache…: asks first, with the size on disk.
pub fn open_clear_thumbs(ui: &MainWindow) {
    let Some(cache) = ST.with(|s| s.borrow().cache.clone()) else {
        return ui.set_status("There is no thumbnail cache on disk".into());
    };
    let state = ui.global::<FileCmdsState>();
    state.set_clear_text(format!("Delete the thumbnails kept on disk ({})?", size_text(cache.total_bytes())).into());
    state.set_clear_open(true);
}

fn clear_thumbs(ui: &MainWindow) {
    ui.global::<FileCmdsState>().set_clear_open(false);
    let Some(cache) = ST.with(|s| s.borrow().cache.clone()) else { return };
    let freed = cache.clear();
    ui.set_status(format!("Thumbnail cache cleared ({} freed)", size_text(freed)).into());
}

/// Library > Last scan report.
pub fn open_report(ui: &MainWindow, ctx: &Shared) {
    let report = ctx.try_borrow().ok().and_then(|c| c.folder_sync.last_report.clone());
    let (summary, failed) = report_text(report.as_ref());
    let state = ui.global::<FileCmdsState>();
    state.set_report_summary(summary.into());
    state.set_report_failed(ModelRc::new(VecModel::from(failed.into_iter().map(SharedString::from).collect::<Vec<_>>())));
    state.set_report_open(true);
}

/// View > Fit: the same as Ctrl+0 on the viewer. Its zoom lives in ui/viewer.slint, so the key is
/// sent to it: ui/main.slint gives the viewer the focus when this menu id is picked, and the key
/// follows once the menu has closed (an open menu takes every key).
pub fn fit_viewer(ui: &MainWindow) {
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        use slint::platform::{Key, WindowEvent};
        let Some(ui) = weak.upgrade() else { return };
        let w = ui.window();
        let ctrl = SharedString::from(Key::Control);
        w.dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
        w.dispatch_event(WindowEvent::KeyPressed { text: "0".into() });
        w.dispatch_event(WindowEvent::KeyReleased { text: "0".into() });
        w.dispatch_event(WindowEvent::KeyReleased { text: ctrl });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_keys_map_to_menu_commands_that_exist() {
        let ctrl = |t| window_key(t, true, false, false);
        let ctrl_shift = |t| window_key(t, true, true, false);
        assert_eq!(ctrl("n"), Some("file.new-project"));
        assert_eq!(ctrl("\u{e}"), Some("file.new-project"), "Windows sends the control character");
        assert_eq!(ctrl("s"), Some("file.save"));
        assert_eq!(ctrl("\u{13}"), Some("file.save"));
        assert_eq!(ctrl_shift("O"), Some("file.open-folder"));
        assert_eq!(ctrl_shift("\u{f}"), Some("file.open-folder"));
        assert_eq!(ctrl_shift("D"), Some("view.viewer-window"));
        assert_eq!(ctrl_shift("C"), Some("view.clean-feed"));
        assert_eq!(ctrl_shift("K"), Some("view.scopes-window"));
        for id in [ctrl("n"), ctrl("s"), ctrl_shift("o"), ctrl_shift("d"), ctrl_shift("c"), ctrl_shift("k")].into_iter().flatten() {
            assert!(crate::menu::parse(id).is_some(), "{id} has no menu handler");
        }
        // Keys that stay with the graph, the viewer or the system.
        assert_eq!(ctrl("c"), None, "Ctrl+C copies nodes");
        assert_eq!(ctrl("d"), None, "Ctrl+D bypasses");
        assert_eq!(ctrl("o"), None);
        assert_eq!(ctrl_shift("s"), None);
        assert_eq!(window_key("s", true, false, true), None, "Ctrl+Alt (AltGr) is never a shortcut");
        assert_eq!(window_key("0", true, false, false), None, "Ctrl+0 is the viewer's Fit");
        assert_eq!(window_key("q", true, false, false), None, "Ctrl+Q stays in ui/main.slint");
    }

    #[test]
    fn k_focuses_the_keyword_field_but_shift_k_and_other_letters_do_not() {
        assert_eq!(window_key("k", false, false, false), Some(KEYWORDS_KEY));
        assert_eq!(window_key("K", false, false, false), Some(KEYWORDS_KEY));
        assert_eq!(window_key("K", false, true, false), None, "Shift+K removes a Timelapse keyframe");
        assert_eq!(window_key("k", false, false, true), None);
        for t in ["v", "f", "c", "m", "p", "1"] {
            assert_eq!(window_key(t, false, false, false), None, "{t} is not a window key");
        }
        assert!(crate::menu::parse(KEYWORDS_KEY).is_none(), "not a menu id");
    }

    #[test]
    fn graph_files_get_the_rawgraph_json_ending() {
        let p = |s: &str| ensure_extension(PathBuf::from(s), GRAPH_EXT, Some(".json"));
        assert_eq!(p("a/graph"), PathBuf::from("a/graph.rawgraph.json"));
        assert_eq!(p("a/graph.json"), PathBuf::from("a/graph.rawgraph.json"));
        assert_eq!(p("a/graph.rawgraph.json"), PathBuf::from("a/graph.rawgraph.json"));
        assert_eq!(p("a/Graph.RAWGRAPH.JSON"), PathBuf::from("a/Graph.RAWGRAPH.JSON"));
    }

    #[test]
    fn graph_export_and_import_round_trip() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [200.0, 0.0]);
        let out = g.add_node(NodeKind::Output, [400.0, 0.0]);
        g.connect(src, exp, 0).unwrap();
        g.connect(exp, out, 0).unwrap();
        let (back, notes) = parse_graph(&g.to_json()).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(back.nodes().count(), 3);
        assert_eq!(back.edges(), g.edges());
        assert_eq!(import_message(Path::new("g.rawgraph.json"), &notes), "Imported graph from g.rawgraph.json");
    }

    #[test]
    fn a_damaged_group_is_repaired_on_import_and_the_status_says_so() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [200.0, 0.0]);
        let con = g.add_node(NodeKind::Contrast, [400.0, 0.0]);
        let out = g.add_node(NodeKind::Output, [600.0, 0.0]);
        for (a, b) in [(src, exp), (exp, con), (con, out)] {
            g.connect(a, b, 0).unwrap();
        }
        let grp = g.group_nodes(&[exp, con], "Tone").unwrap();
        let mut doc: serde_json::Value = serde_json::from_str(&g.to_json()).unwrap();
        doc["nodes"][grp.0.to_string()]["group"]["members"].as_array_mut().unwrap().push(serde_json::json!(777));
        let text = doc.to_string();
        assert!(Graph::from_json(&text).is_err(), "the strict loader refuses it");
        let (fixed, notes) = parse_graph(&text).expect("repaired");
        assert!(!notes.is_empty());
        assert!(fixed.node(grp).is_some());
        let msg = import_message(Path::new("x.json"), &notes);
        assert!(msg.starts_with("Imported graph from x.json \u{b7} "), "{msg}");
        assert!(parse_graph("{ not json").is_err());
        assert!(parse_graph(r#"{"format_version": 999999, "nodes": {}, "edges": []}"#).unwrap_err().contains("newer"));
    }

    #[test]
    fn open_folder_prefers_the_selected_source_then_a_fresh_one() {
        let mut g = Graph::new();
        let used = g.add_node(NodeKind::Source, [0.0, 0.0]);
        assert!(g.node_mut(used).unwrap().set_data(ImageId(0), Some(NodeData::Folder("/photos".into()))));
        let exp = g.add_node(NodeKind::Exposure, [200.0, 50.0]);
        assert_eq!(bind_target(&g, Some(used)), Some(used), "a selected Source is intentional");
        assert_eq!(bind_target(&g, Some(exp)), None, "no fresh Source: a new one is added");
        let fresh = g.add_node(NodeKind::Source, [0.0, 200.0]);
        assert_eq!(bind_target(&g, Some(exp)), Some(fresh), "a Source without data");
        let empty = g.add_node(NodeKind::Source, [0.0, 400.0]);
        assert!(g.node_mut(empty).unwrap().set_data(ImageId(0), Some(NodeData::Folder(String::new()))));
        assert_eq!(bind_target(&g, None), Some(empty), "an emptied Source comes first");
        assert_eq!(new_source_pos(&g), [0.0, 560.0]);
        assert_eq!(new_source_pos(&Graph::new()), [0.0, 300.0]);
    }

    #[test]
    fn the_demo_project_reads_the_demo_folder() {
        let p = demo_project(Path::new("/data/demo"));
        let src = p.graph.nodes().find(|n| n.kind.is_source()).expect("Source");
        assert_eq!(crate::source_controls::folder_of(src).0.as_deref(), Some("/data/demo"));
    }

    #[test]
    fn scan_report_text_names_counts_and_failed_files() {
        let (s, f) = report_text(None);
        assert!(s.starts_with("No folder scan"));
        assert!(f.is_empty());
        let r = LastScan { added: 3, unchanged: 10, relinked: 1, updated: 0, cancelled: false, failed: vec![(PathBuf::from("a/b.nef"), "truncated file".into())] };
        let (s, f) = report_text(Some(&r));
        assert_eq!(s, "Scan finished: 3 added, 10 unchanged, 1 relinked, 0 updated, 1 failed");
        assert_eq!(f, vec![format!("{}: truncated file", Path::new("a/b.nef").display())]);
        let (s, _) = report_text(Some(&LastScan { cancelled: true, ..LastScan::default() }));
        assert!(s.starts_with("Scan cancelled"));
    }

    #[test]
    fn sizes_are_shown_in_kb_or_mb() {
        assert_eq!(size_text(0), "0 KB");
        assert_eq!(size_text(300 * 1024), "300 KB");
        assert_eq!(size_text(3 * 1024 * 1024 / 2), "1.5 MB");
    }
}
