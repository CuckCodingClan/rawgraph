//! Controls of a Group node. Normal mode looks like a node of its own: one collapsible section per
//! published node (exactly that node's Controls, bypass switch in the header) and the single
//! published sliders as plain rows under their group label. Edit mode (pencil): rename the group,
//! rename / reorder (drag handle or arrows) / remove published entries, add a member node as a
//! section ("Add node section") and switch the intensity-map input of a slider. Pure data: no Slint
//! types. The flat row list is turned into `GroupItem`s in `main.rs`; the widgets are in
//! `ui/controls.slint`.
//!
//! Open / closed sections and edit mode persist per project and group in `group-controls.json`
//! next to the project library ([`GroupUi`]).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use rawgraph_core::{Graph, ImageId, NodeId, NodeKind};
use serde::{Deserialize, Serialize};

use crate::app::{param_row, App, ParamRow};
use crate::controls;

/// Open/closed sections and edit mode of the groups of one project (sections are open by default).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupState {
    /// (group, published node) of the closed sections.
    #[serde(default)]
    closed: BTreeSet<(u64, u64)>,
    /// Groups in edit mode.
    #[serde(default)]
    editing: BTreeSet<u64>,
}

impl GroupState {
    pub fn is_open(&self, group: NodeId, node: NodeId) -> bool {
        !self.closed.contains(&(group.0, node.0))
    }

    pub fn toggle_open(&mut self, group: NodeId, node: NodeId) {
        if !self.closed.remove(&(group.0, node.0)) {
            self.closed.insert((group.0, node.0));
        }
    }

    pub fn editing(&self, group: NodeId) -> bool {
        self.editing.contains(&group.0)
    }

    pub fn toggle_edit(&mut self, group: NodeId) {
        if !self.editing.remove(&group.0) {
            self.editing.insert(group.0);
        }
    }

    fn is_empty(&self) -> bool {
        self.closed.is_empty() && self.editing.is_empty()
    }
}

/// The group states of every project (key: project uuid), read from the file on first use and
/// written after every change.
#[derive(Default)]
pub struct GroupUi {
    projects: RefCell<Option<BTreeMap<String, GroupState>>>,
}

/// The JSON text of the stored states (projects without any state left out).
pub fn states_to_json(states: &BTreeMap<String, GroupState>) -> String {
    let kept: BTreeMap<&String, &GroupState> = states.iter().filter(|(_, s)| !s.is_empty()).collect();
    serde_json::to_string_pretty(&kept).unwrap_or_default()
}

/// The stored states; anything unreadable is an empty store.
pub fn states_from_json(text: &str) -> BTreeMap<String, GroupState> {
    serde_json::from_str(text).unwrap_or_default()
}

/// `group-controls.json` next to the project library (the `--data-dir` of the command line or the
/// default data folder). Tests keep the state in memory.
fn store_file() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let mut args = std::env::args_os().skip(1);
    let mut data_dir = None;
    while let Some(a) = args.next() {
        if a == "--data-dir" {
            data_dir = args.next().map(PathBuf::from);
        }
    }
    crate::app::library_path(data_dir).parent().map(|p| p.join("group-controls.json"))
}

impl GroupUi {
    fn with<R>(&self, f: impl FnOnce(&mut BTreeMap<String, GroupState>) -> R) -> R {
        let mut slot = self.projects.borrow_mut();
        let map = slot.get_or_insert_with(|| store_file().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| states_from_json(&t)).unwrap_or_default());
        f(map)
    }

    /// The state of `project` (a copy; the defaults when it has none).
    pub fn state(&self, project: &str) -> GroupState {
        self.with(|m| m.get(project).cloned().unwrap_or_default())
    }

    /// Changes the state of `project` and writes the file.
    pub fn update(&self, project: &str, f: impl FnOnce(&mut GroupState)) {
        let text = self.with(|m| {
            f(m.entry(project.to_owned()).or_default());
            states_to_json(m)
        });
        if let Some(path) = store_file() {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = std::fs::write(&path, text) {
                eprintln!("group controls state not saved ({}): {e}", path.display());
            }
        }
    }
}

