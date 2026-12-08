//! Graph > Save selection as recipe… / Recipes… (port of the egui `recipes.rs` and its prompt / manage window).
//! Storage is exactly the egui one: `<data dir>/recipes/<name>.rawgraph-recipe.json` (a `Subgraph` as JSON), same
//! name rules, never overwritten. The storage functions are a copy of `rawgraph-app/src/recipes.rs` (that crate is
//! the egui binary and cannot be a dependency). Inserting is one undo step at the centre of the graph view.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use rawgraph_core::{MacroFile, NodeKind, Subgraph};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::graph_edit::{self, Anchor};
use crate::graph_glue;
use crate::{Ctx, MainWindow, RecipeRow, RecipesUi, Shared};

pub const RECIPE_EXT: &str = ".rawgraph-recipe.json";
const MAX_STEM_CHARS: usize = 80;
const MAX_RECIPE_BYTES: u64 = 4 << 20;

/// Reduces free text to a safe file stem (same rules as the egui app). `None` when nothing is left.
pub fn safe_name(name: &str) -> Option<String> {
    let mapped: String = name
        .trim()
        .chars()
        .map(|c| if c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
        .collect();
    let trimmed = mapped.trim_matches(|c: char| c == '.' || c == ' ');
    let mut stem: String = trimmed.chars().take(MAX_STEM_CHARS).collect();
    stem = stem.trim_matches(|c: char| c == '.' || c == ' ').to_owned();
    if stem.is_empty() {
        return None;
    }
    let upper = stem.to_ascii_uppercase();
    let base = upper.split('.').next().unwrap_or("");
    let reserved = matches!(base, "CON" | "PRN" | "AUX" | "NUL")
        || ((base.starts_with("COM") || base.starts_with("LPT")) && base.len() == 4 && base.as_bytes()[3].is_ascii_digit());
    if reserved {
        stem.push('_');
    }
    Some(stem)
}

fn recipe_path(dir: &Path, stem: &str) -> PathBuf {
    dir.join(format!("{stem}{RECIPE_EXT}"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecipeInfo {
    pub stem: String,
    pub usable: bool,
    pub nodes: usize,
    pub note: String,
}

fn read_limited(path: &Path) -> Result<String, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".to_owned());
    }
    if meta.len() > MAX_RECIPE_BYTES {
        return Err("file is too large".to_owned());
    }
    std::fs::read_to_string(path).map_err(|e| e.to_string())
}

fn parse_file_notes(path: &Path) -> Result<(Subgraph, Vec<String>), String> {
    let text = read_limited(path)?;
    let (sub, notes) = Subgraph::from_json_with_notes(&text).map_err(|e| e.to_string())?;
    if sub.is_empty() {
        return Err("the recipe holds no nodes".to_owned());
    }
    Ok((sub, notes))
}

/// All recipe files in `dir`, sorted by name; unreadable or corrupt files are listed as unusable.
pub fn list(dir: &Path) -> Vec<RecipeInfo> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<RecipeInfo> = rd
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_string_lossy().into_owned();
            let stem = name.strip_suffix(RECIPE_EXT)?.to_owned();
            if stem.is_empty() || !e.file_type().ok()?.is_file() {
                return None;
            }
            Some(match parse_file_notes(&path) {
                Ok((sub, _)) => RecipeInfo { stem, usable: true, nodes: sub.node_count(), note: String::new() },
                Err(note) => RecipeInfo { stem, usable: false, nodes: 0, note },
            })
        })
        .collect();
    out.sort_by_key(|r| r.stem.to_lowercase());
    out
}

fn name_taken(dir: &Path, stem: &str) -> bool {
    let wanted = stem.to_lowercase();
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    rd.flatten().any(|e| e.file_name().to_string_lossy().strip_suffix(RECIPE_EXT).is_some_and(|o| o.to_lowercase() == wanted))
}

fn write_new(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| format!("Cannot write {}: {e}", path.display()))?;
    f.write_all(text.as_bytes()).map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

