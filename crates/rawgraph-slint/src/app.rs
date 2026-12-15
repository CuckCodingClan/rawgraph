//! Application state of the Slint frontend (UI thread only): the project library, the open
//! project, the selection and the Live Save bookkeeping. No Slint types in here.

use std::path::PathBuf;
use std::time::Instant;

use std::borrow::Cow;
use std::cell::RefCell;

use rawgraph_core::{Catalog, Edge, Graph, ImageId, Mode, NodeId, NodeKind, ParamKind, QueryMemo};
use rawgraph_project::library::{Library, ProjectInfo};
use rawgraph_project::{ColorLabel, Flag, Project};

use crate::controls;
use crate::gallery::{Command, View};
use crate::live_save::LiveSave;

/// Location of the project library: `<root>/projects.sqlite3` where root is
/// `--data-dir` or `%LOCALAPPDATA%\rawgraph` (system temp dir if the variable is missing).
pub fn library_path(data_dir: Option<PathBuf>) -> PathBuf {
    let root = data_dir.unwrap_or_else(|| {
        std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("rawgraph")
    });
    root.join("projects.sqlite3")
}

/// The thumbnail cache folder: `<data dir>/cache/thumbs`, next to
/// the library file.
pub fn thumbs_dir(library_path: &std::path::Path) -> PathBuf {
    library_path.parent().map(PathBuf::from).unwrap_or_default().join("cache").join("thumbs")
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
    /// Behind a Timelapse node: the value is interpolated between keyframes (not stored for this image).
    pub interpolated: bool,
    /// The row does not control what the images show right now (White Balance As shot in All mode: each
    /// image uses its own camera values). Drawn dimmed; an edit still applies (and makes it active).
    pub inactive: bool,
    /// Why, as a short label suffix ("per image"); empty for active rows.
    pub inactive_text: String,
}

/// What the Temperature and Tint rows of a Develop node show (see [`App::wb_view_of`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WbView {
    /// The stored `wb` choice.
    pub mode: usize,
    pub kelvin: f32,
    pub tint: f32,
    /// As shot in All mode: every image uses its own camera values, the rows show the current image's
    /// (or 6500 K) dimmed.
    pub per_image: bool,
}

/// Label suffix of an inactive White Balance row.
pub const WB_PER_IMAGE: &str = "per image";

impl WbView {
    /// Puts the values in effect into a `temperature` / `tint` row (any other row stays as it is).
    pub fn apply(&self, row: &mut ParamRow) {
        let v = match row.name {
            "temperature" => self.kelvin,
            "tint" => self.tint,
            _ => return,
        };
        row.value = v;
        row.text = controls::format_param(NodeKind::Develop, row.name, v, row.unit);
        row.inactive = self.per_image;
        row.inactive_text = if self.per_image { WB_PER_IMAGE.to_owned() } else { String::new() };
    }
}

/// One Controls row of `n`'s parameter `s` for `image`; `label` replaces the usual line-1 label
/// (group Controls show the published name). Values are shown values.
pub fn param_row(n: &rawgraph_core::Node, s: &'static rawgraph_core::ParamSpec, image: ImageId, label: Option<&str>) -> ParamRow {
    let kind = n.kind;
    let scale = controls::display_scale(kind, s.name);
    let value = n.param(s.name, image);
    let (row_kind, choice, choices) = match s.kind {
        ParamKind::Continuous => (
            if controls::is_angle(kind, s.name) {
                3
            } else if kind == NodeKind::Generator && s.name == "solid_r" {
                4
            } else if controls::uses_jog(kind, s.name) {
                // 5 is the Lift / Gamma / Gain heading; the jog wheel is 6.
                6
            } else {
                0
            },
            String::new(),
            Vec::new(),
        ),
        ParamKind::Choice(labels) => (1, labels.get(value.round().max(0.0) as usize).copied().unwrap_or("").to_owned(), labels.iter().map(|l| (*l).to_owned()).collect()),
        ParamKind::Toggle => (2, String::new(), Vec::new()),
    };
    let shown = value * scale;
    // The Metadata Filter key lists its keys in groups: the row carries the dropdown position.
    if crate::source_controls::key_order::is_key_row(kind, s.name) {
        let labels = crate::source_controls::key_order::dropdown_labels();
        let shown = crate::source_controls::key_order::shown_value(value);
        let choice = labels.get(shown.round().max(0.0) as usize).cloned().unwrap_or_default();
        return ParamRow {
            name: s.name,
            label: label.map_or_else(|| controls::label(kind, s), str::to_owned),
            unit: s.unit,
            kind: 1,
            value: shown,
            min: 0.0,
            max: labels.len().saturating_sub(1) as f32,
            default: crate::source_controls::key_order::shown_value(s.default),
            choice,
            text: controls::format_value_for(shown, s.unit),
            choices: labels,
            logarithmic: false,
            scale: 1.0,
            interpolated: false,
            inactive: false,
            inactive_text: String::new(),
        };
    }
    ParamRow {
        name: s.name,
        label: label.map_or_else(|| controls::label(kind, s), str::to_owned),
        unit: s.unit,
        kind: row_kind,
        value: shown,
        min: s.min * scale,
        max: s.max * scale,
        default: s.default * scale,
        choice,
        text: controls::format_param(kind, s.name, shown, s.unit),
        choices,
        logarithmic: s.logarithmic && s.min >= 0.0,
        scale,
        interpolated: false,
        inactive: false,
        inactive_text: String::new(),
    }
}

/// Heading row of a Lift / Gamma / Gain group (kind 5): `value` is the largest channel value, `min` /
/// `max` / `default` the red / green / blue values (tint swatch), `text` is "1" while the group
/// differs from its defaults (Reset shows). `name` is the group's parameter prefix.
fn wheel_heading(n: &rawgraph_core::Node, image: ImageId, title: &str, prefix: &'static str) -> ParamRow {
    let w = controls::wheel_state(n, image, prefix);
    ParamRow {
        name: prefix,
        label: title.to_owned(),
        unit: "",
        kind: 5,
        value: w.range,
        min: w.rgb[0],
        max: w.rgb[1],
        default: w.rgb[2],
        choice: String::new(),
        text: if w.changed { "1" } else { "0" }.to_owned(),
        choices: Vec::new(),
        logarithmic: false,
        scale: 1.0,
        interpolated: false,
        inactive: false,
        inactive_text: String::new(),
    }
}

/// What the Controls panel shows above the parameters.
pub struct ModeInfo {
    pub shown: bool,
    pub individual: bool,
    pub note: String,
}

/// The Timelapse node that gets an automatic keyframe and the (node, parameter, value) triples to freeze.
type AutoKeyframe = (NodeId, Vec<(NodeId, String, f32)>);

/// What collection queries (the Timelapse sequence, interpolated values) have worked out for one
/// state of the project: valid while `token` and the image count stay as they are.
struct QueryCache {
    token: u64,
    ids: Vec<ImageId>,
    memo: QueryMemo,
}

pub struct App {
    pub library: Library,
    pub project: Option<Project>,
    pub name: String,
    pub image: Option<ImageId>,
    /// Ctrl/Shift selection of gallery images (session only); see `gallery::effective_selection`.
    pub sel: std::collections::BTreeSet<ImageId>,
    pub node: Option<NodeId>,
    pub live: LiveSave,
    pub dirty: bool,
    /// Only the image/node selection changed: stored with `Library::set_resume`, no revision.
    pub resume_dirty: bool,
    /// Changes with every edit (Live Save quiet-time bookkeeping).
    pub token: u64,
    pub gesture: bool,
    pub status: String,
    /// Gallery filter/sort (not saved).
    pub view: View,
    /// Cached collection for the viewer's node, absent while the first query runs.
    pub collection: Option<(NodeId, std::collections::HashSet<ImageId>)>,
    /// Group Controls: open sections and edit mode (not saved).
    pub groups: crate::group_controls::GroupUi,
    /// When and as which revision the last write succeeded (status bar tooltip).
    pub last_save: Option<(Instant, String)>,
    /// Query memo of the open project, dropped with every edit (`token`) and project change.
    queries: RefCell<Option<QueryCache>>,
    /// Set when an edit made the viewed image a keyframe by itself (see [`App::prepare_param_edit`]):
    /// the Timelapse node, taken by the UI timer to refresh the rows, the graph and the status line.
    auto_keyframe: Option<NodeId>,
    /// The saved state the next revision's summary is compared against (History window).
    pub baseline: Option<crate::revisions::Baseline>,
    /// Pin viewer (`viewed_node` of the egui app): the node / image the viewer keeps while the selection
    /// changes; the renderer follows `viewer::publish`ed copies of it (session only).
    pub pin: crate::viewer::Pin,
}

impl App {
    pub fn new(library: Library) -> Self {
        Self { library, project: None, name: String::new(), image: None, sel: Default::default(), node: None, live: LiveSave::default(), dirty: false, resume_dirty: false, token: 0, gesture: false, status: String::new(), view: View::default(), collection: None, groups: Default::default(), last_save: None, queries: RefCell::new(None), baseline: None, auto_keyframe: None, pin: Default::default() }
    }

    /// True while the members of the viewer's node are not known yet (a node was just selected and
    /// the collection worker is still running). `visible()` is empty then; the gallery keeps its rows.
    pub fn members_pending(&self) -> bool {
        self.project.is_some() && self.node.is_some() && !self.collection.as_ref().is_some_and(|(node, _)| Some(*node) == self.node)
    }

    /// Images of the open project that pass the gallery filter, in the gallery's sort order.
    pub fn visible(&self) -> Vec<ImageId> {
        let ids = self.visible_raw();
        self.resorted_by_corrected_time(ids)
    }