/// The values match `GroupItem.kind` in `ui/types.slint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Section header of a published node (name, open state, bypass).
    Header = 0,
    /// A parameter row (`param` is set): in a section or a single published slider.
    Param = 1,
    /// Place of the curve editor of a Curves node.
    Curve = 2,
    /// Edit mode: one published entry with its name field, arrows and remove button.
    Edit = 3,
    /// Edit mode: one slider of a published whole node that can take an intensity input.
    Input = 4,
    /// Place of the White Balance card (icon row, Absolute | Relative, Pick neutral) of a Develop node.
    Wb = 5,
}

pub struct GroupRow {
    pub kind: Kind,
    pub label: String,
    pub open: bool,
    pub bypassed: bool,
    /// The child node this row belongs to.
    pub node: NodeId,
    /// Index into the group's published list.
    pub published: usize,
    pub param: Option<ParamRow>,
    /// Intensity-map input of the slider this row stands for: -1 the slider takes none (or the row is
    /// no slider), 0 not added, 1 added (highlighted, click removes it).
    pub input: i32,
    /// Name of that slider.
    pub slider: Option<String>,
    /// The published entry when this row is a mapped control (own range, fan-out): edits go through
    /// `Graph::set_published_value` instead of one parameter.
    pub mapped: Option<rawgraph_core::graph::Published>,
}

/// The flat row list of group `group` for `image`. A closed section keeps only its header.
#[cfg(test)]
pub fn rows(g: &Graph, group: NodeId, image: ImageId, ui: &GroupState) -> Vec<GroupRow> {
    rows_resolved(g, group, image, ui, &|_| None)
}

/// [`rows`] showing the values `resolve` gives for a child node (interpolated behind a Timelapse
/// node; `None` = the stored node), like the Controls of the node itself.
pub fn rows_resolved(g: &Graph, group: NodeId, image: ImageId, ui: &GroupState, resolve: &dyn Fn(NodeId) -> Option<rawgraph_core::Node>) -> Vec<GroupRow> {
    let Some(def) = g.node(group).and_then(|n| n.group()) else { return Vec::new() };
    let edit = ui.editing(group);
    let mut out = Vec::new();
    for (i, p) in def.published.iter().enumerate() {
        let Some(stored) = g.node(p.node) else { continue };
        let resolved = resolve(p.node);
        let node = resolved.as_ref().unwrap_or(stored);
        let row = |kind, label: &str, open, param| GroupRow { kind, label: label.to_owned(), open, bypassed: g.is_bypassed(p.node), node: p.node, published: i, param, input: -1, slider: None, mapped: None };
        if edit {
            let mut entry = row(Kind::Edit, &p.label, true, None);
            if let Some(name) = &p.param {
                entry.input = input_state(g, group, p.node, name);
                entry.slider = Some(name.clone());
            }
            out.push(entry);
            // A whole node lists the sliders that can take an image.
            if p.param.is_none() {
                for name in Graph::supported_parameter_inputs(node.kind) {
                    let Some(spec) = node.param_spec(name) else { continue };
                    let mut r = row(Kind::Input, spec.label, true, None);
                    r.input = input_state(g, group, p.node, name);
                    r.slider = Some((*name).to_owned());
                    out.push(r);
                }
            }
            continue;
        }
        match &p.param {
            None => {
                let open = ui.is_open(group, p.node);
                out.push(row(Kind::Header, &p.label, open, None));
                if !open {
                    continue;
                }
                // A Develop node shows the White Balance card (icon row, Pick neutral) instead of the
                // `wb` / `wb_relative` rows, like its own Controls; Temperature / Tint / the shifts stay rows.
                let develop = node.kind == NodeKind::Develop;
                if develop {
                    out.push(row(Kind::Wb, &p.label, true, None));
                }
                let relative = develop && node.toggle("wb_relative", image);
                let choice = |name: &str| node.choice(name, image);
                for s in node.param_specs() {
                    if develop && (controls::section_param(node.kind, s.name) || (relative && matches!(s.name, "temperature" | "tint")) || (!relative && matches!(s.name, "shift_temp" | "shift_tint"))) {
                        continue;
                    }
                    if (node.kind == NodeKind::PointCurve && s.name == "curve_mode") || !controls::hidden(node.kind, s.name, &choice) {
                        out.push(row(Kind::Param, &p.label, true, Some(param_row(node, s, image, None))));
                    }
                }
                if node.kind == NodeKind::PointCurve && node.choice("curve_mode", image) == 0 {
                    // The CurveEditor of `ui/controls.slint` sits here; src/editors.rs points it at this node
                    // (`App::group_curve_node`).
                    out.push(row(Kind::Curve, "Curve editor", true, None));
                }
            }
            Some(name) => {
                if let Some(s) = node.param_spec(name) {
                    let mut pr = param_row(node, s, image, Some(p.label.as_str()));
                    let mut r = row(Kind::Param, &p.label, true, None);
                    if p.is_mapped() {
                        mapped_row(g, p, image, &mut pr);
                        r.mapped = Some(p.clone());
                    }
                    r.param = Some(pr);
                    out.push(r);
                }
            }
        }
    }
    out
}

