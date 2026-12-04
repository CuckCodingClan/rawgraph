//! Application state of the Slint frontend (UI thread only): the project library, the open
//! project, the selection and the Live Save bookkeeping. No Slint types in here.

use std::path::PathBuf;
use std::time::Instant;

use rawgraph_core::{Graph, ImageId, NodeId, ParamKind};
use rawgraph_project::library::{Library, ProjectInfo};
use rawgraph_project::Project;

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

    pub fn params(&self) -> Vec<ParamRow> {
        let (Some(g), Some(node), Some(image)) = (self.graph(), self.node, self.image) else { return Vec::new() };
        let Some(n) = g.node(node) else { return Vec::new() };
        n.param_specs()
            .into_iter()
            .map(|s| {
                let value = n.param(s.name, image);
                let (kind, choice) = match s.kind {
                    ParamKind::Continuous => (0, String::new()),
                    ParamKind::Choice(labels) => (1, labels.get(value.round().max(0.0) as usize).copied().unwrap_or("").to_owned()),
                    ParamKind::Toggle => (2, String::new()),
                };
                ParamRow { name: s.name, label: s.label.to_owned(), unit: s.unit, kind, value, min: s.min, max: s.max, default: s.default, choice }
            })
            .collect()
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