    /// Gallery sort by capture date behind a Metadata node that corrects times: the corrected time orders
    /// the list (images without one keep the modified date, then the file name), see #130. Unchanged for
    /// every other sort and when no time is corrected at the viewed node.
    fn resorted_by_corrected_time(&self, ids: Vec<ImageId>) -> Vec<ImageId> {
        use rawgraph_project::SortKey;
        let (Some(p), Some(node)) = (self.project.as_ref(), self.node) else { return ids };
        if self.view.sort_key() != SortKey::CaptureDate || ids.len() < 2 || self.view.similar.is_some() {
            return ids;
        }
        let caps = self.captures_at(Some(node), &ids);
        let corrected = ids.iter().zip(&caps).any(|(id, c)| p.image(*id).is_some_and(|e| e.capture.captured_unix_ms != c.captured_unix_ms));
        if !corrected {
            return ids;
        }
        let mut keyed: Vec<(Option<i64>, String, ImageId)> = ids
            .iter()
            .zip(&caps)
            .map(|(id, c)| {
                let e = p.image(*id);
                (c.captured_unix_ms.or(e.and_then(|e| e.modified_unix_ms)), e.map(|e| e.file_name().to_lowercase()).unwrap_or_default(), *id)
            })
            .collect();
        let descending = self.view.descending;
        keyed.sort_by(|a, b| match (a.0, b.0) {
            (Some(x), Some(y)) => {
                let ord = x.cmp(&y);
                (if descending { ord.reverse() } else { ord }).then_with(|| a.1.cmp(&b.1)).then(a.2.cmp(&b.2))
            }
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.1.cmp(&b.1).then(a.2.cmp(&b.2)),
        });
        keyed.into_iter().map(|k| k.2).collect()
    }

    fn visible_raw(&self) -> Vec<ImageId> {
        let Some(p) = self.project.as_ref() else { return Vec::new() };
        let Some(members) = self.collection.as_ref().filter(|(node, _)| Some(*node) == self.node).map(|(_, members)| members) else { return Vec::new() };
        // With a Source selected, the images left out of it stay listed (dimmed, empty tick box) so they
        // can be taken back in; nodes downstream don't get them (#125).
        if self.source_has_picks() {
            let mut all = members.clone();
            all.extend(self.excluded_ids());
            return self.view.select(p, &all);
        }
        self.view.select(p, members)
    }

    /// The images edits and the keyword panel work on: the Ctrl/Shift selection while the viewed
    /// image is in it, otherwise the viewed image.
    pub fn selection(&self) -> Vec<ImageId> {
        let Some(p) = self.project.as_ref() else { return Vec::new() };
        let mut ids = crate::gallery::effective_selection(self.image, &self.sel);
        ids.retain(|id| p.image(*id).is_some());
        ids
    }

    /// Runs `f` on every selected entry; true (and the project is dirty) when one of them changed.
    fn edit_selection(&mut self, f: impl Fn(&mut rawgraph_project::ImageEntry) -> bool) -> bool {
        let ids = self.selection();
        let Some(p) = self.project.as_mut() else { return false };
        let mut changed = false;
        for id in ids {
            if let Some(e) = p.image_mut(id) {
                changed |= f(e);
            }
        }
        if changed {
            self.touch();
        }
        changed
    }

    /// Sets the rating (0..=5) of the selected images. True when something changed.
    pub fn set_rating(&mut self, rating: u8) -> bool {
        let rating = rating.min(5);
        self.edit_selection(|e| std::mem::replace(&mut e.rating, rating) != rating)
    }

    pub fn set_flag(&mut self, flag: Flag) -> bool {
        self.edit_selection(|e| std::mem::replace(&mut e.flag, flag) != flag)
    }

    /// Sets the label of the selected images, or clears it when every one of them has it already.
    pub fn toggle_label(&mut self, label: ColorLabel) -> bool {
        let target = {
            let Some(p) = self.project.as_ref() else { return false };
            crate::gallery::label_target(self.selection().into_iter().filter_map(|id| p.image(id)).map(|e| e.color_label), label)
        };
        self.edit_selection(|e| std::mem::replace(&mut e.color_label, target) != target)
    }

    pub fn clear_label(&mut self) -> bool {
        self.edit_selection(|e| e.color_label.take().is_some())
    }

    /// Runs an edit on the selected images; true when something changed.
    pub fn apply(&mut self, cmd: Command) -> bool {
        match cmd {
            Command::Rating(r) => self.set_rating(r),
            Command::Flag(f) => self.set_flag(f),
            Command::ToggleLabel(l) => self.toggle_label(l),
            Command::ClearLabel => self.clear_label(),
        }
    }

    /// Removes those of `ids` whose file is missing from the project (catalog entries only, files are
    /// never touched; a present file would come back with the next folder sync) and drops them from
    /// the selection. Returns the removed ones. Not an undo step: the undo history holds the graph,
    /// not the catalog.
    pub fn remove_missing(&mut self, ids: &[ImageId]) -> Vec<ImageId> {
        let Some(p) = self.project.as_mut() else { return Vec::new() };
        let ids: Vec<ImageId> = ids.iter().copied().filter(|id| p.image(*id).is_some_and(|e| e.missing)).collect();
        if ids.is_empty() || p.remove_images(&ids) == 0 {
            return Vec::new();
        }
        self.sel.retain(|id| !ids.contains(id));
        self.touch();
        ids
    }

    /// [`Self::remove_missing`] unless removal is blocked (`blocked`: the refusal text, e.g. an
    /// interrupted rename whose files only look missing). `Err` carries the text to show; nothing is
    /// removed then.
    pub fn remove_missing_checked(&mut self, ids: &[ImageId], blocked: Option<String>) -> Result<Vec<ImageId>, String> {
        if let Some(why) = blocked {
            return Err(why);
        }
        let removed = self.remove_missing(ids);
        if removed.is_empty() {
            return Err("Only images whose file is missing can be removed".to_owned());
        }
        Ok(removed)
    }

    pub fn list(&self) -> Result<Vec<ProjectInfo>, String> {
        self.library.list().map_err(|e| e.to_string())
    }

    /// Writes pending edits, then opens `id` and restores its remembered image and node.
    pub fn open(&mut self, id: &str, name: &str) -> Result<(), String> {
        // A failing resume-only write (the selection) must not block the switch; a real edit must.
        if self.dirty {
            self.flush()?;
        } else if let Err(e) = self.flush_resume() {
            eprintln!("selection not stored: {e}");
            // The message belongs to the project being left.
            self.status.clear();
        }
        let project = self.library.load(id).map_err(|e| e.to_string())?;
        self.image = project.resume_image.filter(|i| project.image(*i).is_some()).or_else(|| project.images().first().map(|e| e.id));
        self.node = project.resume_node.filter(|n| project.graph.node(*n).is_some()).or_else(|| default_node(&project.graph));
        self.name = name.to_owned();
        self.collection = None;
        self.sel.clear();
        *self.queries.get_mut() = None;
        self.baseline = Some(crate::revisions::Baseline::of(&project));
        self.project = Some(project);
        // The pin names a node and an image of the old project.
        self.pin = Default::default();
        crate::viewer::publish(self.pin);
        self.dirty = false;
        self.resume_dirty = false;
        self.live = LiveSave::default();
        let _ = self.library.set_last_opened(id);
        Ok(())
    }

    pub fn graph(&self) -> Option<&Graph> {
        self.project.as_ref().map(|p| &p.graph)
    }

    /// Selection changes are remembered per project (`resume_*`) without being a graph edit:
    /// no revision, no history entry.
    pub fn select(&mut self, image: Option<ImageId>, node: Option<NodeId>) {
        let before = (self.image, self.node);
        if image.is_some() {
            self.image = image;
        }
        if node.is_some() {
            self.node = node;
        }
        if before != (self.image, self.node) {
            self.resume_dirty = true;
            self.token += 1;
        }
    }

    /// Sets the image selection exactly (also to none) without an edit: resume only.
    pub fn select_image(&mut self, image: Option<ImageId>) {
        if self.image != image {
            self.image = image;
            self.resume_dirty = true;
            self.token += 1;
        }
    }

    pub fn touch(&mut self) {
        self.dirty = true;
        self.token += 1;
    }

    // ---- graph edits (node graph canvas). Each returns whether the graph changed; the caller
    // refreshes the canvas and, for wiring/removal, the viewer.

    /// Moves a node box without marking the project dirty (a drag calls `touch` once on release).
    pub fn set_node_pos(&mut self, id: NodeId, pos: [f32; 2]) {
        if let Some(n) = self.project.as_mut().and_then(|p| p.graph.node_mut(id)) {
            n.pos = pos;
        }
    }

    /// Connects an output to an input. Invalid connections (type, cycle, unknown port) leave the
    /// graph unchanged and return the reason.
    pub fn connect(&mut self, from: NodeId, from_port: usize, to: NodeId, to_port: usize) -> Result<(), String> {
        let graph = &mut self.project.as_mut().ok_or("No project open")?.graph;
        let mut trial = graph.clone();
        trial.connect_ports(from, from_port, to, to_port).map_err(|e| format!("Cannot connect: {e}"))?;
        if trial == *graph {
            return Ok(());
        }
        *graph = trial;
        self.touch();
        Ok(())
    }

    pub fn disconnect(&mut self, edge: Edge) -> bool {
        let done = self.project.as_mut().is_some_and(|p| p.graph.disconnect_edge(edge));
        if done {
            self.touch();
        }
        done
    }

