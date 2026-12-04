//! Application state of the Slint frontend (UI thread only): the project library, the open
//! project, the selection and the Live Save bookkeeping. No Slint types in here.

use std::path::PathBuf;
use std::time::Instant;

use rawgraph_core::{Graph, ImageId, Mode, NodeId, ParamKind};
use rawgraph_project::library::{Library, ProjectInfo};
use rawgraph_project::Project;

use crate::controls;
use crate::live_save::LiveSave;

/// Same location as the egui app's `DataDirs::library()`: `<root>/projects.sqlite3` where root is
/// `--data-dir` or `%LOCALAPPDATA%\rawgraph` (system temp dir if the variable is missing).
pub fn library_path(data_dir: Option<PathBuf>) -> PathBuf {
    let root = data_dir.unwrap_or_else(|| {
        std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("rawgraph")
    });
    root.join("projects.sqlite3")
}

pub struct ParamRow {
    pub name: &'static str,
    pub label: String,
    pub unit: &'static str,
    pub kind: i32,
    pub value: f32,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub choice: String,
    /// The value as the field shows it (up to three decimals).
    pub text: String,
    /// Choice labels (empty for the other kinds).
    pub choices: Vec<String>,
    pub logarithmic: bool,
    /// Shown value = stored value * `scale` (the Filter radius is stored in per-mille, shown in %).
    /// `value`, `min`, `max` and `default` are already shown values.
    pub scale: f32,
}

/// What the Controls panel shows above the parameters.
pub struct ModeInfo {
    pub shown: bool,
    pub individual: bool,
    pub note: String,
}

pub struct App {
    pub library: Library,
    pub project: Option<Project>,
    pub name: String,
    pub image: Option<ImageId>,
    pub node: Option<NodeId>,
    pub live: LiveSave,
    pub dirty: bool,
    /// Changes with every edit (Live Save quiet-time bookkeeping).
    pub token: u64,
    pub gesture: bool,
    pub status: String,
}

impl App {
    pub fn new(library: Library) -> Self {
        Self { library, project: None, name: String::new(), image: None, node: None, live: LiveSave::default(), dirty: false, token: 0, gesture: false, status: String::new() }
    }

    pub fn list(&self) -> Result<Vec<ProjectInfo>, String> {
        self.library.list().map_err(|e| e.to_string())
    }

    /// Writes pending edits, then opens `id` and restores its remembered image and node.
    pub fn open(&mut self, id: &str, name: &str) -> Result<(), String> {
        self.flush()?;
        let project = self.library.load(id).map_err(|e| e.to_string())?;
        self.image = project.resume_image.filter(|i| project.image(*i).is_some()).or_else(|| project.images().first().map(|e| e.id));
        self.node = project.resume_node.filter(|n| project.graph.node(*n).is_some()).or_else(|| default_node(&project.graph));
        self.name = name.to_owned();
        self.project = Some(project);
        self.dirty = false;
        self.live = LiveSave::default();
        let _ = self.library.set_last_opened(id);
        Ok(())
    }

    pub fn graph(&self) -> Option<&Graph> {
        self.project.as_ref().map(|p| &p.graph)
    }

    /// Selection changes are remembered per project (`resume_*`) without being a graph edit.
    pub fn select(&mut self, image: Option<ImageId>, node: Option<NodeId>) {
        if image.is_some() {
            self.image = image;
        }
        if node.is_some() {
            self.node = node;
        }
        self.touch();
    }

    pub fn touch(&mut self) {
        self.dirty = true;
        self.token += 1;
    }