/// Stores a new recipe; never overwrites. Returns the stem written.
pub fn save(dir: &Path, name: &str, sub: &Subgraph) -> Result<String, String> {
    let stem = safe_name(name).ok_or_else(|| "Give the recipe a name".to_owned())?;
    if sub.is_empty() {
        return Err("Nothing to save: the selection is empty".to_owned());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let path = recipe_path(dir, &stem);
    if path.exists() || name_taken(dir, &stem) {
        return Err(format!("A recipe named \"{stem}\" already exists"));
    }
    write_new(&path, &sub.to_json())?;
    Ok(stem)
}

fn checked_stem(stem: &str) -> Result<&str, String> {
    match safe_name(stem) {
        Some(s) if s == stem => Ok(stem),
        _ => Err(format!("\"{stem}\" is not a valid recipe name")),
    }
}

fn load_with_notes(dir: &Path, stem: &str) -> Result<(Subgraph, Vec<String>), String> {
    let stem = checked_stem(stem)?;
    parse_file_notes(&recipe_path(dir, stem)).map_err(|e| format!("Recipe \"{stem}\" cannot be used: {e}"))
}

/// Deletes `<dir>/<stem>.rawgraph-recipe.json` and nothing else.
fn delete(dir: &Path, stem: &str) -> Result<(), String> {
    let stem = checked_stem(stem)?;
    let path = recipe_path(dir, stem);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| format!("Recipe \"{stem}\" does not exist"))?;
    if !meta.is_file() {
        return Err(format!("\"{stem}\" is not a recipe file"));
    }
    std::fs::remove_file(&path).map_err(|e| format!("Cannot delete: {e}"))
}

/// Copies a recipe file from anywhere into the folder (validated first); the name comes from the file name.
fn import(dir: &Path, source: &Path) -> Result<String, String> {
    let (sub, _) = parse_file_notes(source).map_err(|e| format!("{} is not a usable recipe: {e}", source.display()))?;
    let file = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = file.strip_suffix(RECIPE_EXT).or_else(|| file.rsplit_once('.').map(|(s, _)| s)).unwrap_or(&file).to_owned();
    save(dir, &name, &sub)
}

// ---- Custom nodes (egui "macros"): same folder, copy of `rawgraph-app/src/macros.rs` ----
// The file extension, the JSON and the format number are unchanged, so files of both frontends interchange.

pub const NODE_EXT: &str = ".rawgraph-macro.json";
const MAX_NODE_BYTES: u64 = 8 << 20;

fn node_path(dir: &Path, stem: &str) -> PathBuf {
    dir.join(format!("{stem}{NODE_EXT}"))
}

fn parse_node(path: &Path) -> Result<(MacroFile, Vec<String>), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".to_owned());
    }
    if meta.len() > MAX_NODE_BYTES {
        return Err("file is too large".to_owned());
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    MacroFile::from_json_with_notes(&text).map_err(|e| e.to_string())
}

/// All custom node files in `dir`, sorted by name; unreadable ones are listed as unusable.
pub fn list_nodes(dir: &Path) -> Vec<RecipeInfo> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<RecipeInfo> = rd
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_string_lossy().into_owned();
            let stem = name.strip_suffix(NODE_EXT)?.to_owned();
            if stem.is_empty() || !e.file_type().ok()?.is_file() {
                return None;
            }
            Some(match parse_node(&path) {
                Ok((m, _)) => RecipeInfo { stem, usable: true, nodes: m.node_count(), note: m.description.clone() },
                Err(note) => RecipeInfo { stem, usable: false, nodes: 0, note },
            })
        })
        .collect();
    out.sort_by_key(|r| r.stem.to_lowercase());
    out
}

fn node_name_taken(dir: &Path, stem: &str) -> bool {
    let wanted = stem.to_lowercase();
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    rd.flatten().any(|e| e.file_name().to_string_lossy().strip_suffix(NODE_EXT).is_some_and(|o| o.to_lowercase() == wanted))
}

/// Stores a new custom node; never overwrites. Returns the stem written.
pub fn save_node(dir: &Path, m: &MacroFile) -> Result<String, String> {
    let stem = safe_name(&m.name).ok_or_else(|| "Give the custom node a name".to_owned())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let path = node_path(dir, &stem);
    if path.exists() || node_name_taken(dir, &stem) {
        return Err(format!("A custom node named \"{stem}\" already exists"));
    }
    let text = m.to_json();
    if text.len() as u64 > MAX_NODE_BYTES {
        return Err(format!("The custom node would be {} MB; custom nodes are limited to {} MB", text.len() >> 20, MAX_NODE_BYTES >> 20));
    }
    write_new(&path, &text)?;
    Ok(stem)
}