/// A mapped published control shows its own range and value (read back from the targets); unit
/// and display scale of the primary target do not apply to it.
fn mapped_row(g: &Graph, p: &rawgraph_core::graph::Published, image: ImageId, pr: &mut ParamRow) {
    if let Some((lo, hi, def)) = g.published_range(p) {
        (pr.min, pr.max, pr.default) = (lo, hi, def);
    }
    if let Some(v) = g.published_value(p, image) {
        pr.value = v;
    }
    pr.scale = 1.0;
    pr.unit = "";
    pr.logarithmic = false;
    pr.text = crate::controls::format_value_for(pr.value, pr.unit);
}

/// -1 when `param` of `node` takes no intensity input, else 1 when the group has one for it, 0 when not.
fn input_state(g: &Graph, group: NodeId, node: NodeId, param: &str) -> i32 {
    if !g.node(node).is_some_and(|n| Graph::supported_parameter_inputs(n.kind).contains(&param)) {
        return -1;
    }
    i32::from(g.param_intensity_port(group, node, param).is_some())
}

/// Writes a shown value into the child node of a `Param` row, like editing the node directly
/// (All mode: every image; Individual: `image` only). False when the row is no parameter.
pub fn set_row(g: &mut Graph, row: &GroupRow, image: ImageId, shown: f32) -> bool {
    let Some(pr) = &row.param else { return false };
    if let Some(p) = &row.mapped {
        return g.set_published_value(p, image, shown);
    }
    let scale = if pr.scale == 0.0 { 1.0 } else { pr.scale };
    // The Metadata Filter key row carries the dropdown position (see source_controls::key_order).
    let shown = if crate::source_controls::key_order::is_key_row(g.node(row.node).map_or(NodeKind::Source, |n| n.kind), pr.name) {
        match crate::source_controls::key_order::stored_value(shown) {
            Some(stored) => stored,
            None => return false,
        }
    } else {
        shown
    };
    g.node_mut(row.node).is_some_and(|n| n.set_param(pr.name, image, shown / scale))
}

/// Everything the Controls panel shows for the selected group.
pub struct GroupView {
    pub info: String,
    pub editing: bool,
    pub rows: Vec<GroupRow>,
}

/// Member nodes of `group` (at any depth) that are not published as a whole section yet, in the
/// group's order: what "Add node section" offers.
pub fn addable_nodes(g: &Graph, group: NodeId) -> Vec<NodeId> {
    let Some(def) = g.node(group).and_then(|n| n.group()) else { return Vec::new() };
    g.leaves_of(group).into_iter().filter(|n| *n != group && !def.published.iter().any(|p| p.node == *n && p.param.is_none())).collect()
}

/// The White Balance target node: the selected node when it is a Develop node, else the first
/// published whole Develop node of the selected group whose section is open (none in edit mode).
pub fn wb_target(g: &Graph, selected: Option<NodeId>, ui: &GroupState) -> Option<NodeId> {
    let id = selected?;
    let node = g.node(id)?;
    if node.kind == NodeKind::Develop {
        return Some(id);
    }
    let def = node.group()?;
    if ui.editing(id) {
        return None;
    }
    def.published.iter().find(|p| p.param.is_none() && g.node(p.node).is_some_and(|n| n.kind == NodeKind::Develop)).map(|p| p.node).filter(|n| ui.is_open(id, *n))
}