    /// Removes a node (a group takes its inside with it). Source and Output can be deleted like any
    /// other node. When the selected node goes, another one is selected.
    pub fn delete_node(&mut self, id: NodeId) -> bool {
        let Some(p) = self.project.as_mut().filter(|p| p.graph.node(id).is_some()) else { return false };
        p.graph.remove_node(id);
        if self.node == Some(id) || self.node.is_some_and(|n| p.graph.node(n).is_none()) {
            self.node = default_node(&p.graph);
        }
        self.touch();
        true
    }

    /// Removes nodes and closes the chains behind them (`graph_edit::delete_keep_chain`); one edit.
    /// When the selected node goes, another one is selected.
    pub fn delete_nodes_keep_chain(&mut self, ids: &[NodeId]) -> Result<(), String> {
        self.edit_graph(|g| crate::graph_edit::delete_keep_chain(g, ids))?;
        if let Some(p) = self.project.as_ref() {
            if self.node.is_some_and(|n| p.graph.node(n).is_none()) {
                self.node = default_node(&p.graph);
            }
        }
        Ok(())
    }

    /// Runs a graph edit that rolls itself back on `Err` (see `graph_edit.rs`). An `Ok` marks the
    /// project dirty.
    pub fn edit_graph<R>(&mut self, f: impl FnOnce(&mut Graph) -> Result<R, String>) -> Result<R, String> {
        let p = self.project.as_mut().ok_or("No project open")?;
        let r = f(&mut p.graph)?;
        self.touch();
        Ok(r)
    }

    /// Puts a graph from the undo history in place of the live one; the selected node falls back
    /// to a default one when it no longer exists.
    pub fn replace_graph(&mut self, graph: Graph) {
        let Some(p) = self.project.as_mut() else { return };
        p.graph = graph;
        if self.node.is_none_or(|n| p.graph.node(n).is_none()) {
            self.node = default_node(&p.graph);
        }
        self.touch();
    }

    /// Ctrl+D: a group is bypassed through the nodes inside it.
    pub fn toggle_bypass(&mut self, id: NodeId) -> bool {
        let Some(p) = self.project.as_mut().filter(|p| p.graph.node(id).is_some()) else { return false };
        let now = p.graph.is_bypassed(id);
        p.graph.set_bypassed(id, !now);
        self.touch();
        true
    }

    /// Adds a node at a graph position and selects it. A new Source has no folder chosen yet
    /// (the user picks it in the Source Controls).
    pub fn add_node(&mut self, kind: NodeKind, pos: [f32; 2]) -> Option<NodeId> {
        // A new Lens Correction node starts in Profile (lensfun) mode when the current file is not a DNG.
        let lens_mode = (kind == NodeKind::LensManual).then(|| {
            let path = self.image.and_then(|i| self.project.as_ref()?.image(i)).map(|e| e.path.clone());
            rawgraph_core::default_lens_mode(path.as_deref())
        });
        let id = self.project.as_mut()?.graph.add_node(kind, pos);
        if let Some(mode) = lens_mode.filter(|m| *m != 0) {
            if let Some(n) = self.project.as_mut()?.graph.node_mut(id) {
                n.set_param("mode", ImageId(0), mode as f32);
            }
        }
        self.node = Some(id);
        self.touch();
        Some(id)
    }

    /// The Controls rows of the selected node: parameters hidden by the node's state (see
    /// `controls::hidden`) are left out. Values are shown values (`ParamRow::scale` applied).
    pub fn params(&self) -> Vec<ParamRow> {
        let (Some(g), Some(node)) = (self.graph(), self.node) else { return Vec::new() };
        let Some(stored) = g.node(node) else { return Vec::new() };
        let valid = self.controls_image(node);
        let image = valid.unwrap_or(ImageId(0));
        let mut all = stored.clone();
        all.mode = Mode::All;
        let n = if valid.is_some() { stored } else { &all };
        let kind = n.kind;
        // Behind a Timelapse node an image without its own value shows the interpolated one; every
        // read below (hidden rows, wheel headings, the rows themselves) uses what is shown.
        let resolved = valid.and_then(|image| self.resolved(g, node, image));
        let shown = resolved.as_ref().unwrap_or(n);
        let choice = |name: &str| shown.choice(name, image);
        // White Balance: the Temperature and Tint rows always show what is in effect (#151): a preset's
        // values, Custom's own, the camera's as shot (dimmed "per image" in All mode).
        let wb = if kind == NodeKind::Develop { self.wb_view_of(node) } else { None };
        let mut rows = Vec::new();
        let mut wheel = None;
        for s in n.param_specs().into_iter().filter(|s| !controls::hidden(kind, s.name, &choice) && !controls::section_param(kind, s.name)) {
            if kind == NodeKind::Develop {
                let relative = shown.toggle("wb_relative", image);
                if (relative && matches!(s.name, "temperature" | "tint")) || (!relative && matches!(s.name, "shift_temp" | "shift_tint")) { continue; }
            }
            // Lift / Gamma / Gain: a heading (tint swatch, Reset) in front of each group.
            if kind == NodeKind::ColorWheels {
                if let Some((title, prefix)) = controls::wheel_of(s.name).filter(|(_, p)| wheel != Some(*p)) {
                    wheel = Some(prefix);
                    rows.push(wheel_heading(shown, image, title, prefix));
                }
            }
            let mut row = param_row(shown, s, image, None);
            if let Some(view) = &wb {
                view.apply(&mut row);
            }
            row.interpolated = resolved.is_some() && (shown.param(s.name, image) - n.param(s.name, image)).abs() > 1e-6;
            rows.push(row);
        }
        rows
    }

    /// Runs `f` with a catalog of the open project whose query memo is kept between calls until the
    /// next edit or project change (several reads per slider tick share one sequence / curve build).
    /// `None` without a project. `f` must not call `with_catalog` again (a nested call starts fresh).
    pub fn with_catalog<R>(&self, f: impl FnOnce(&Catalog) -> R) -> Option<R> {
        let p = self.project.as_ref()?;
        let capture = |id: ImageId| p.image(id).map(|e| e.lookup_capture());
        let Ok(mut slot) = self.queries.try_borrow_mut() else {
            let ids: Vec<ImageId> = p.images().iter().map(|e| e.id).collect();
            return Some(f(&Catalog { images: &ids, capture: &capture, memo: None }));
        };
        let count = p.images().len();
        if slot.as_ref().is_none_or(|q| q.token != self.token || q.ids.len() != count) {
            *slot = Some(QueryCache { token: self.token, ids: p.images().iter().map(|e| e.id).collect(), memo: QueryMemo::default() });
        }
        let q = slot.as_ref()?;
        Some(f(&Catalog { images: &q.ids, capture: &capture, memo: Some(&q.memo) }))
    }

    /// The capture info of `image` as seen at the output of `node`: the project's record with the capture
    /// time corrected by every Metadata node on the way (#130). The plain record without such a node.
    pub fn capture_at(&self, node: Option<NodeId>, image: ImageId) -> Option<rawgraph_core::CaptureInfo> {
        let own = self.project.as_ref()?.image(image).map(|e| e.capture.clone());
        let (Some(g), Some(node)) = (self.graph(), node) else { return own };
        self.with_catalog(|c| g.cap_at(c, node, image)).flatten().or(own)
    }

    /// The capture time (camera-local Unix ms) of `image` as seen at the output of `node`.
    pub fn capture_time_at(&self, node: Option<NodeId>, image: ImageId) -> Option<i64> {
        self.capture_at(node, image).and_then(|c| c.captured_unix_ms)
    }

    /// The capture info of every id of `ids` as seen at the output of `node` (index-aligned; an unknown
    /// id gets the default record). One catalog query for the whole list.
    pub fn captures_at(&self, node: Option<NodeId>, ids: &[ImageId]) -> Vec<rawgraph_core::CaptureInfo> {
        let Some(p) = self.project.as_ref() else { return Vec::new() };
        let own = |id: &ImageId| p.image(*id).map(|e| e.capture.clone()).unwrap_or_default();
        let (Some(g), Some(node)) = (self.graph(), node) else { return ids.iter().map(own).collect() };
        self.with_catalog(|c| ids.iter().map(|id| g.cap_at(c, node, *id).unwrap_or_else(|| own(id))).collect()).unwrap_or_default()
    }

    /// The images of a Timelapse node in capture order (empty for any other node).
    pub fn timelapse_sequence(&self, node: NodeId) -> Vec<ImageId> {
        let Some(g) = self.graph() else { return Vec::new() };
        self.with_catalog(|c| g.timelapse_sequence(node, c)).unwrap_or_default()
    }

    /// Selected image only when it belongs to this node's output collection.
    pub fn controls_image(&self, node: NodeId) -> Option<ImageId> {
        let image = self.image?;
        let g = self.graph()?;
        self.with_catalog(|c| g.contains_in(node, image, c)).filter(|present| *present).map(|_| image)
    }

    /// Display the selected image's effective values, or the shared values when it is unavailable.
    pub fn controls_node(&self, id: NodeId) -> Option<(Cow<'_, rawgraph_core::Node>, ImageId)> {
        if let Some(image) = self.controls_image(id) {
            return Some((self.shown_node(id, image)?, image));
        }
        let mut node = self.graph()?.node(id)?.clone();
        node.mode = Mode::All;
        Some((Cow::Owned(node), ImageId(0)))
    }