fn load_node(dir: &Path, stem: &str) -> Result<(MacroFile, Vec<String>), String> {
    let stem = match safe_name(stem) {
        Some(s) if s == stem => s,
        _ => return Err(format!("\"{stem}\" is not a valid custom node name")),
    };
    parse_node(&node_path(dir, &stem)).map_err(|e| format!("Custom node \"{stem}\" cannot be used: {e}"))
}

fn delete_node(dir: &Path, stem: &str) -> Result<(), String> {
    let stem = match safe_name(stem) {
        Some(s) if s == stem => s,
        _ => return Err(format!("\"{stem}\" is not a valid custom node name")),
    };
    let path = node_path(dir, &stem);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| format!("Custom node \"{stem}\" does not exist"))?;
    if !meta.is_file() {
        return Err(format!("\"{stem}\" is not a custom node file"));
    }
    std::fs::remove_file(&path).map_err(|e| format!("Cannot delete: {e}"))
}

fn import_node(dir: &Path, source: &Path) -> Result<String, String> {
    let (m, _) = parse_node(source).map_err(|e| format!("{} is not a usable custom node: {e}", source.display()))?;
    save_node(dir, &m)
}

// ---- Slint glue ----

thread_local! {
    static DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    /// (stem, name) of the saved custom nodes for the add-node search; refreshed when one is saved,
    /// imported or deleted, so the search never touches the disk.
    static CUSTOM: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    /// Recipe stems for the canvas right-click menu (same refresh as `CUSTOM`).
    static RECIPES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// File stems of the custom node files in `dir`, sorted; only a directory listing (no parsing).
pub fn custom_stems(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let stem = name.strip_suffix(NODE_EXT)?.to_owned();
            (!stem.is_empty() && e.file_type().ok()?.is_file()).then_some(stem)
        })
        .collect();
    out.sort_by_key(|s| s.to_lowercase());
    out
}

/// Replaces the cached custom node list used by the add-node search.
pub fn set_custom_cache(stems: Vec<String>) {
    CUSTOM.with(|c| *c.borrow_mut() = stems.into_iter().map(|s| (s.clone(), s)).collect());
}

/// The cached custom nodes as (stem, name) for the add-node search.
pub fn custom_choices() -> Vec<(String, String)> {
    CUSTOM.with(|c| c.borrow().clone())
}

/// File stems of the recipe files in `dir`, sorted; only a directory listing (no parsing).
pub fn recipe_stems_in(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let stem = name.strip_suffix(RECIPE_EXT)?.to_owned();
            (!stem.is_empty() && e.file_type().ok()?.is_file()).then_some(stem)
        })
        .collect();
    out.sort_by_key(|s| s.to_lowercase());
    out
}

/// The cached recipe stems for the canvas menu.
pub fn recipe_stems() -> Vec<String> {
    RECIPES.with(|c| c.borrow().clone())
}

fn refresh_custom_cache() {
    set_custom_cache(dir().map(|d| custom_stems(&d)).unwrap_or_default());
    RECIPES.with(|c| *c.borrow_mut() = dir().map(|d| recipe_stems_in(&d)).unwrap_or_default());
}

/// The data directory (the folder of the project library); recipes live in its `recipes` subfolder like in egui.
pub fn set_root(root: Option<PathBuf>) {
    DIR.with(|d| *d.borrow_mut() = root.map(|r| r.join("recipes")));
    refresh_custom_cache();
}

fn dir() -> Option<PathBuf> {
    DIR.with(|d| d.borrow().clone())
}

fn refresh(ui: &MainWindow) {
    refresh_custom_cache();
    let recipes = dir().map(|d| list(&d)).unwrap_or_default().into_iter().map(|r| RecipeRow {
        detail: if r.usable { format!("{} node(s)", r.nodes).into() } else { format!("unusable: {}", r.note).into() },
        stem: r.stem.into(),
        usable: r.usable,
        custom: false,
    });
    let nodes = dir().map(|d| list_nodes(&d)).unwrap_or_default().into_iter().map(|r| RecipeRow {
        detail: if !r.usable {
            format!("unusable: {}", r.note).into()
        } else if r.note.is_empty() {
            format!("Custom node, {} node(s)", r.nodes).into()
        } else {
            format!("Custom node, {} node(s): {}", r.nodes, r.note).into()
        },
        stem: r.stem.into(),
        usable: r.usable,
        custom: true,
    });
    let rows: Vec<RecipeRow> = recipes.chain(nodes).collect();
    ui.global::<RecipesUi>().set_rows(ModelRc::new(VecModel::from(rows)));
}