    /// The Controls rows of the selected node: parameters hidden by the node's state (see
    /// `controls::hidden`) are left out. Values are shown values (`ParamRow::scale` applied).
    pub fn params(&self) -> Vec<ParamRow> {
        let (Some(g), Some(node), Some(image)) = (self.graph(), self.node, self.image) else { return Vec::new() };
        let Some(n) = g.node(node) else { return Vec::new() };
        let kind = n.kind;
        let choice = |name: &str| n.choice(name, image);
        n.param_specs()
            .into_iter()
            .filter(|s| !controls::hidden(kind, s.name, &choice))
            .map(|s| {
                let scale = controls::display_scale(kind, s.name);
                let value = n.param(s.name, image);
                let (row_kind, choice, choices) = match s.kind {
                    ParamKind::Continuous => (0, String::new(), Vec::new()),
                    ParamKind::Choice(labels) => (1, labels.get(value.round().max(0.0) as usize).copied().unwrap_or("").to_owned(), labels.iter().map(|l| (*l).to_owned()).collect()),
                    ParamKind::Toggle => (2, String::new(), Vec::new()),
                };
                let shown = value * scale;
                ParamRow {
                    name: s.name,
                    label: controls::label(kind, s),
                    unit: s.unit,
                    kind: row_kind,
                    value: shown,
                    min: s.min * scale,
                    max: s.max * scale,
                    default: s.default * scale,
                    choice,
                    text: controls::format_value(shown),
                    choices,
                    logarithmic: s.logarithmic && s.min >= 0.0,
                    scale,
                }
            })
            .collect()
    }

    /// All | Individual switch state of the selected node.
    pub fn mode_info(&self) -> ModeInfo {
        let none = ModeInfo { shown: false, individual: false, note: String::new() };
        let (Some(g), Some(node), Some(image)) = (self.graph(), self.node, self.image) else { return none };
        let Some(n) = g.node(node) else { return none };
        let individual = n.mode == Mode::Individual;
        let shown = controls::mode_switch_shown(n.kind, g.parent_of(node).is_some());
        ModeInfo { shown, individual, note: if shown { controls::mode_note(individual, n.has_individual(image), n.individual_count()) } else { String::new() } }
    }

    /// Switches the selected node (and, for a group, everything inside it) between All and
    /// Individual. The core keeps all stored values. `false` when nothing changed.
    pub fn set_individual(&mut self, individual: bool) -> bool {
        let Some(node) = self.node else { return false };
        let mode = if individual { Mode::Individual } else { Mode::All };
        let Some(project) = self.project.as_mut() else { return false };
        if project.graph.node(node).is_none_or(|n| n.mode == mode) {
            return false;
        }
        project.graph.set_group_mode(node, mode);
        self.touch();
        true
    }

    /// Sets row `index` of [`App::params`] from a shown value. Returns the row as stored (after
    /// the node's clamp), so the caller can refresh just that row.
    pub fn set_row(&mut self, index: usize, shown: f32) -> Option<ParamRow> {
        let rows = self.params();
        let row = rows.get(index)?;
        let scale = if row.scale == 0.0 { 1.0 } else { row.scale };
        self.set_param(row.name, shown / scale)?;
        self.params().into_iter().nth(index)
    }

    /// Sets one parameter for the current image (all images in All mode); the node clamps it.
    /// Returns the value actually stored.
    pub fn set_param(&mut self, name: &str, value: f32) -> Option<f32> {
        let (node, image) = (self.node?, self.image?);
        let n = self.project.as_mut()?.graph.node_mut(node)?;
        if !n.set_param(name, image, value) {
            return None;
        }
        let stored = n.param(name, image);
        self.touch();
        Some(stored)
    }

    pub fn node_title(&self) -> String {
        let Some(n) = self.node.and_then(|id| self.graph()?.node(id)) else { return String::new() };
        n.group().map_or_else(|| n.kind.label().to_owned(), |d| d.label.clone())
    }

    /// One library write (a revision), only when something changed. Mirrors the egui app.
    pub fn flush(&mut self) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        let Some(project) = self.project.as_mut() else { return Ok(()) };
        project.resume_node = self.node.filter(|id| project.graph.node(*id).is_some());
        project.resume_image = self.image.filter(|id| project.image(*id).is_some());
        match self.library.save(project, "Edit in Slint") {
            Ok(rev) => {
                self.dirty = false;
                self.live.saved();
                self.status = format!("Saved · r{rev}");
                Ok(())
            }
            Err(e) => {
                self.live.failed(self.token);
                self.status = format!("Save failed: {e}");
                Err(self.status.clone())
            }
        }
    }

    /// Called by a timer: writes when Live Save says it is due.
    pub fn live_step(&mut self) {
        if self.live.due(Instant::now(), self.dirty, self.token, self.gesture) {
            let _ = self.flush();
        }
    }
}

