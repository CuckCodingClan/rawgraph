//! Graph > Save selection as recipe… / Recipes… (port of the egui `recipes.rs` and its prompt / manage window).
//! Storage is exactly the egui one: `<data dir>/recipes/<name>.rawgraph-recipe.json` (a `Subgraph` as JSON), same
//! name rules, never overwritten. The storage functions are a copy of `rawgraph-app/src/recipes.rs` (that crate is
//! the egui binary and cannot be a dependency). Inserting is one undo step at the centre of the graph view.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use rawgraph_core::Subgraph;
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

// ---- Slint glue ----

thread_local! {
    static DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// The data directory (the folder of the project library); recipes live in its `recipes` subfolder like in egui.
pub fn set_root(root: Option<PathBuf>) {
    DIR.with(|d| *d.borrow_mut() = root.map(|r| r.join("recipes")));
}

fn dir() -> Option<PathBuf> {
    DIR.with(|d| d.borrow().clone())
}

fn refresh(ui: &MainWindow) {
    let rows: Vec<RecipeRow> = dir()
        .map(|d| list(&d))
        .unwrap_or_default()
        .into_iter()
        .map(|r| RecipeRow {
            detail: if r.usable { format!("{} node(s)", r.nodes).into() } else { format!("unusable: {}", r.note).into() },
            stem: r.stem.into(),
            usable: r.usable,
        })
        .collect();
    ui.global::<RecipesUi>().set_rows(ModelRc::new(VecModel::from(rows)));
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

fn save_named(ui: &MainWindow, c: &mut Ctx, name: &str) {
    let s = ui.global::<RecipesUi>();
    let Some(dir) = dir() else { return s.set_error("Recipes are not available".into()) };
    let Some(sub) = c.app.graph().and_then(|g| graph_edit::copy(g, c.graph.sel.ids())) else {
        return s.set_error("Select the nodes for the recipe first".into());
    };
    match save(&dir, name, &sub) {
        Ok(stem) => {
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
    let Some(file) = rfd::FileDialog::new().set_title("Import a recipe").add_filter("Recipe", &["json"]).pick_file() else { return };
    match import(&dir, &file) {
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
            save_named(&ui, &mut c, name.as_str());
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