/// The one selected group box, if the selection is exactly that.
fn selected_group(c: &Ctx) -> Option<rawgraph_core::NodeId> {
    let g = c.app.graph()?;
    match c.graph.sel.ids() {
        [id] if g.node(*id).is_some_and(|n| n.kind == NodeKind::Group) => Some(*id),
        _ => None,
    }
}

/// Graph > Save group as custom node…: asks for a name when exactly one group is selected.
pub fn open_save_node(ui: &MainWindow, c: &mut Ctx) {
    if dir().is_none() {
        return graph_glue::say(ui, c, "Custom nodes are not available".into());
    }
    let Some(id) = selected_group(c) else {
        return graph_glue::say(ui, c, "Select a group to save as a custom node".into());
    };
    let label = c.app.graph().and_then(|g| g.node(id)).and_then(|n| n.group()).map(|d| d.label.clone()).unwrap_or_default();
    let s = ui.global::<RecipesUi>();
    s.set_save_node(true);
    s.set_save_name(label.into());
    s.set_error("".into());
    s.set_save_open(true);
}

fn save_node_named(ui: &MainWindow, c: &mut Ctx, name: &str) {
    let s = ui.global::<RecipesUi>();
    let Some(dir) = dir() else { return s.set_error("Custom nodes are not available".into()) };
    let Some(id) = selected_group(c) else {
        return s.set_error("Select a group to save as a custom node".into());
    };
    let Some(g) = c.app.graph() else { return };
    let result = g.extract_macro(id, name, "").map_err(|e| e.to_string()).and_then(|m| save_node(&dir, &m));
    match result {
        Ok(stem) => {
            refresh_custom_cache();
            s.set_save_open(false);
            graph_glue::say(ui, c, format!("Saved custom node \"{stem}\""));
        }
        Err(e) => s.set_error(e.into()),
    }
}

/// Loads the custom node `stem` and inserts it as a group copy at graph point `at` (adopted into
/// the open group level) in one graph edit. Returns the new group and the loader's notes.
fn place_node(c: &mut Ctx, stem: &str, at: [f32; 2], conn: Option<crate::graph_view::Conn>, splice: Option<rawgraph_core::Edge>) -> Result<(rawgraph_core::NodeId, Vec<String>, bool), String> {
    let dir = dir().ok_or_else(|| "Custom nodes are not available".to_owned())?;
    let (m, notes) = load_node(&dir, stem)?;
    let level = c.graph.nav.level();
    let id = c.app.edit_graph(|g| {
        let backup = g.clone();
        let id = g.insert_macro(&m, at).map_err(|e| e.to_string())?;
        if let Some(open) = level {
            if let Err(e) = g.adopt(open, &[id]) {
                *g = backup;
                return Err(format!("Custom node \"{stem}\" was not inserted: {e}"));
            }
        }
        Ok((id, crate::graph_edit::link_group(g, id, conn, splice)))
    })?;
    Ok((id.0, notes, id.1))
}

/// Inserts the custom node as a group copy at the centre of the graph view: one undo step.
fn insert_node(ui: &MainWindow, c: &mut Ctx, stem: &str) {
    let s = ui.global::<RecipesUi>();
    let size = c.graph.canvas;
    let at = c.graph.inter.view.to_graph([size[0] / 2.0, size[1] / 2.0]);
    match place_node(c, stem, at, None, None) {
        Ok((id, notes, _)) => {
            c.graph.sel.set(vec![id]);
            s.set_manage_open(false);
            graph_glue::graph_edited(ui, c);
            let extra = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join("; ")) };
            graph_glue::say(ui, c, format!("Inserted custom node \"{stem}\" as a copy{extra}"));
        }
        Err(e) => s.set_error(e.into()),
    }
}

/// Add-node search: inserts the custom node `stem` at graph point `at` (one undo step, selected).
pub fn insert_node_at(ui: &MainWindow, c: &mut Ctx, stem: &str, at: [f32; 2]) {
    insert_node_linked(ui, c, stem, at, None, None);
}