/// The name a node shows in the list: its own title, else its kind.
pub fn node_label(n: &rawgraph_core::Node) -> String {
    n.name.as_deref().map(str::trim).filter(|s| !s.is_empty()).map_or_else(|| n.kind.label().to_owned(), str::to_owned)
}

/// Where a published entry dragged from `from` and dropped on entry `to` goes (`move_published`
/// index), or `None` when nothing moves.
pub fn drop_target(from: usize, to: usize, len: usize) -> Option<usize> {
    (from < len).then(|| to.min(len - 1)).filter(|t| *t != from)
}

impl App {
    fn selected_group(&self) -> Option<NodeId> {
        let id = self.node?;
        self.graph()?.node(id)?.group().map(|_| id)
    }

    /// Key of the open project in the group state store.
    fn group_key(&self) -> String {
        self.project.as_ref().map(|p| p.uuid().to_owned()).unwrap_or_default()
    }

    /// Open sections and edit mode of the groups of the open project.
    fn group_state(&self) -> GroupState {
        self.groups.state(&self.group_key())
    }

    /// The Curves node whose editor the selected group shows in its Controls (the first published
    /// whole Curves node; none while the group is in edit mode). The curve editor edits this child.
    pub fn group_curve_node(&self) -> Option<NodeId> {
        let (id, g) = (self.selected_group()?, self.graph()?);
        if self.group_state().editing(id) {
            return None;
        }
        let def = g.node(id)?.group()?;
        def.published.iter().find(|p| p.param.is_none() && g.node(p.node).is_some_and(|n| n.kind == NodeKind::PointCurve)).map(|p| p.node)
    }

    /// The node the White Balance card (`ControlsState.wb-*`, Pick neutral) edits, see [`wb_target`].
    pub fn wb_node(&self) -> Option<NodeId> {
        wb_target(self.graph()?, self.node, &self.group_state())
    }

    /// The Controls of the selected node when it is a group.
    pub fn group_view(&self) -> Option<GroupView> {
        let (id, g) = (self.selected_group()?, self.graph()?);
        let def = g.node(id)?.group()?;
        let inside = g.leaves_of(id).len();
        let mut info = format!("{inside} node{} inside", if inside == 1 { "" } else { "s" });
        if let Some(origin) = &def.origin {
            info.push_str(&format!("\nInserted from the custom node \"{origin}\"; this copy is independent of the custom node file."));
        }
        let state = self.group_state();
        let mut rows = self
            .image
            .map(|image| rows_resolved(g, id, image, &state, &|n| self.shown_node(n, image).and_then(|c| matches!(c, std::borrow::Cow::Owned(_)).then(|| c.into_owned()))))
            .unwrap_or_default();
        // White Balance members: Temperature / Tint show the values in effect, like the node's own card (#151).
        for r in rows.iter_mut().filter(|r| r.mapped.is_none() && r.param.as_ref().is_some_and(|p| matches!(p.name, "temperature" | "tint")) && g.node(r.node).is_some_and(|n| n.kind == NodeKind::Develop)) {
            if let (Some(p), Some(view)) = (r.param.as_mut(), self.wb_view_of(r.node)) {
                view.apply(p);
            }
        }
        Some(GroupView { info, editing: state.editing(id), rows })
    }

    /// The member nodes of the selected group that "Add node section" offers (edit mode shows the
    /// list; it is filled for any selected group because the pencil only refreshes the group rows).
    pub fn group_add_candidates(&self) -> Vec<(NodeId, String)> {
        let (Some(id), Some(g)) = (self.selected_group(), self.graph()) else { return Vec::new() };
        addable_nodes(g, id).into_iter().filter_map(|n| Some((n, node_label(g.node(n)?)))).collect()
    }

    /// Edit mode: publishes member node `node` of the selected group as a section. The error is the text to show.
    pub fn add_group_section(&mut self, node: NodeId) -> Result<bool, String> {
        let Some(group) = self.selected_group() else { return Ok(false) };
        let Some(p) = self.project.as_mut() else { return Ok(false) };
        p.graph.publish_node(group, node, None).map_err(|e| e.to_string())?;
        self.touch();
        Ok(true)
    }

