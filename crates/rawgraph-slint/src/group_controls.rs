//! Controls of a Group node. Normal mode looks like a node of its own: one collapsible section per
//! published node (exactly that node's Controls, bypass switch in the header) and the single
//! published sliders as plain rows under their group label. Edit mode (pencil): rename the group,
//! rename / reorder / remove published entries and switch the intensity-map input of a slider. Pure data: no Slint types. The flat row list is
//! turned into `GroupItem`s in `main.rs`; the widgets are in `ui/controls.slint` (`GroupState`).
//!
//! Ported from `rawgraph-app/src/group_controls.rs`.
//! Not done: dragging entries (the arrows move them one step), "Add node section", persisting open /
//! closed sections and edit mode with the project (they live in memory only, in [`GroupUi`]).

use std::collections::HashSet;

use rawgraph_core::{Graph, ImageId, NodeId, NodeKind};

use crate::app::{param_row, App, ParamRow};
use crate::controls;

/// Open/closed sections and edit mode, per group (in memory; sections are open by default).
#[derive(Default)]
pub struct GroupUi {
    closed: HashSet<(NodeId, NodeId)>,
    editing: HashSet<NodeId>,
}

impl GroupUi {
    pub fn is_open(&self, group: NodeId, node: NodeId) -> bool {
        !self.closed.contains(&(group, node))
    }

    pub fn toggle_open(&mut self, group: NodeId, node: NodeId) {
        if !self.closed.remove(&(group, node)) {
            self.closed.insert((group, node));
        }
    }

    pub fn editing(&self, group: NodeId) -> bool {
        self.editing.contains(&group)
    }

    pub fn toggle_edit(&mut self, group: NodeId) {
        if !self.editing.remove(&group) {
            self.editing.insert(group);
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
pub fn rows(g: &Graph, group: NodeId, image: ImageId, ui: &GroupUi) -> Vec<GroupRow> {
    rows_resolved(g, group, image, ui, &|_| None)
}

/// [`rows`] showing the values `resolve` gives for a child node (interpolated behind a Timelapse
/// node; `None` = the stored node), like the Controls of the node itself.
pub fn rows_resolved(g: &Graph, group: NodeId, image: ImageId, ui: &GroupUi, resolve: &dyn Fn(NodeId) -> Option<rawgraph_core::Node>) -> Vec<GroupRow> {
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
                let choice = |name: &str| node.choice(name, image);
                for s in node.param_specs() {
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
    g.node_mut(row.node).is_some_and(|n| n.set_param(pr.name, image, shown / scale))
}

/// Everything the Controls panel shows for the selected group.
pub struct GroupView {
    pub info: String,
    pub editing: bool,
    pub rows: Vec<GroupRow>,
}

impl App {
    fn selected_group(&self) -> Option<NodeId> {
        let id = self.node?;
        self.graph()?.node(id)?.group().map(|_| id)
    }

    /// The Curves node whose editor the selected group shows in its Controls (the first published
    /// whole Curves node; none while the group is in edit mode). The curve editor edits this child.
    pub fn group_curve_node(&self) -> Option<NodeId> {
        let (id, g) = (self.selected_group()?, self.graph()?);
        if self.groups.editing(id) {
            return None;
        }
        let def = g.node(id)?.group()?;
        def.published.iter().find(|p| p.param.is_none() && g.node(p.node).is_some_and(|n| n.kind == NodeKind::PointCurve)).map(|p| p.node)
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
        let rows = self
            .image
            .map(|image| rows_resolved(g, id, image, &self.groups, &|n| self.shown_node(n, image).and_then(|c| matches!(c, std::borrow::Cow::Owned(_)).then(|| c.into_owned()))))
            .unwrap_or_default();
        Some(GroupView { info, editing: self.groups.editing(id), rows })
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
        self.groups.toggle_open(group, row.node);
        true
    }

    /// The power switch of row `index`: bypass or enable that child node.
    pub fn toggle_group_bypass(&mut self, index: usize) -> bool {
        let Some(row) = self.group_rows().into_iter().nth(index) else { return false };
        self.toggle_bypass(row.node)
    }

    pub fn toggle_group_edit(&mut self) -> bool {
        let Some(group) = self.selected_group() else { return false };
        self.groups.toggle_edit(group);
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
        let rows = rows(&g, group, IMG, &GroupUi::default());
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
    fn closed_sections_keep_only_their_header_and_open_by_default() {
        let (g, group) = develop();
        let mut ui = GroupUi::default();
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
        let ui = GroupUi::default();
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
        let rows = rows(&g, group, IMG, &GroupUi::default());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, Kind::Param);
        assert_eq!(rows[0].param.as_ref().unwrap().label, "Brightness");
    }

    #[test]
    fn edit_mode_lists_the_published_entries_only() {
        let (g, group) = develop();
        let mut ui = GroupUi::default();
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
        let mut ui = GroupUi::default();
        ui.toggle_edit(group);
        let row = rows(&g, group, IMG, &ui).remove(0);
        assert_eq!((row.kind, row.input, row.slider.as_deref()), (Kind::Edit, 0, Some("ev")));
        g.expose_param_intensity(group, exp, "ev", "Brightness").unwrap();
        assert_eq!(rows(&g, group, IMG, &ui)[0].input, 1);
        // A slider without an image input is marked -1.
        assert_eq!(input_state(&g, group, exp, "nope"), -1);
    }
}