pub fn insert_node_linked(ui: &MainWindow, c: &mut Ctx, stem: &str, at: [f32; 2], conn: Option<crate::graph_view::Conn>, splice: Option<rawgraph_core::Edge>) {
    match place_node(c, stem, at, conn, splice) {
        Ok((id, notes, linked)) => {
            c.graph.wire = None;
            c.graph.sel.replace(id);
            graph_glue::graph_edited(ui, c);
            let extra = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join("; ")) };
            let link_note = if linked { "" } else { "; inserted unconnected: no compatible ports" };
            graph_glue::say(ui, c, format!("Inserted custom node \"{stem}\" as a copy{extra}{link_note}"));
        }
        Err(e) => graph_glue::say(ui, c, e),
    }
}

fn remove_node(ui: &MainWindow, stem: &str) {
    let s = ui.global::<RecipesUi>();
    let Some(dir) = dir() else { return };
    match delete_node(&dir, stem) {
        Ok(()) => s.set_error("".into()),
        Err(e) => s.set_error(e.into()),
    }
    refresh(ui);
}

/// Graph > Save selection as recipe…: asks for a name when nodes are selected.
pub fn open_save(ui: &MainWindow, c: &mut Ctx) {
    if dir().is_none() {
        return graph_glue::say(ui, c, "Recipes are not available".into());
    }
    if c.app.graph().and_then(|g| graph_edit::copy(g, c.graph.sel.ids())).is_none() {
        return graph_glue::say(ui, c, "Select the nodes for the recipe first".into());
    }
    let s = ui.global::<RecipesUi>();
    s.set_save_node(false);
    s.set_save_name("".into());
    s.set_error("".into());
    s.set_save_open(true);
}

/// Graph > Recipes…: the saved recipes with Insert / Delete / Import.
pub fn open_manage(ui: &MainWindow, c: &mut Ctx) {
    if dir().is_none() {
        return graph_glue::say(ui, c, "Recipes are not available".into());
    }
    refresh(ui);
    let s = ui.global::<RecipesUi>();
    s.set_error("".into());
    s.set_manage_open(true);
}

fn save_dispatch(ui: &MainWindow, c: &mut Ctx, name: &str) {
    if ui.global::<RecipesUi>().get_save_node() {
        save_node_named(ui, c, name);
    } else {
        save_named(ui, c, name);
    }
}

fn save_named(ui: &MainWindow, c: &mut Ctx, name: &str) {
    let s = ui.global::<RecipesUi>();
    let Some(dir) = dir() else { return s.set_error("Recipes are not available".into()) };
    let Some(sub) = c.app.graph().and_then(|g| graph_edit::copy(g, c.graph.sel.ids())) else {
        return s.set_error("Select the nodes for the recipe first".into());
    };
    match save(&dir, name, &sub) {
        Ok(stem) => {
            refresh_custom_cache();
            s.set_save_open(false);
            graph_glue::say(ui, c, format!("Saved recipe \"{stem}\" ({} node(s))", sub.node_count()));
        }
        Err(e) => s.set_error(e.into()),
    }
}

/// Inserts the recipe at the centre of the graph view: one undo step (`graph_edited` records it).
fn insert(ui: &MainWindow, c: &mut Ctx, stem: &str) {
    let s = ui.global::<RecipesUi>();
    let Some(dir) = dir() else { return s.set_error("Recipes are not available".into()) };
    let (sub, notes) = match load_with_notes(&dir, stem) {
        Ok(v) => v,
        Err(e) => return s.set_error(e.into()),
    };
    let size = c.graph.canvas;
    let at = c.graph.inter.view.to_graph([size[0] / 2.0, size[1] / 2.0]);
    let level = c.graph.nav.level();
    match c.app.edit_graph(|g| graph_edit::paste(g, &sub, Anchor::At(at), level)) {
        Ok(ids) => {
            c.graph.sel.set(ids);
            s.set_manage_open(false);
            graph_glue::graph_edited(ui, c);
            let extra = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join("; ")) };
            graph_glue::say(ui, c, format!("Inserted recipe \"{stem}\": {} node(s){extra}", sub.node_count()));
        }
        Err(e) => s.set_error(e.into()),
    }
}