    /// Edit mode: drag of published entry `from` dropped on entry `to` (it takes that place).
    pub fn drop_group_entry(&mut self, from: usize, to: usize) -> bool {
        let Some(group) = self.selected_group() else { return false };
        let len = self.graph().and_then(|g| g.node(group)?.group().map(|d| d.published.len())).unwrap_or(0);
        let Some(to) = drop_target(from, to, len) else { return false };
        if self.project.as_mut().is_some_and(|p| p.graph.move_published(group, from, to).is_ok()) {
            self.touch();
            return true;
        }
        false
    }

    fn group_rows(&self) -> Vec<GroupRow> {
        self.group_view().map(|v| v.rows).unwrap_or_default()
    }

    /// Identity of every row of the group's flat list (kind, child node, parameter), to tell
    /// whether an edit changed the row set (see `controls::row_set_changed`).
    pub fn group_signature(&self) -> Vec<(u8, NodeId, &'static str)> {
        self.group_rows().iter().map(|r| (r.kind as u8, r.node, r.param.as_ref().map_or("", |p| p.name))).collect()
    }

    /// Sets row `index` of the group's flat list from a shown value; returns the row as stored.
    /// `None` when nothing was stored; `Some(None)` when the list no longer has row `index`.
    pub fn set_group_row(&mut self, index: usize, shown: f32) -> Option<Option<GroupRow>> {
        let rows = self.group_rows();
        let image = self.image?;
        let row = rows.get(index)?;
        // A Temperature / Tint row of a White Balance member outside Custom: the shown values become the
        // node's own, the mode becomes Custom, then the edit applies (one undo step), like the node's card.
        let wb = row.param.as_ref().filter(|p| row.mapped.is_none() && matches!(p.name, "temperature" | "tint")).and_then(|p| self.wb_view_of(row.node).map(|v| (p, v)));
        if let Some((p, view)) = wb {
            let scale = if p.scale == 0.0 { 1.0 } else { p.scale };
            let items = controls::wb_slider_edit(view.mode, (view.kelvin, view.tint), p.name, shown / scale);
            self.set_params_for(row.node, image, &items)?;
            return Some(self.group_rows().into_iter().nth(index));
        }
        let keyed = row.param.is_some() && self.prepare_param_edit(row.node, image);
        if !set_row(&mut self.project.as_mut()?.graph, row, image, shown) && !keyed {
            return None;
        }
        self.touch();
        Some(self.group_rows().into_iter().nth(index))
    }

    /// Opens or closes the section whose header is row `index`.
    pub fn toggle_group_section(&mut self, index: usize) -> bool {
        let (Some(group), Some(row)) = (self.selected_group(), self.group_rows().into_iter().nth(index)) else { return false };
        self.groups.update(&self.group_key(), |s| s.toggle_open(group, row.node));
        true
    }

    /// The power switch of row `index`: bypass or enable that child node.
    pub fn toggle_group_bypass(&mut self, index: usize) -> bool {
        let Some(row) = self.group_rows().into_iter().nth(index) else { return false };
        self.toggle_bypass(row.node)
    }

    pub fn toggle_group_edit(&mut self) -> bool {
        let Some(group) = self.selected_group() else { return false };
        self.groups.update(&self.group_key(), |s| s.toggle_edit(group));
        true
    }

    /// Edit mode: moves published entry `published` one step up (`dir` < 0) or down in the list.
    pub fn move_group_entry(&mut self, published: usize, dir: i32) -> bool {
        let Some(group) = self.selected_group() else { return false };
        let to = if dir < 0 { published.checked_sub(1) } else { published.checked_add(1) };
        let Some(to) = to else { return false };
        if self.project.as_mut().is_some_and(|p| p.graph.move_published(group, published, to).is_ok()) {
            self.touch();
            return true;
        }
        false
    }

    /// Edit mode: renames published entry `published`.
    pub fn rename_group_entry(&mut self, published: usize, label: &str) -> bool {
        let Some(group) = self.selected_group() else { return false };
        let same = self.graph().and_then(|g| g.node(group)?.group()?.published.get(published).map(|p| p.label == label.trim())).unwrap_or(true);
        if same {
            return false;
        }
        if self.project.as_mut().is_some_and(|p| p.graph.rename_published(group, published, label).is_ok()) {
            self.touch();
            return true;
        }
        false
    }

