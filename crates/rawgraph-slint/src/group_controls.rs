//! Controls of a Group node. Normal mode looks like a node of its own: one collapsible section per
//! published node (exactly that node's Controls, bypass switch in the header) and the single
//! published sliders as plain rows under their group label. Edit mode (pencil) is minimal for now:
//! rename the group and remove published entries. Pure data: no Slint types. The flat row list is
//! turned into `GroupItem`s in `main.rs`; the widgets are in `ui/controls.slint` (`GroupState`).
//!
//! Ported from `rawgraph-app/src/group_controls.rs`.
//! TODO(edit mode): reorder (drag), rename single entries, intensity inputs, persist open/closed
//! sections and edit mode with the project (they live in memory only, in [`GroupUi`]).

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
    /// Edit mode: one published entry with its remove button.
    Edit = 3,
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
}

/// The flat row list of group `group` for `image`. A closed section keeps only its header.
pub fn rows(g: &Graph, group: NodeId, image: ImageId, ui: &GroupUi) -> Vec<GroupRow> {
    let Some(def) = g.node(group).and_then(|n| n.group()) else { return Vec::new() };
    let edit = ui.editing(group);
    let mut out = Vec::new();
    for (i, p) in def.published.iter().enumerate() {
        let Some(node) = g.node(p.node) else { continue };
        let row = |kind, label: &str, open, param| GroupRow { kind, label: label.to_owned(), open, bypassed: g.is_bypassed(p.node), node: p.node, published: i, param };
        if edit {
            out.push(row(Kind::Edit, &p.label, true, None));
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
                    if !controls::hidden(node.kind, s.name, &choice) {
                        out.push(row(Kind::Param, &p.label, true, Some(param_row(node, s, image, None))));
                    }
                }
                if node.kind == NodeKind::PointCurve {
                    // The CurveEditor of `ui/controls.slint` sits here; src/editors.rs points it at this node
                    // (`App::group_curve_node`).
                    out.push(row(Kind::Curve, "Curve editor", true, None));
                }
            }
            Some(name) => {
                if let Some(s) = node.param_spec(name) {
                    out.push(row(Kind::Param, &p.label, true, Some(param_row(node, s, image, Some(p.label.as_str())))));
                }
            }
        }
    }
    out
}

/// Writes a shown value into the child node of a `Param` row, like editing the node directly
/// (All mode: every image; Individual: `image` only). False when the row is no parameter.
pub fn set_row(g: &mut Graph, row: &GroupRow, image: ImageId, shown: f32) -> bool {
    let Some(pr) = &row.param else { return false };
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
            info.push_str(&format!("\nInserted from the macro \"{origin}\"; this copy is independent of the macro file."));
        }
        let rows = self.image.map(|image| rows(g, id, image, &self.groups)).unwrap_or_default();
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
        if !set_row(&mut self.project.as_mut()?.graph, rows.get(index)?, image, shown) {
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
        assert_eq!(headers(&rows), ["White Balance", "Exposure", "Contrast", "Tone", "Clarity / Texture", "Presence", "Curves", "Hue / Saturation", "Sharpen", "Noise Reduction", "Lens Correction"]);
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
        assert_eq!(rows.len(), 11);
        assert!(rows.iter().all(|r| r.kind == Kind::Edit));
    }
}