/// The node to show first in a project that never remembered one: the last node before an
/// Export/Output, otherwise any node.
fn default_node(g: &Graph) -> Option<NodeId> {
    let ids = g.children(None);
    ids.iter().rev().copied().find(|id| g.node(*id).is_some_and(|n| !matches!(n.kind, rawgraph_core::NodeKind::Export | rawgraph_core::NodeKind::Output))).or_else(|| ids.first().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(dir: &std::path::Path) -> Library {
        Library::open(&dir.join("projects.sqlite3")).unwrap()
    }

    /// A project with one image of `folder` and the default graph, stored in a fresh library.
    fn seeded(dir: &std::path::Path, folder: &std::path::Path) -> (Library, String) {
        let mut lib = library(dir);
        let mut p = lib.create("Smoke").unwrap();
        p.scan_folder(folder, false, &|_| true, &|_| None);
        // Source -> Exposure -> Output, so there is a node with a slider to edit.
        let ids = p.graph.children(None);
        let (source, output) = (ids[0], ids[1]);
        let exposure = p.graph.add_node(rawgraph_core::NodeKind::Exposure, [150.0, 0.0]);
        p.graph.connect(source, exposure, 0).unwrap();
        p.graph.connect(exposure, output, 0).unwrap();
        lib.save(&mut p, "seed").unwrap();
        (lib, p.uuid().to_owned())
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("rawgraph-slint-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn open_select_edit_and_flush_round_trip_through_the_library() {
        let dir = scratch("roundtrip");
        let photos = dir.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        rawgraph_io::save_srgb8(&photos.join("a.png"), 8, 6, &[128u8; 8 * 6 * 3], 90, true).unwrap();
        let (lib, id) = seeded(&dir, &photos);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        assert!(app.image.is_some(), "an image is selected on open");
        let node = app.node.expect("a node is selected on open");
        assert!(!app.params().is_empty(), "the selected node has controls");
        assert!(!app.dirty, "opening is not an edit");
        // Edit the first continuous parameter.
        let row = app.params().into_iter().find(|p| p.kind == 0 && p.max > p.min).unwrap();
        let target = row.min + (row.max - row.min) * 0.75;
        let stored = app.set_param(row.name, target).unwrap();
        assert!(app.dirty);
        // Live Save: nothing during a drag, written after the quiet time.
        app.gesture = true;
        let t0 = Instant::now();
        assert!(!app.live.due(t0 + crate::live_save::DEBOUNCE * 2, app.dirty, app.token, true));
        app.gesture = false;
        app.flush().unwrap();
        assert!(!app.dirty && app.status.starts_with("Saved"), "{}", app.status);
        // A second app on the same library sees the edit and the selection.
        drop(app);
        let mut again = App::new(library(&dir));
        again.open(&id, "Smoke").unwrap();
        assert_eq!(again.node, Some(node), "selected node is remembered");
        let back = again.params().into_iter().find(|p| p.name == row.name).unwrap().value;
        assert!((back - stored).abs() < 1e-6, "{back} != {stored}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn library_path_uses_the_data_dir() {
        assert_eq!(library_path(Some("/x/y".into())), std::path::PathBuf::from("/x/y/projects.sqlite3"));
    }

    /// Seeds a library for the GUI smoke test: `RAWGRAPH_SEED_DIR` (library folder, local disk)
    /// and `RAWGRAPH_SEED_PHOTOS` (folder with photos). Run with `--ignored`.
    #[test]
    #[ignore]
    fn seed_library_for_gui_smoke() {
        let (Some(dir), Some(photos)) = (std::env::var_os("RAWGRAPH_SEED_DIR"), std::env::var_os("RAWGRAPH_SEED_PHOTOS")) else { return };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (mut lib, id) = seeded(&dir, std::path::Path::new(&photos));
        lib.set_last_opened(&id).unwrap();
        println!("seeded {id}");
    }
}