    /// Edit mode: adds the intensity-map input of the slider of row `index`, or removes it when it
    /// has one. The error is the text to show.
    pub fn toggle_group_input(&mut self, index: usize) -> Result<bool, String> {
        let (Some(group), Some(row)) = (self.selected_group(), self.group_rows().into_iter().nth(index)) else { return Ok(false) };
        let (Some(name), Some(p)) = (row.slider.as_deref(), self.project.as_mut()) else { return Ok(false) };
        let g = &mut p.graph;
        let result = match g.param_intensity_port(group, row.node, name) {
            Some(port) => g.remove_group_port(group, true, port),
            None => {
                let label = g.node(row.node).and_then(|n| n.param_spec(name)).map_or_else(|| row.label.clone(), |s| s.label.to_owned());
                g.expose_param_intensity(group, row.node, name, if row.kind == Kind::Edit { &row.label } else { &label }).map(|_| ())
            }
        };
        result.map_err(|e| e.to_string())?;
        self.touch();
        Ok(true)
    }

    pub fn rename_group(&mut self, label: &str) -> bool {
        let Some(group) = self.selected_group() else { return false };
        if self.project.as_mut().is_some_and(|p| p.graph.set_group_label(group, label).is_ok()) {
            self.touch();
            return true;
        }
        false
    }