    /// The node as the evaluator sees it for `image`: borrowed, or (Individual mode behind a Timelapse
    /// node with keyframes) a copy carrying the interpolated values. Every read of a parameter for
    /// display must use this node, not the stored one.
    pub fn shown_node(&self, id: NodeId, image: ImageId) -> Option<Cow<'_, rawgraph_core::Node>> {
        let g = self.graph()?;
        self.with_catalog(|c| g.resolved_node(id, image, c)).flatten()
    }

    /// The node with the values interpolated for `image`; `None` when nothing is interpolated.
    fn resolved(&self, g: &Graph, node: NodeId, image: ImageId) -> Option<rawgraph_core::Node> {
        match self.with_catalog(|c| g.resolved_node(node, image, c))?? {
            Cow::Owned(n) => Some(n),
            Cow::Borrowed(_) => None,
        }
    }

    /// All | Individual switch state of the selected node.
    pub fn mode_info(&self) -> ModeInfo {
        let none = ModeInfo { shown: false, individual: false, note: String::new() };
        let (Some(g), Some(node)) = (self.graph(), self.node) else { return none };
        let Some(n) = g.node(node) else { return none };
        let shown = controls::mode_switch_shown(n.kind, g.parent_of(node).is_some());
        let Some(image) = self.controls_image(node) else {
            return ModeInfo { shown, individual: false, note: if shown { "Select an image of this node to edit it individually. Changes apply to All.".to_owned() } else { String::new() } };
        };
        let individual = n.mode == Mode::Individual;
        ModeInfo { shown, individual, note: if shown { controls::mode_note(individual, n.has_individual(image), n.individual_count()) } else { String::new() } }
    }

    /// Switches the selected node (and, for a group, everything inside it) between All and
    /// Individual. The core keeps all stored values. `false` when nothing changed.
    pub fn set_individual(&mut self, individual: bool) -> bool {
        let Some(node) = self.node else { return false };
        if individual && self.controls_image(node).is_none() {
            return false;
        }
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
    /// `None` when nothing was stored; `Some(None)` when it was stored but the (possibly rebuilt)
    /// list no longer has row `index`.
    pub fn set_row(&mut self, index: usize, shown: f32) -> Option<Option<ParamRow>> {
        let rows = self.params();
        let row = rows.get(index)?;
        let scale = if row.scale == 0.0 { 1.0 } else { row.scale };
        // The Metadata Filter key row carries the dropdown position (groups with headers): store the key's index.
        let key_row = self.node.and_then(|n| self.graph()?.node(n)).is_some_and(|n| crate::source_controls::key_order::is_key_row(n.kind, row.name));
        if key_row {
            let stored = crate::source_controls::key_order::stored_value(shown)?;
            self.set_param(row.name, stored)?;
            return Some(self.params().into_iter().nth(index));
        }
        match self.wb_state().filter(|_| self.wb_node() == self.node && matches!(row.name, "temperature" | "tint")) {
            // White Balance outside Custom: the shown values become the node's own, the mode becomes
            // Custom, then the edit applies (one undo step).
            Some((mode, target)) => self.set_params(&controls::wb_slider_edit(mode, target, row.name, shown / scale))?,
            None => vec![self.set_param(row.name, shown / scale)?],
        };
        Some(self.params().into_iter().nth(index))
    }

    /// (mode, (kelvin, tint) the sliders show) of the White Balance target node (see [`App::wb_node`]);
    /// also without a current image (a preset's values, Custom's stored ones, 6500 K for As shot).
    pub fn wb_state(&self) -> Option<(usize, (f32, f32))> {
        self.wb_view_of(self.wb_node()?).map(|v| (v.mode, (v.kelvin, v.tint)))
    }

    /// What the Temperature and Tint rows of the Develop node `node` show (#151): the values in effect
    /// for the node's current image (Timelapse interpolation included), or the shared ones without
    /// one. As shot shows the current image's camera values; in All mode (or without an image of the
    /// node) they differ per image, so the rows are marked inactive.
    pub fn wb_view_of(&self, node: NodeId) -> Option<WbView> {
        let g = self.graph()?;
        let stored = g.node(node).filter(|n| n.kind == NodeKind::Develop)?;
        let valid = self.controls_image(node);
        let n: Cow<'_, rawgraph_core::Node> = match valid {
            Some(image) => self.resolved(g, node, image).map_or(Cow::Borrowed(stored), Cow::Owned),
            None => {
                let mut c = stored.clone();
                c.mode = Mode::All;
                Cow::Owned(c)
            }
        };
        let image = valid.unwrap_or(ImageId(0));
        // As shot reads the camera values of the image on screen, even when it is not one of the node's.
        let capture = valid.or(self.image).and_then(|i| self.project.as_ref()?.image(i)).map(|e| e.capture.clone());
        let mode = n.choice("wb", image);
        let (kelvin, tint) = rawgraph_core::wb_target(&n, image, capture.as_ref());
        let individual = valid.is_some() && stored.mode == Mode::Individual;
        Some(WbView { mode, kelvin, tint, per_image: mode == 0 && !individual })
    }

    /// Sets parameters of the White Balance target node in one edit (one undo step). Same image
    /// logic as a group row (`set_params_for`: Individual mode, Timelapse keyframe); without a valid
    /// image the shared (All) values of the target node.
    pub fn set_wb_params(&mut self, items: &[(&str, f32)]) -> Option<Vec<f32>> {
        let node = self.wb_node()?;
        match self.controls_image(node) {
            Some(image) => self.set_params_for(node, image, items),
            None => self.set_shared_params(node, items),
        }
    }

    /// A click on a mode of the White Balance icon row (`mode` is the stored `wb` choice). One edit, one
    /// undo step; Custom starts from the values shown before. `false` when nothing changed.
    pub fn pick_wb_mode(&mut self, picked: usize) -> bool {
        let Some((mode, shown)) = self.wb_state() else { return false };
        let Some(items) = controls::wb_mode_pick(mode, shown, picked) else { return false };
        self.set_wb_params(&items).is_some()
    }

    /// Sets one parameter for the current image (all images in All mode); the node clamps it.
    /// Returns the value actually stored.
    pub fn set_param(&mut self, name: &str, value: f32) -> Option<f32> {
        let stored = self.set_params(&[(name, value)])?;
        stored.first().copied()
    }

    /// Sets several parameters of the selected node for the current image in one edit (one undo step).
    /// Editing an interpolated value behind a Timelapse node (Individual mode, image between
    /// keyframes) first makes the image a keyframe whose values are the ones shown, so the change
    /// bends the curve instead of leaving a one-frame outlier. Returns the stored values.
    pub fn set_params(&mut self, items: &[(&str, f32)]) -> Option<Vec<f32>> {
        let node = self.node?;
        if let Some(image) = self.controls_image(node) {
            return self.set_params_for(node, image, items);
        }
        self.set_shared_params(node, items)
    }

    /// Writes the shared (All) values of `node` in one edit, whatever its mode.
    fn set_shared_params(&mut self, node: NodeId, items: &[(&str, f32)]) -> Option<Vec<f32>> {
        let n = self.project.as_mut()?.graph.node_mut(node)?;
        let mode = n.mode;
        n.mode = Mode::All;
        let mut stored = Vec::with_capacity(items.len());
        let mut any = false;
        for (name, value) in items {
            any |= n.set_param(name, ImageId(0), *value);
            stored.push(n.param(name, ImageId(0)));
        }
        n.mode = mode;
        if !any { return None; }
        self.touch();
        Some(stored)
    }

    /// [`App::set_params`] for an explicit node and image (a drag that started on them).
    pub fn set_params_for(&mut self, node: NodeId, image: ImageId, items: &[(&str, f32)]) -> Option<Vec<f32>> {
        self.graph()?.node(node)?;
        // Only when one of the names is a parameter of the node: an edit that stores nothing sets no keyframe.
        let known = self.graph()?.node(node)?.param_specs().iter().any(|s| items.iter().any(|(n, _)| *n == s.name));
        let keyed = known && self.prepare_param_edit(node, image);
        let n = self.project.as_mut()?.graph.node_mut(node)?;
        let mut stored = Vec::with_capacity(items.len());
        let mut any = false;
        for (name, value) in items {
            any |= n.set_param(name, image, *value);
            stored.push(n.param(name, image));
        }
        if !any && !keyed {
            return None;
        }
        self.touch();
        any.then_some(stored)
    }

    /// Call before writing a parameter (or layer setting) of `node` for `image` by any path. On an
    /// interpolated image behind a Timelapse node it makes the image a keyframe of that node and
    /// freezes the values shown there (of every node behind the same Timelapse node) as the image's
    /// own, so the edit bends the curve instead of leaving a one-frame outlier. True when it did; the
    /// caller then stores its edit and calls `touch` (one undo step together).
    pub fn prepare_param_edit(&mut self, node: NodeId, image: ImageId) -> bool {
        let Some((timelapse, frozen)) = self.auto_keyframe_plan(node, image) else { return false };
        let Some(g) = self.project.as_mut().map(|p| &mut p.graph) else { return false };
        let Some(mut d) = g.timelapse_data(timelapse).cloned() else { return false };
        d.keyframes.push(image);
        // The core may refuse (keyframe limit): then nothing is frozen either.
        if !g.set_timelapse_data(timelapse, d) || !g.timelapse_data(timelapse).is_some_and(|d| d.keyframes.contains(&image)) {
            return false;
        }
        for (id, name, v) in frozen {
            if let Some(n) = g.node_mut(id) {
                n.set_param(&name, image, v);
            }
        }
        self.auto_keyframe = Some(timelapse);
        self.status = "This image is now a keyframe: its shown values became its own".to_owned();
        true
    }

    /// The Timelapse node an edit just made a keyframe for (once).
    pub fn take_auto_keyframe(&mut self) -> Option<NodeId> {
        self.auto_keyframe.take()
    }

    /// Before the keyframe `image` of `timelapse` is removed: drops the image's own parameter values on
    /// the nodes behind that Timelapse node (they were the keyframe's values; left alone they would be
    /// a one-frame outlier). Own edit data (strokes, curves, ...) stays. True when something was dropped.
    pub fn clear_keyframe_values(&mut self, timelapse: NodeId, image: ImageId) -> bool {
        let Some(g) = self.graph() else { return false };
        let behind: Vec<NodeId> = g.nodes().filter(|n| n.id != timelapse && n.mode == Mode::Individual && timelapse_upstream(g, n.id) == Some(timelapse)).map(|n| n.id).collect();
        let Some(g) = self.project.as_mut().map(|p| &mut p.graph) else { return false };
        let mut any = false;
        for id in behind {
            let Some(n) = g.node_mut(id) else { continue };
            if !n.has_individual(image) {
                continue;
            }
            let data = n.has_individual_data(image).then(|| n.data(image).cloned()).flatten();
            n.clear_individual(image);
            if data.is_some() {
                n.set_data(image, data);
            }
            any = true;
        }
        any
    }

    /// When editing `node` for `image` would leave a one-frame outlier: the Timelapse node that gets
    /// the keyframe and the shown values of every node behind it, to freeze as the image's own.
    fn auto_keyframe_plan(&self, node: NodeId, image: ImageId) -> Option<AutoKeyframe> {
        let g = self.graph()?;
        let n = g.node(node)?;
        if n.mode != Mode::Individual || n.individual_count() == 0 {
            return None;
        }
        let shown = self.shown_node(node, image)?;
        if !matches!(shown, Cow::Owned(_)) {
            return None;
        }
        let timelapse = timelapse_upstream(g, node)?;
        let data = g.timelapse_data(timelapse)?;
        if data.keyframes.is_empty() || data.keyframes.contains(&image) || !self.timelapse_sequence(timelapse).contains(&image) {
            return None;
        }
        Some((timelapse, self.freeze_plan(timelapse, image)))
    }

    /// The values shown for `image` that differ from what is stored, on every node `timelapse`
    /// interpolates (one behind another Timelapse node keeps its own curve).
    fn freeze_plan(&self, timelapse: NodeId, image: ImageId) -> Vec<(NodeId, String, f32)> {
        let Some(g) = self.graph() else { return Vec::new() };
        let mut frozen = Vec::new();
        for other in g.nodes().filter(|o| timelapse_upstream(g, o.id) == Some(timelapse)) {
            let Some(Cow::Owned(r)) = self.shown_node(other.id, image) else { continue };
            for spec in other.param_specs() {
                let v = r.param(spec.name, image);
                if (v - other.param(spec.name, image)).abs() > 1e-6 {
                    frozen.push((other.id, spec.name.to_owned(), v));
                }
            }
        }
        frozen
    }

    /// Before `image` becomes a keyframe of `timelapse` by hand (K): stores the values shown there as
    /// the image's own, so the picture does not jump to the All values. Call before adding the key.
    pub fn freeze_for_keyframe(&mut self, timelapse: NodeId, image: ImageId) {
        let frozen = self.freeze_plan(timelapse, image);
        let Some(g) = self.project.as_mut().map(|p| &mut p.graph) else { return };
        for (id, name, v) in frozen {
            if let Some(n) = g.node_mut(id) {
                n.set_param(&name, image, v);
            }
        }
    }

    pub fn node_title(&self) -> String {
        let Some(n) = self.node.and_then(|id| self.graph()?.node(id)) else { return String::new() };
        n.display_name().to_owned()
    }

    /// One library write (a revision), only when something changed. A changed selection alone is
    /// stored without a revision (`Library::set_resume`).
    pub fn flush(&mut self) -> Result<(), String> {
        if !self.dirty {
            return self.flush_resume();
        }
        let Some(project) = self.project.as_mut() else { return Ok(()) };
        project.resume_node = self.node.filter(|id| project.graph.node(*id).is_some());
        project.resume_image = self.image.filter(|id| project.image(*id).is_some());
        let summary = self.baseline.as_ref().map_or_else(|| "Edit in Slint".to_owned(), |b| b.summarize(project));
        match self.library.save(project, &summary) {
            Ok(rev) => {
                self.baseline = Some(crate::revisions::Baseline::of(project));
                self.dirty = false;
                self.resume_dirty = false;
                self.live.saved();
                self.status = format!("Saved · r{rev}");
                self.last_save = Some((Instant::now(), format!("r{rev}")));
                Ok(())
            }
            Err(e) => {
                self.live.failed(self.token);
                self.status = format!("Save failed: {e}");
                Err(self.status.clone())
            }
        }
    }

    fn flush_resume(&mut self) -> Result<(), String> {
        if !self.resume_dirty {
            return Ok(());
        }
        let Some(project) = self.project.as_mut() else { self.resume_dirty = false; return Ok(()) };
        let node = self.node.filter(|id| project.graph.node(*id).is_some());
        let image = self.image.filter(|id| project.image(*id).is_some());
        match self.library.set_resume(project.uuid(), node, image) {
            Ok(()) => {
                project.resume_node = node;
                project.resume_image = image;
                self.resume_dirty = false;
                self.live.saved();
                Ok(())
            }
            Err(e) => {
                self.live.failed(self.token);
                self.status = format!("Cannot remember the selection: {e}");
                Err(self.status.clone())
            }
        }
    }

    /// Called by a timer: writes when Live Save says it is due.
    pub fn live_step(&mut self) {
        if self.live.due(Instant::now(), self.dirty || self.resume_dirty, self.token, self.gesture) {
            let _ = self.flush();
        }
    }
}