/// Canvas menu > Recipes: inserts the recipe with its anchor at graph point `at` (one undo step, selected).
pub fn insert_recipe_at(ui: &MainWindow, c: &mut Ctx, stem: &str, at: [f32; 2]) {
    insert_recipe_linked(ui, c, stem, at, None, None);
}

/// Add-node search / canvas menu: inserts the recipe at graph point `at` (one undo step, inserted boxes selected).
/// With a dragged connection or a wire to splice into, the first compatible free port of the inserted boxes is
/// wired; when none fits the recipe stays unconnected and the status line says so.
pub fn insert_recipe_linked(ui: &MainWindow, c: &mut Ctx, stem: &str, at: [f32; 2], conn: Option<crate::graph_view::Conn>, splice: Option<rawgraph_core::Edge>) {
    let Some(dir) = dir() else { return graph_glue::say(ui, c, "Recipes are not available".into()) };
    let (sub, notes) = match load_with_notes(&dir, stem) {
        Ok(v) => v,
        Err(e) => return graph_glue::say(ui, c, e),
    };
    let level = c.graph.nav.level();
    match c.app.edit_graph(|g| graph_edit::paste_linked(g, &sub, at, level, conn, splice)) {
        Ok((ids, linked)) => {
            c.graph.wire = None;
            c.graph.sel.set(ids);
            graph_glue::graph_edited(ui, c);
            let extra = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join("; ")) };
            let link_note = if linked { "" } else { "; inserted unconnected: no compatible free port" };
            graph_glue::say(ui, c, format!("Inserted recipe \"{stem}\": {} node(s){extra}{link_note}", sub.node_count()));
        }
        Err(e) => graph_glue::say(ui, c, e),
    }
}

fn remove(ui: &MainWindow, stem: &str) {
    let s = ui.global::<RecipesUi>();
    let Some(dir) = dir() else { return };
    match delete(&dir, stem) {
        Ok(()) => s.set_error("".into()),
        Err(e) => s.set_error(e.into()),
    }
    refresh(ui);
}

fn import_file(ui: &MainWindow) {
    let s = ui.global::<RecipesUi>();
    let Some(dir) = dir() else { return };
    let Some(file) = rfd::FileDialog::new().set_title("Import a recipe or custom node").add_filter("Recipe or custom node", &["json"]).pick_file() else { return };
    let is_node = file.file_name().is_some_and(|n| n.to_string_lossy().ends_with(NODE_EXT));
    match if is_node { import_node(&dir, &file) } else { import(&dir, &file) } {
        Ok(stem) => s.set_error(format!("Imported \"{stem}\"").into()),
        Err(e) => s.set_error(e.into()),
    }
    refresh(ui);
}