    /// Removes published entry `published` from the selected group (the node itself stays).
    pub fn unpublish_group_entry(&mut self, published: usize) -> bool {
        let Some(group) = self.selected_group() else { return false };
        if self.project.as_mut().is_some_and(|p| p.graph.unpublish_param(group, published).is_ok()) {
            self.touch();
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::graph::develop_preset;

    const IMG: ImageId = ImageId(1);

    fn develop() -> (Graph, NodeId) {
        let mut g = Graph::new();
        let group = g.insert_macro(&develop_preset().unwrap(), [0.0, 0.0]).unwrap();
        (g, group)
    }

    fn headers(rows: &[GroupRow]) -> Vec<&str> {
        rows.iter().filter(|r| r.kind == Kind::Header).map(|r| r.label.as_str()).collect()
    }

    #[test]
    fn develop_group_has_one_section_per_published_node() {
        let (g, group) = develop();
        let rows = rows(&g, group, IMG, &GroupState::default());
        assert_eq!(headers(&rows), ["White Balance", "Exposure", "Contrast", "Tone", "Clarity / Texture", "Curves", "Colour", "Sharpen", "Noise Reduction", "Lens Correction"]);
        // The Exposure section carries exactly that node's own Controls.
        let exposure: Vec<_> = rows.iter().skip_while(|r| r.label != "Exposure").skip(1).take_while(|r| r.kind != Kind::Header).collect();
        assert!(!exposure.is_empty() && exposure.iter().all(|r| r.kind == Kind::Param));
        assert!(exposure.iter().any(|r| r.param.as_ref().is_some_and(|p| p.name == "ev")));
        // Curves: placeholder instead of the hidden channel choice.
        assert_eq!(rows.iter().filter(|r| r.kind == Kind::Curve).count(), 1);
        assert!(rows.iter().all(|r| r.param.as_ref().is_none_or(|p| p.name != "channel")));
    }

    #[test]
    fn white_balance_section_has_the_card_row_and_no_wb_dropdown_rows() {
        let (g, group) = develop();
        let rows = rows(&g, group, IMG, &GroupState::default());
        let at = rows.iter().position(|r| r.kind == Kind::Header && r.label == "White Balance").unwrap();
        assert_eq!(rows[at + 1].kind, Kind::Wb);
        assert_eq!(rows[at + 1].node, rows[at].node);
        assert_eq!(rows.iter().filter(|r| r.kind == Kind::Wb).count(), 1);
        assert!(rows.iter().all(|r| r.param.as_ref().is_none_or(|p| !matches!(p.name, "wb" | "wb_relative"))));
        assert!(rows.iter().any(|r| r.param.as_ref().is_some_and(|p| p.name == "temperature")), "Temperature stays a row");
    }

    #[test]
    fn a_closed_white_balance_section_has_no_card_row() {
        let (g, group) = develop();
        let mut ui = GroupState::default();
        let wb = rows(&g, group, IMG, &ui).iter().find(|r| r.kind == Kind::Wb).unwrap().node;
        ui.toggle_open(group, wb);
        assert!(rows(&g, group, IMG, &ui).iter().all(|r| r.kind != Kind::Wb));
        assert_eq!(wb_target(&g, Some(group), &ui), None);
        ui.toggle_open(group, wb);
        assert_eq!(wb_target(&g, Some(group), &ui), Some(wb));
    }

    #[test]
    fn wb_target_is_the_selected_develop_node_else_the_groups_member() {
        let (mut g, group) = develop();
        let ui = GroupState::default();
        let member = rows(&g, group, IMG, &ui).iter().find(|r| r.kind == Kind::Wb).unwrap().node;
        assert_eq!(wb_target(&g, Some(member), &ui), Some(member));
        assert_eq!(wb_target(&g, Some(group), &ui), Some(member));
        assert_eq!(wb_target(&g, None, &ui), None);
        let exposure = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        assert_eq!(wb_target(&g, Some(exposure), &ui), None);
        let mut editing = GroupState::default();
        editing.toggle_edit(group);
        assert_eq!(wb_target(&g, Some(group), &editing), None, "edit mode lists entries only");
    }

    #[test]
    fn closed_sections_keep_only_their_header_and_open_by_default() {
        let (g, group) = develop();
        let mut ui = GroupState::default();
        let open = rows(&g, group, IMG, &ui);
        assert!(open.iter().filter(|r| r.kind == Kind::Header).all(|r| r.open));
        let exposure = open.iter().find(|r| r.label == "Exposure").unwrap().node;
        ui.toggle_open(group, exposure);
        let closed = rows(&g, group, IMG, &ui);
        assert!(closed.len() < open.len());
        let h = closed.iter().find(|r| r.label == "Exposure").unwrap();
        assert!(!h.open);
        assert!(closed.iter().all(|r| r.kind == Kind::Header || r.node != exposure));
        ui.toggle_open(group, exposure);
        assert_eq!(rows(&g, group, IMG, &ui).len(), open.len());
    }

    #[test]
    fn editing_a_row_changes_the_child_nodes_param() {
        let (mut g, group) = develop();
        let ui = GroupState::default();
        let all = rows(&g, group, IMG, &ui);
        let row = all.iter().find(|r| r.param.as_ref().is_some_and(|p| p.name == "ev")).unwrap();
        let node = row.node;
        assert!(set_row(&mut g, row, IMG, 1.25));
        assert_eq!(g.node(node).unwrap().param("ev", IMG), 1.25);
        let again = rows(&g, group, IMG, &ui);
        let shown = again.iter().find(|r| r.node == node && r.param.as_ref().is_some_and(|p| p.name == "ev")).unwrap();
        assert_eq!(shown.param.as_ref().unwrap().value, 1.25);
        // A header is no parameter.
        let header = all.iter().find(|r| r.kind == Kind::Header).unwrap();
        assert!(!set_row(&mut g, header, IMG, 1.0));
    }

    #[test]
    fn single_published_slider_is_a_plain_row_with_its_label() {
        let mut g = Graph::new();
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let group = g.group_nodes(&[exp], "Mine").unwrap();
        g.publish_param(group, exp, "ev", Some("Brightness")).unwrap();
        let rows = rows(&g, group, IMG, &GroupState::default());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, Kind::Param);
        assert_eq!(rows[0].param.as_ref().unwrap().label, "Brightness");
    }

    #[test]
    fn edit_mode_lists_the_published_entries_only() {
        let (g, group) = develop();
        let mut ui = GroupState::default();
        ui.toggle_edit(group);
        let rows = rows(&g, group, IMG, &ui);
        assert_eq!(rows.iter().filter(|r| r.kind == Kind::Edit).count(), 10);
        assert!(rows.iter().all(|r| matches!(r.kind, Kind::Edit | Kind::Input)));
        // The Exposure entry lists its slider that takes an image, not yet added.
        let ev = rows.iter().find(|r| r.kind == Kind::Input && r.slider.as_deref() == Some("ev")).expect("exposure slider");
        assert_eq!(ev.input, 0);
    }

    #[test]
    fn intensity_input_of_a_single_published_slider_is_added_and_removed() {
        let mut g = Graph::new();
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let group = g.group_nodes(&[exp], "Mine").unwrap();
        g.publish_param(group, exp, "ev", Some("Brightness")).unwrap();
        let mut ui = GroupState::default();
        ui.toggle_edit(group);
        let row = rows(&g, group, IMG, &ui).remove(0);
        assert_eq!((row.kind, row.input, row.slider.as_deref()), (Kind::Edit, 0, Some("ev")));
        g.expose_param_intensity(group, exp, "ev", "Brightness").unwrap();
        assert_eq!(rows(&g, group, IMG, &ui)[0].input, 1);
        // A slider without an image input is marked -1.
        assert_eq!(input_state(&g, group, exp, "nope"), -1);
    }

    #[test]
    fn add_node_section_offers_the_members_not_published_whole() {
        let mut g = Graph::new();
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let con = g.add_node(NodeKind::Contrast, [0.0, 0.0]);
        let group = g.group_nodes(&[exp, con], "Look").unwrap();
        g.publish_param(group, exp, "ev", None).unwrap();
        // A single published slider does not count as the whole node.
        let mut offered = addable_nodes(&g, group);
        offered.sort();
        let mut both = vec![exp, con];
        both.sort();
        assert_eq!(offered, both);
        g.publish_node(group, con, None).unwrap();
        assert_eq!(addable_nodes(&g, group), [exp]);
        assert_eq!(node_label(g.node(exp).unwrap()), NodeKind::Exposure.label());
        assert!(addable_nodes(&g, exp).is_empty(), "not a group");
    }

    #[test]
    fn a_drop_moves_the_entry_onto_the_target_place() {
        assert_eq!(drop_target(0, 2, 3), Some(2));
        assert_eq!(drop_target(2, 0, 3), Some(0));
        assert_eq!(drop_target(1, 1, 3), None, "dropped on itself");
        assert_eq!(drop_target(0, 9, 3), Some(2), "past the end: last place");
        assert_eq!(drop_target(5, 0, 3), None, "no such entry");
        // Applied with move_published: the order the list then shows.
        let mut g = Graph::new();
        let ids: Vec<NodeId> = (0..3).map(|_| g.add_node(NodeKind::Exposure, [0.0, 0.0])).collect();
        let group = g.group_nodes(&ids, "Three").unwrap();
        for (i, id) in ids.iter().enumerate() {
            g.publish_node(group, *id, Some(format!("S{i}").as_str())).unwrap();
        }
        let to = drop_target(0, 2, 3).unwrap();
        g.move_published(group, 0, to).unwrap();
        let labels: Vec<String> = g.node(group).unwrap().group().unwrap().published.iter().map(|p| p.label.clone()).collect();
        assert_eq!(labels, ["S1", "S2", "S0"]);
    }

    #[test]
    fn group_state_round_trips_through_json_per_project() {
        let mut s = GroupState::default();
        s.toggle_open(NodeId(4), NodeId(7));
        s.toggle_edit(NodeId(4));
        let mut all = BTreeMap::new();
        all.insert("p1".to_owned(), s.clone());
        all.insert("empty".to_owned(), GroupState::default());
        let text = states_to_json(&all);
        let back = states_from_json(&text);
        assert_eq!(back.get("p1"), Some(&s));
        assert!(!back.contains_key("empty"), "projects without state are left out");
        assert!(!back["p1"].is_open(NodeId(4), NodeId(7)) && back["p1"].editing(NodeId(4)));
        assert!(states_from_json("not json").is_empty());
        // The in-memory store (tests write no file) keeps the state per project.
        let ui = GroupUi::default();
        ui.update("a", |s| s.toggle_edit(NodeId(1)));
        assert!(ui.state("a").editing(NodeId(1)) && !ui.state("b").editing(NodeId(1)));
    }
}