/// The nearest Timelapse node upstream of `node` that is not bypassed (same search as the core's
/// interpolation: breadth first, lowest node id first). Keep in step with
/// `rawgraph_core::graph::timelapse` (private there); `pub(crate)` for the Timelapse card.
pub(crate) fn timelapse_upstream(g: &Graph, node: NodeId) -> Option<NodeId> {
    let mut seen = std::collections::BTreeSet::from([node]);
    let mut queue = std::collections::VecDeque::from([node]);
    while let Some(cur) = queue.pop_front() {
        let mut next: Vec<NodeId> = g.edges().iter().filter(|e| e.to == cur).map(|e| e.from).collect();
        next.sort();
        for up in next {
            if !seen.insert(up) {
                continue;
            }
            if g.node(up).is_some_and(|n| n.kind == NodeKind::Timelapse && !n.is_bypassed()) {
                return Some(up);
            }
            queue.push_back(up);
        }
    }
    None
}

/// The node to show first in a project that never remembered one: the last node before an
/// Export/Output, otherwise any node.
fn default_node(g: &Graph) -> Option<NodeId> {
    let ids = g.children(None);
    ids.iter().rev().copied().find(|id| g.node(*id).is_some_and(|n| !matches!(n.kind, rawgraph_core::NodeKind::Export | rawgraph_core::NodeKind::Output | rawgraph_core::NodeKind::VirtualWebcam))).or_else(|| ids.first().copied())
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
        // Spaced for the 196-unit node width: Source at 0, Exposure, Output.
        let exposure = p.graph.add_node(rawgraph_core::NodeKind::Exposure, [260.0, 0.0]);
        if let Some(n) = p.graph.node_mut(output) {
            n.pos = [520.0, 0.0];
        }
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
    fn select_image_is_not_an_edit() {
        let dir = scratch("selimg");
        let photos = dir.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        rawgraph_io::save_srgb8(&photos.join("a.png"), 8, 6, &[128u8; 8 * 6 * 3], 90, true).unwrap();
        let (lib, id) = seeded(&dir, &photos);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        app.select_image(None);
        assert!(app.image.is_none());
        assert!(app.resume_dirty && !app.dirty, "a selection change is resume-only, not a revision");
        let _ = std::fs::remove_dir_all(&dir);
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
    fn setting_source_folder_does_not_scan_on_the_calling_thread() {
        let dir = scratch("source-async");
        let photos = dir.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("new.jpg"), b"not an image").unwrap();
        let (lib, id) = seeded(&dir, &photos);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        let source = app.graph().unwrap().nodes().find(|n| n.kind == NodeKind::Source).unwrap().id;
        let before = app.project.as_ref().unwrap().images().len();
        assert!(app.set_source_folder_for(source, Some(other.to_string_lossy().into_owned())));
        assert_eq!(app.project.as_ref().unwrap().images().len(), before);
        assert_eq!(crate::source_controls::folder_of(app.graph().unwrap().node(source).unwrap()).0.as_deref(), other.to_str());
        assert!(app.dirty);
    }

    #[test]
    fn selecting_exposure_with_an_image_produces_slider_rows() {
        let dir = scratch("exposure-selection-rows");
        let (lib, id) = three_photos(&dir);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        let image = app.image.expect("seeded project has a selected image");
        let exposure = app.graph().unwrap().nodes().find(|n| n.kind == NodeKind::Exposure).unwrap().id;
        let source = app.graph().unwrap().nodes().find(|n| n.kind == NodeKind::Source).unwrap().id;
        app.select(None, Some(source));
        app.select(None, Some(exposure));
        assert_eq!(app.image, Some(image), "node selection keeps the image");
        assert!(app.params().iter().any(|row| row.name == "ev" && row.kind == 0), "Exposure must provide its slider row");
    }

    #[test]
    fn source_without_image_shows_and_edits_shared_controls() {
        let dir = scratch("source-no-image-controls");
        let (lib, id) = three_photos(&dir);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        let source = app.graph().unwrap().nodes().find(|n| n.kind == NodeKind::Source).unwrap().id;
        app.node = Some(source);
        app.image = None;
        assert!(app.source_view().is_some());
        let source = app.graph().unwrap().node(app.node.unwrap()).unwrap();
        let old = crate::source_controls::folder_of_recursive(source);
        assert!(app.set_param("subfolders", if old { 0.0 } else { 1.0 }).is_some());
        let source = app.graph().unwrap().node(app.node.unwrap()).unwrap();
        assert_ne!(crate::source_controls::folder_of_recursive(source), old);
    }

    #[test]
    fn missing_images_are_counted_per_source_and_removed_only_from_that_source() {
        let dir = scratch("source-missing");
        let photos = dir.join("photos");
        let (a, sub, b) = (photos.join("A"), photos.join("A").join("sub"), photos.join("B"));
        for d in [&sub, &b] {
            std::fs::create_dir_all(d).unwrap();
        }
        let png = |p: std::path::PathBuf| rawgraph_io::save_srgb8(&p, 8, 6, &[128u8; 8 * 6 * 3], 90, true).unwrap();
        for f in [a.join("a1.png"), a.join("a2.png"), sub.join("s1.png"), b.join("b1.png"), b.join("b2.png")] {
            png(f);
        }
        let (lib, id) = seeded(&dir, &a);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        {
            let p = app.project.as_mut().unwrap();
            p.scan_folder(&sub, false, &|_| true, &|_| None);
            p.scan_folder(&b, false, &|_| true, &|_| None);
        }
        let src_a = app.graph().unwrap().nodes().find(|n| n.kind == NodeKind::Source).unwrap().id;
        let src_b = app.add_node(NodeKind::Source, [0.0, 200.0]).unwrap();
        assert!(app.set_source_folder_for(src_a, Some(a.to_string_lossy().into_owned())));
        assert!(app.set_source_folder_for(src_b, Some(b.to_string_lossy().into_owned())));
        // One missing file in A, one in A's subfolder, one in B.
        for f in [a.join("a2.png"), sub.join("s1.png"), b.join("b1.png")] {
            std::fs::remove_file(f).unwrap();
        }
        app.project.as_mut().unwrap().refresh_missing();
        // Include subfolders is on by default: switch it off for A first.
        app.node = Some(src_a);
        assert!(app.set_param("subfolders", 0.0).is_some());
        let name = |app: &App, ids: &[ImageId]| -> Vec<String> {
            let mut v: Vec<String> = ids.iter().map(|i| app.project.as_ref().unwrap().image(*i).unwrap().file_name()).collect();
            v.sort();
            v
        };
        assert_eq!(name(&app, &app.source_missing_ids(src_a)), ["a2.png"], "B's missing image is not counted; subfolders are off");
        assert_eq!(name(&app, &app.source_missing_ids(src_b)), ["b1.png"]);
        app.node = Some(src_a);
        assert!(app.set_param("subfolders", 1.0).is_some());
        let missing_a = app.source_missing_ids(src_a);
        assert_eq!(name(&app, &missing_a), ["a2.png", "s1.png"], "subfolder images are members");
        // Blocked (a rename runs): nothing is removed.
        let before = app.project.as_ref().unwrap().images().len();
        assert_eq!(app.remove_missing_checked(&missing_a, Some("A rename is running".to_owned())), Err("A rename is running".to_owned()));
        assert_eq!(app.project.as_ref().unwrap().images().len(), before);
        // Removed: exactly A's missing images; B's missing image and present files stay.
        let removed = app.remove_missing_checked(&missing_a, None).unwrap();
        assert_eq!(name(&app, &app.source_missing_ids(src_a)), Vec::<String>::new());
        assert_eq!(removed.len(), 2);
        assert_eq!(app.project.as_ref().unwrap().images().len(), before - 2);
        assert_eq!(name(&app, &app.source_missing_ids(src_b)), ["b1.png"]);
        // A present file is never removed, even when asked for.
        let present: Vec<ImageId> = app.project.as_ref().unwrap().images().iter().filter(|e| !e.missing).map(|e| e.id).collect();
        assert!(app.remove_missing_checked(&present, None).is_err());
        assert_eq!(app.project.as_ref().unwrap().images().len(), before - 2);
        assert_eq!(crate::source_controls::missing_label(15), "Remove 15 missing images");
        assert_eq!(crate::source_controls::missing_label(1), "Remove 1 missing image");
        assert_eq!(crate::gallery_glue::removed_message(15, true), "Removed 15 missing images from the project (files untouched)");
        assert_eq!(crate::gallery_glue::removed_message(1, false), "Removed 1 image from the project (files untouched)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generator_with_foreign_image_uses_shared_controls() {
        let dir = scratch("generator-foreign-image-controls");
        let (lib, id) = three_photos(&dir);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        let foreign = app.image.unwrap();
        let node = app.add_node(NodeKind::Generator, [0.0, 0.0]).unwrap();
        assert!(app.controls_image(node).is_none());
        assert!(!app.params().is_empty());
        let name = app.params()[0].name;
        let all_value = app.params()[0].value;
        {
            let n = app.project.as_mut().unwrap().graph.node_mut(node).unwrap();
            n.mode = Mode::Individual;
            n.set_param(name, foreign, all_value + 1.0);
        }
        assert_eq!(app.params()[0].value, all_value);
        assert!(!app.mode_info().individual);
        assert!(!app.set_individual(true));
        let value = if all_value == app.params()[0].min { app.params()[0].max } else { app.params()[0].min };
        assert!(app.set_row(0, value).is_some());
        assert_eq!(app.params()[0].value, value);
        assert_eq!(app.graph().unwrap().node(node).unwrap().mode, Mode::Individual);
    }

    #[test]
    fn exposure_edit_changes_the_graph_the_viewer_renders() {
        use rawgraph_engine::{CancelToken, Evaluator};
        let dir = scratch("edit-pixels");
        let (lib, id) = three_photos(&dir);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        let (node, image) = (app.node.unwrap(), app.image.unwrap());
        assert_eq!(app.graph().unwrap().node(node).unwrap().kind, NodeKind::Exposure, "the seeded selection is the Exposure node");
        let provider = crate::provider::Provider::default();
        provider.set_images(app.project.as_ref().unwrap().images());
        let render = |g: &Graph| Evaluator::new().eval_image(g, node, image, &provider, &CancelToken::new()).unwrap().data().to_vec();
        let plan = |g: &Graph| Evaluator::new().plan_tail_gpu(g, node, image, &provider).unwrap();
        let (before_graph, before_plan) = (app.graph().unwrap().clone(), plan(app.graph().unwrap()));
        let before = render(&before_graph);
        // First row of Exposure is "ev" (shown value = stored value).
        let stored = app.set_row(0, 2.0).flatten().expect("the row is stored").value;
        assert!((stored - 2.0).abs() < 1e-6);
        let after_graph = app.graph().unwrap().clone();
        assert_ne!(before_graph, after_graph, "the graph that goes into the render request changed");
        let after_plan = plan(&after_graph);
        // The edit lives in the tail (a gain), so the cached GPU base stays valid and the tail differs.
        assert_eq!(before_plan.base_fingerprint, after_plan.base_fingerprint);
        assert_ne!(format!("{:?}", before_plan.ops), format!("{:?}", after_plan.ops), "the tail carries the edit");
        let after = render(&after_graph);
        assert_ne!(before, after, "the viewed node's pixels differ after the edit");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_mode_edit_applies_to_every_image_individual_to_one() {
        let dir = scratch("edit-mode");
        let (lib, id) = three_photos(&dir);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        let node = app.node.unwrap();
        let ids: Vec<ImageId> = app.project.as_ref().unwrap().images().iter().map(|e| e.id).collect();
        app.image = Some(ids[0]);
        app.set_row(0, 1.5).unwrap();
        let ev = |app: &App, i: ImageId| app.graph().unwrap().node(node).unwrap().param("ev", i);
        assert_eq!((ev(&app, ids[0]), ev(&app, ids[1])), (1.5, 1.5), "All mode sets the shared value");
        assert!(app.set_individual(true));
        app.set_row(0, -1.0).unwrap();
        assert_eq!((ev(&app, ids[0]), ev(&app, ids[1])), (-1.0, 1.5), "Individual mode sets one image");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn three_photos(dir: &std::path::Path) -> (Library, String) {
        let photos = dir.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        for n in ["a.png", "b.png", "c.png"] {
            rawgraph_io::save_srgb8(&photos.join(n), 8, 6, &[128u8; 8 * 6 * 3], 90, true).unwrap();
        }
        seeded(dir, &photos)
    }

    #[test]
    fn selecting_images_stores_resume_without_a_revision() {
        let dir = scratch("resume");
        let (lib, id) = three_photos(&dir);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        let before = app.library.load(&id).unwrap().revision();
        let ids: Vec<_> = app.project.as_ref().unwrap().images().iter().map(|e| e.id).collect();
        let target = *ids.iter().find(|i| Some(**i) != app.image).unwrap();
        app.select(Some(target), None);
        assert!(app.resume_dirty && !app.dirty, "selection is not an edit");
        app.select(Some(target), None);
        let token = app.token;
        app.select(Some(target), None);
        assert_eq!(app.token, token, "same selection changes nothing");
        app.flush().unwrap();
        assert!(!app.resume_dirty && !app.dirty);
        let stored = app.library.load(&id).unwrap();
        assert_eq!(stored.revision(), before, "no revision for a selection");
        assert_eq!(stored.resume_image, Some(target));
        // An edit still makes one revision and carries the selection.
        assert!(app.set_rating(3));
        app.flush().unwrap();
        assert_eq!(app.library.load(&id).unwrap().revision(), before + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn members_are_pending_only_between_node_change_and_result() {
        let dir = scratch("pending");
        let (lib, id) = three_photos(&dir);
        let mut app = App::new(lib);
        assert!(!app.members_pending(), "no project");
        app.open(&id, "Smoke").unwrap();
        assert!(app.members_pending(), "first query still running");
        let node = app.node.unwrap();
        app.collection = Some((node, app.project.as_ref().unwrap().images().iter().map(|e| e.id).collect()));
        assert!(!app.members_pending());
        assert_eq!(app.visible().len(), 3);
        let other = app.project.as_ref().unwrap().graph.children(None).into_iter().find(|n| *n != node).unwrap();
        app.select(None, Some(other));
        assert!(app.members_pending(), "node changed, members of the new node unknown");
        assert!(app.visible().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rating_flag_label_edits_touch_only_on_change_and_persist() {
        let dir = scratch("edits");
        let (lib, id) = three_photos(&dir);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        let first = app.image.unwrap();
        assert!(!app.dirty);
        assert!(!app.set_rating(0) && !app.dirty, "same value is not an edit");
        assert!(!app.set_flag(Flag::None) && !app.dirty);
        let token = app.token;
        assert!(app.set_rating(4) && app.dirty && app.token == token + 1);
        assert!(app.apply(Command::Flag(Flag::Pick)));
        assert!(app.toggle_label(ColorLabel::Green));
        assert_eq!(app.project.as_ref().unwrap().image(first).unwrap().color_label, Some(ColorLabel::Green));
        assert!(app.toggle_label(ColorLabel::Green), "same key again clears");
        assert_eq!(app.project.as_ref().unwrap().image(first).unwrap().color_label, None);
        assert!(app.apply(Command::ToggleLabel(ColorLabel::Red)));
        app.flush().unwrap();
        drop(app);
        let mut again = App::new(library(&dir));
        again.open(&id, "Smoke").unwrap();
        let e = again.project.as_ref().unwrap().image(first).unwrap();
        assert_eq!((e.rating, e.flag, e.color_label), (4, Flag::Pick, Some(ColorLabel::Red)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn visible_applies_filter_label_and_sort() {
        let dir = scratch("visible");
        let (lib, id) = three_photos(&dir);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        let ids: Vec<ImageId> = app.project.as_ref().unwrap().images().iter().map(|e| e.id).collect();
        assert_eq!(ids.len(), 3);
        app.collection = Some((app.node.unwrap(), ids.iter().copied().collect()));
        assert_eq!(app.visible().len(), 3);
        // Rate the first image 5 / pick / blue, the second 2.
        app.image = Some(ids[0]);
        app.set_rating(5);
        app.set_flag(Flag::Pick);
        app.toggle_label(ColorLabel::Blue);
        app.image = Some(ids[1]);
        app.set_rating(2);
        app.view = View { min_rating: 2, ..View::default() };
        assert_eq!(app.visible().len(), 2);
        app.view = View { min_rating: 3, ..View::default() };
        assert_eq!(app.visible(), vec![ids[0]]);
        app.view = View { flag: 1, ..View::default() };
        assert_eq!(app.visible(), vec![ids[0]]);
        app.view = View { flag: 3, ..View::default() };
        assert_eq!(app.visible().len(), 2);
        app.view = View { label: 4, ..View::default() };
        assert_eq!(app.visible(), vec![ids[0]]);
        app.view = View { label: 1, ..View::default() };
        assert!(app.visible().is_empty());
        app.view = View { sort: 5, descending: true, ..View::default() };
        assert_eq!(app.visible()[..2], [ids[0], ids[1]]);
        app.collection = Some((app.node.unwrap(), [ids[1]].into_iter().collect()));
        app.view = View::default();
        assert_eq!(app.visible(), vec![ids[1]], "collection precedes gallery filters");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sink_is_never_the_default_node() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [200.0, 0.0]);
        let cam = g.add_node(NodeKind::VirtualWebcam, [400.0, 0.0]);
        g.add_node(NodeKind::Output, [600.0, 0.0]);
        g.connect(src, exp, 0).unwrap();
        g.connect(exp, cam, 0).unwrap();
        assert_eq!(default_node(&g), Some(exp), "the last node that is not a sink");
    }

    #[test]
    fn thumbs_dir_is_next_to_the_library() {
        assert_eq!(thumbs_dir(std::path::Path::new("/x/y/projects.sqlite3")), std::path::PathBuf::from("/x/y/cache/thumbs"));
    }

    #[test]
    fn library_path_uses_the_data_dir() {
        assert_eq!(library_path(Some("/x/y".into())), std::path::PathBuf::from("/x/y/projects.sqlite3"));
    }

    /// Three photos in capture order a < b < c behind Source -> Timelapse -> Exposure (Individual
    /// mode), keyframes a (ev 0) and c (ev 2). Returns the app, the three ids, the Exposure and the Timelapse node.
    fn timelapse_project(name: &str) -> (App, Vec<ImageId>, NodeId, NodeId) {
        let dir = scratch(name);
        let (lib, id) = three_photos(&dir);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        let ids: Vec<ImageId> = app.project.as_ref().unwrap().images().iter().map(|e| e.id).collect();
        let p = app.project.as_mut().unwrap();
        for (k, i) in ids.iter().enumerate() {
            p.image_mut(*i).unwrap().capture.captured_unix_ms = Some(1000 * (k as i64 + 1));
        }
        let exposure = app.node.unwrap();
        let g = &mut p.graph;
        let source = g.input_of(exposure, 0).unwrap();
        assert!(g.disconnect_edge(Edge { from: source, from_port: 0, to: exposure, to_port: 0 }));
        let tl = g.add_node(NodeKind::Timelapse, [130.0, 0.0]);
        g.connect(source, tl, 0).unwrap();
        g.connect(tl, exposure, 0).unwrap();
        g.set_group_mode(exposure, Mode::Individual);
        let n = g.node_mut(exposure).unwrap();
        n.set_param("ev", ids[0], 0.0);
        n.set_param("ev", ids[2], 2.0);
        let data = rawgraph_core::TimelapseData { keyframes: vec![ids[0], ids[2]], ..Default::default() };
        assert!(g.set_timelapse_data(tl, data));
        app.touch();
        (app, ids, exposure, tl)
    }

    #[test]
    fn editing_an_interpolated_value_makes_the_image_a_keyframe_in_one_edit() {
        let (mut app, ids, exposure, tl) = timelapse_project("tl-autokey");
        app.image = Some(ids[1]);
        let row = app.params().into_iter().find(|r| r.name == "ev").unwrap();
        assert!(row.interpolated && row.value > 0.2 && row.value < 1.8, "b shows the value between the keyframes: {}", row.value);
        let token = app.token;
        assert_eq!(app.set_param("ev", 1.5), Some(1.5));
        assert_eq!(app.token, token + 1, "one edit, one undo step");
        let keys = app.graph().unwrap().timelapse_data(tl).unwrap().keyframes.clone();
        assert!(keys.contains(&ids[1]) && keys.len() == 3, "{keys:?}");
        let shown = |app: &App, i: ImageId| app.shown_node(exposure, i).unwrap().param("ev", i);
        assert_eq!((shown(&app, ids[0]), shown(&app, ids[1]), shown(&app, ids[2])), (0.0, 1.5, 2.0), "no outlier: the neighbours keep their values");
        // A keyframe is edited as it is: no second keyframe, no new entry.
        app.image = Some(ids[0]);
        assert!(app.set_param("ev", 0.5).is_some());
        assert_eq!(app.graph().unwrap().timelapse_data(tl).unwrap().keyframes.len(), 3);
    }

    #[test]
    fn a_hand_keyframe_keeps_the_picture_and_removing_it_drops_the_values() {
        let (mut app, ids, exposure, tl) = timelapse_project("tl-handkey");
        let shown = |app: &App, i: ImageId| app.shown_node(exposure, i).map_or(-9.0, |n| n.param("ev", i));
        let before = shown(&app, ids[1]);
        assert!(before > 0.2 && before < 1.8);
        // K: the interpolated value becomes b's own before b becomes a key.
        app.freeze_for_keyframe(tl, ids[1]);
        let g = &mut app.project.as_mut().unwrap().graph;
        let mut d = g.timelapse_data(tl).unwrap().clone();
        d.keyframes.push(ids[1]);
        assert!(g.set_timelapse_data(tl, d.clone()));
        app.touch();
        assert!((shown(&app, ids[1]) - before).abs() < 1e-5, "no jump");
        // Shift+K: the own value goes, b follows the curve again.
        assert!(app.clear_keyframe_values(tl, ids[1]));
        d.keyframes.retain(|k| *k != ids[1]);
        assert!(app.project.as_mut().unwrap().graph.set_timelapse_data(tl, d));
        app.touch();
        assert!(!app.graph().unwrap().node(exposure).unwrap().has_individual(ids[1]));
        assert!((shown(&app, ids[1]) - before).abs() < 1e-5, "back on the curve");
    }

    #[test]
    fn an_edit_freezes_only_the_nodes_of_its_own_timelapse_node() {
        let (mut app, ids, exposure, tl) = timelapse_project("tl-two");
        // Exposure -> second Timelapse -> Noise reduction (Individual, its own keys on a and c).
        let g = &mut app.project.as_mut().unwrap().graph;
        let tl2 = g.add_node(NodeKind::Timelapse, [300.0, 0.0]);
        let nr = g.add_node(NodeKind::NoiseReduction, [400.0, 0.0]);
        g.connect(exposure, tl2, 0).unwrap();
        g.connect(tl2, nr, 0).unwrap();
        g.set_group_mode(nr, Mode::Individual);
        let name = g.node(nr).unwrap().param_specs().iter().find(|s| matches!(s.kind, rawgraph_core::ParamKind::Continuous)).map(|s| s.name).unwrap();
        let (lo, hi) = { let sp = g.node(nr).unwrap().param_spec(name).unwrap(); (sp.min, sp.max) };
        let n = g.node_mut(nr).unwrap();
        n.set_param(name, ids[0], lo);
        n.set_param(name, ids[2], hi);
        assert!(g.set_timelapse_data(tl2, rawgraph_core::TimelapseData { keyframes: vec![ids[0], ids[2]], ..Default::default() }));
        app.touch();
        app.image = Some(ids[1]);
        assert!(app.set_param("ev", 1.5).is_some());
        assert!(app.graph().unwrap().timelapse_data(tl).unwrap().keyframes.contains(&ids[1]));
        assert!(!app.graph().unwrap().node(nr).unwrap().has_individual(ids[1]), "the node behind the other Timelapse node keeps its curve");
        assert_eq!(app.take_auto_keyframe(), Some(tl));
        assert_eq!(app.take_auto_keyframe(), None);
    }

    #[test]
    fn editing_without_interpolation_adds_no_keyframe() {
        let (mut app, ids, _, tl) = timelapse_project("tl-nokey");
        // No keyframes: nothing is interpolated, so b is edited like any image.
        let g = &mut app.project.as_mut().unwrap().graph;
        assert!(g.set_timelapse_data(tl, rawgraph_core::TimelapseData::default()));
        app.image = Some(ids[1]);
        assert!(app.set_param("ev", 1.0).is_some());
        assert!(app.graph().unwrap().timelapse_data(tl).unwrap().keyframes.is_empty());
        // All mode: the value is shared, no keyframe either.
        let (mut app, ids, exposure, tl) = timelapse_project("tl-nokey-all");
        app.project.as_mut().unwrap().graph.set_group_mode(exposure, Mode::All);
        app.image = Some(ids[1]);
        assert!(app.set_param("ev", 1.0).is_some());
        assert_eq!(app.graph().unwrap().timelapse_data(tl).unwrap().keyframes.len(), 2);
    }

    #[test]
    fn the_query_memo_follows_edits_and_serves_the_sequence() {
        let (mut app, ids, _, tl) = timelapse_project("tl-memo");
        assert_eq!(app.timelapse_sequence(tl), ids, "capture order");
        // The same state answers from the memo; an edit (capture times swapped) is seen at once.
        assert_eq!(app.timelapse_sequence(tl), ids);
        let p = app.project.as_mut().unwrap();
        p.image_mut(ids[0]).unwrap().capture.captured_unix_ms = Some(9000);
        app.touch();
        assert_eq!(app.timelapse_sequence(tl), vec![ids[1], ids[2], ids[0]]);
    }

    /// Three photos behind Source -> White Balance (Develop) -> Exposure, the Develop node selected; the
    /// photos' as-shot values are 5000 K / +4, 5600 K / -2 and 6000 K / 0. Returns the app, the ids and the node.
    fn wb_project(name: &str) -> (App, Vec<ImageId>, NodeId) {
        let dir = scratch(name);
        let (lib, id) = three_photos(&dir);
        let mut app = App::new(lib);
        app.open(&id, "Smoke").unwrap();
        let ids: Vec<ImageId> = app.project.as_ref().unwrap().images().iter().map(|e| e.id).collect();
        let exposure = app.node.unwrap();
        let p = app.project.as_mut().unwrap();
        for (i, (k, t)) in ids.iter().zip([(5000.0, 4.0), (5600.0, -2.0), (6000.0, 0.0)]) {
            let c = &mut p.image_mut(*i).unwrap().capture;
            (c.as_shot_kelvin, c.as_shot_tint) = (Some(k), Some(t));
        }
        let g = &mut p.graph;
        let source = g.input_of(exposure, 0).unwrap();
        assert!(g.disconnect_edge(Edge { from: source, from_port: 0, to: exposure, to_port: 0 }));
        let dev = g.add_node(NodeKind::Develop, [130.0, 0.0]);
        g.connect(source, dev, 0).unwrap();
        g.connect(dev, exposure, 0).unwrap();
        app.node = Some(dev);
        app.image = Some(ids[0]);
        app.touch();
        (app, ids, dev)
    }

    fn wb_rows(app: &App) -> (ParamRow, ParamRow) {
        let mut rows = app.params().into_iter();
        let temperature = rows.find(|r| r.name == "temperature").expect("Temperature row");
        let tint = rows.find(|r| r.name == "tint").expect("Tint row");
        (temperature, tint)
    }

    #[test]
    fn white_balance_rows_show_the_preset_values_in_all_mode_without_an_image() {
        let (mut app, _, dev) = wb_project("wb-preset");
        // A stale Custom value is stored; Tungsten is picked.
        app.set_params(&[("temperature", 9575.897), ("tint", 12.0)]).unwrap();
        assert!(app.pick_wb_mode(5), "Tungsten");
        let (t, tint) = wb_rows(&app);
        assert_eq!((t.value, t.text.as_str(), tint.value, t.inactive), (2850.0, "2850", 0.0, false));
        // No current image (All mode, shared values): still the preset.
        app.image = None;
        assert_eq!(app.controls_image(dev), None);
        let (t, tint) = wb_rows(&app);
        assert_eq!((t.value, tint.value, t.inactive, tint.inactive), (2850.0, 0.0, false, false));
        // Clicking another preset without an image: the rows follow at once.
        assert!(app.pick_wb_mode(2), "Daylight");
        assert_eq!(wb_rows(&app).0.value, 5500.0);
    }

    #[test]
    fn white_balance_custom_rows_show_the_stored_values_as_integer_kelvin() {
        let (mut app, _, _) = wb_project("wb-custom");
        assert!(app.pick_wb_mode(1));
        app.set_params(&[("temperature", 9575.897), ("tint", 3.456)]).unwrap();
        let (t, tint) = wb_rows(&app);
        assert_eq!((t.text.as_str(), tint.text.as_str(), t.inactive), ("9576", "3.5", false));
        app.image = None;
        assert_eq!(wb_rows(&app).0.text, "9576");
    }

    #[test]
    fn white_balance_as_shot_in_all_mode_is_dimmed_per_image_with_the_current_values() {
        let (mut app, ids, _) = wb_project("wb-asshot-all");
        app.set_params(&[("temperature", 9575.897)]).unwrap();
        let (t, tint) = wb_rows(&app);
        assert_eq!((t.value, tint.value), (5000.0, 4.0), "the current image's camera values");
        assert!(t.inactive && tint.inactive);
        assert_eq!(t.inactive_text, WB_PER_IMAGE);
        app.image = Some(ids[1]);
        assert_eq!(wb_rows(&app).0.value, 5600.0);
        // Without an image: the default reference, still dimmed.
        app.image = None;
        let (t, _) = wb_rows(&app);
        assert_eq!((t.value, t.inactive), (6500.0, true));
    }

    #[test]
    fn white_balance_slider_edit_in_as_shot_all_mode_switches_to_custom_for_all() {
        let (mut app, ids, dev) = wb_project("wb-asshot-edit");
        let index = app.params().iter().position(|r| r.name == "temperature").unwrap();
        let row = app.set_row(index, 4000.0).unwrap().unwrap();
        assert_eq!((row.value, row.inactive), (4000.0, false), "active again");
        let n = app.graph().unwrap().node(dev).unwrap();
        assert_eq!((n.choice("wb", ids[2]), n.param("temperature", ids[2]), n.param("tint", ids[2])), (1, 4000.0, 4.0), "Custom for every image, tint from the shown image");
    }

    #[test]
    fn white_balance_as_shot_in_individual_mode_is_active_with_the_camera_values() {
        let (mut app, ids, _) = wb_project("wb-asshot-individual");
        assert!(app.set_individual(true));
        let (t, tint) = wb_rows(&app);
        assert_eq!((t.value, tint.value, t.inactive, tint.inactive), (5000.0, 4.0, false, false));
        assert!(t.inactive_text.is_empty());
        app.image = Some(ids[2]);
        assert_eq!(wb_rows(&app).0.value, 6000.0);
    }

    #[test]
    fn group_card_white_balance_rows_show_the_values_in_effect() {
        let (mut app, _, _) = wb_project("wb-group");
        let group = app.project.as_mut().unwrap().graph.insert_macro(&rawgraph_core::graph::develop_preset().unwrap(), [0.0, 300.0]).unwrap();
        app.node = Some(group);
        app.touch();
        let member = app.wb_node().expect("the group's White Balance member");
        assert_ne!(member, group);
        let temperature = |app: &App| app.group_view().unwrap().rows.into_iter().find_map(|r| r.param.filter(|p| p.name == "temperature")).expect("Temperature row");
        // As shot, All mode: the current image's camera value, dimmed.
        let t = temperature(&app);
        assert_eq!((t.value, t.inactive, t.inactive_text.as_str()), (5000.0, true, WB_PER_IMAGE));
        // A preset click: the row follows at once and is active.
        app.project.as_mut().unwrap().graph.node_mut(member).unwrap().set_param("temperature", ImageId(0), 9575.897);
        app.touch();
        assert!(app.pick_wb_mode(5), "Tungsten");
        let t = temperature(&app);
        assert_eq!((t.value, t.text.as_str(), t.inactive), (2850.0, "2850", false));
        // Custom keeps the stored value, in whole kelvin.
        assert!(app.pick_wb_mode(1));
        assert_eq!(temperature(&app).text, "2850");
        // A slider edit in the group from As shot switches the member to Custom.
        assert!(app.pick_wb_mode(0));
        let index = app.group_view().unwrap().rows.iter().position(|r| r.param.as_ref().is_some_and(|p| p.name == "temperature")).unwrap();
        let row = app.set_group_row(index, 4200.0).unwrap().unwrap();
        assert_eq!(row.param.map(|p| (p.value, p.inactive)), Some((4200.0, false)));
        assert_eq!(app.graph().unwrap().node(member).unwrap().choice("wb", ImageId(0)), 1);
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