/// Wires the dialogs of ui/recipes.slint.
pub fn install(ui: &MainWindow, ctx: Shared) {
    let s = ui.global::<RecipesUi>();
    s.on_save({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |name| {
            let Some(ui) = weak.upgrade() else { return };
            let Ok(mut c) = ctx.try_borrow_mut() else { return };
            save_dispatch(&ui, &mut c, name.as_str());
        }
    });
    s.on_insert_node({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |stem| {
            let Some(ui) = weak.upgrade() else { return };
            let Ok(mut c) = ctx.try_borrow_mut() else { return };
            insert_node(&ui, &mut c, stem.as_str());
        }
    });
    s.on_remove_node({
        let weak = ui.as_weak();
        move |stem| {
            if let Some(ui) = weak.upgrade() {
                remove_node(&ui, stem.as_str());
            }
        }
    });
    s.on_insert({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |stem| {
            let Some(ui) = weak.upgrade() else { return };
            let Ok(mut c) = ctx.try_borrow_mut() else { return };
            insert(&ui, &mut c, stem.as_str());
        }
    });
    s.on_remove({
        let weak = ui.as_weak();
        move |stem| {
            if let Some(ui) = weak.upgrade() {
                remove(&ui, stem.as_str());
            }
        }
    });
    s.on_import_file({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                import_file(&ui);
            }
        }
    });
    s.on_close({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let s = ui.global::<RecipesUi>();
                s.set_save_open(false);
                s.set_manage_open(false);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::{Graph, NodeKind};

    fn sub() -> Subgraph {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Contrast, [250.0, 0.0]);
        g.connect(a, b, 0).unwrap();
        g.extract_subgraph(&[a, b])
    }

    #[test]
    fn recipe_with_a_develop_group_and_exposure_round_trips_through_the_file() {
        let mut g = Graph::new();
        let preset = rawgraph_core::graph::develop_preset().unwrap();
        let grp = g.insert_macro(&preset, [0.0, 0.0]).unwrap();
        g.set_group_color(grp, Some([52, 92, 150])).unwrap();
        let exp = g.add_node(NodeKind::Exposure, [400.0, 0.0]);
        g.node_mut(exp).unwrap().set_param("ev", rawgraph_core::ImageId(0), 0.75);
        g.connect(grp, exp, 0).unwrap();
        let before = g.node(grp).unwrap().group().unwrap().clone();
        assert_eq!((before.members.len(), before.published.len()), (10, 10));

        let sub = graph_edit::copy(&g, &[grp, exp]).unwrap();
        assert_eq!(sub.node_count(), 12, "group box + 10 members + Exposure");
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("recipes");
        let stem = save(&dir, "Look", &sub).unwrap();
        let (loaded, _) = load_with_notes(&dir, &stem).unwrap();

        let mut target = Graph::new();
        let top = graph_edit::paste(&mut target, &loaded, Anchor::At([100.0, 50.0]), None).unwrap();
        assert_eq!(top.len(), 2, "one group box and Exposure at the top level");
        let new_grp = *top.iter().find(|i| target.node(**i).unwrap().kind == NodeKind::Group).unwrap();
        let new_exp = *top.iter().find(|i| target.node(**i).unwrap().kind == NodeKind::Exposure).unwrap();
        let def = target.node(new_grp).unwrap().group().unwrap();
        assert_eq!(def.members.len(), 10);
        assert_eq!(def.published.len(), 10);
        assert_eq!(def.color, Some([52, 92, 150]));
        assert_eq!(def.label, before.label);
        assert_eq!(def.origin, before.origin);
        assert!(def.members.iter().all(|m| target.parent_of(*m) == Some(new_grp)));
        assert_eq!(target.node(new_exp).unwrap().param("ev", rawgraph_core::ImageId(0)), 0.75);
        assert!(target.edges().iter().any(|e| target.parent_of(e.from) == Some(new_grp) && e.to == new_exp), "group -> Exposure wire kept");
        assert_eq!(target.children(None).len(), 2);
    }

    #[test]
    fn recipe_keeps_nested_groups() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Contrast, [250.0, 0.0]);
        g.connect(a, b, 0).unwrap();
        let inner = g.group_nodes(&[a, b], "Inner").unwrap();
        let outer = g.group_nodes(&[inner], "Outer").unwrap();
        let sub = graph_edit::copy(&g, &[outer]).unwrap();
        assert_eq!(sub.node_count(), 4);
        let (back, _) = Subgraph::from_json_with_notes(&sub.to_json()).unwrap();
        let mut t = Graph::new();
        let top = graph_edit::paste(&mut t, &back, Anchor::Offset(0), None).unwrap();
        assert_eq!(top.len(), 1);
        let o = t.node(top[0]).unwrap().group().unwrap();
        assert_eq!((o.label.as_str(), o.members.len()), ("Outer", 1));
        let i = t.node(o.members[0]).unwrap().group().unwrap();
        assert_eq!((i.label.as_str(), i.members.len()), ("Inner", 2));
    }

    #[test]
    fn save_list_load_import_delete_stay_in_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("recipes");
        assert_eq!(save(&dir, "..\\Evil", &sub()).unwrap(), "_Evil");
        assert!(save(&dir, "_evil", &sub()).is_err(), "no overwrite, any case");
        let all = list(&dir);
        assert_eq!((all.len(), all[0].usable, all[0].nodes), (1, true, 2));
        assert_eq!(load_with_notes(&dir, "_Evil").unwrap().0, sub());
        assert!(load_with_notes(&dir, "../x").is_err());
        let copy = tmp.path().join("other");
        let file = recipe_path(&dir, "_Evil");
        assert_eq!(import(&copy, &file).unwrap(), "_Evil");
        delete(&dir, "_Evil").unwrap();
        assert!(delete(&dir, "_Evil").is_err());
    }
}
