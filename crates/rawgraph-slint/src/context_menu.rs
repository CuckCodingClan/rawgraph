//! Data of the node graph's right-click menus (canvas, node, group, port). Pure: no Slint types. The menus are
//! built as a tree of [`Entry`] values, [`flatten`] turns the tree into the flat row model `ui/context_menu.slint`
//! draws (one list; a row names the submenu row that owns it, rows carry their own layout and keyboard links, so the
//! Slint side needs no loops). Submenus nest up to [`MAX_DEPTH`] panels (canvas > Add node > Category > kind).
//! Commands travel as id strings; [`parse`] turns an id back into a [`Cmd`] for `graph_glue::menu_pick`.

use rawgraph_core::{Graph, NodeId, NodeKind};

use crate::graph_view::Choice;

/// Height of an item row and of a separator row (1px line with 4px above and below), panel padding (px).
pub const ROW_H: f32 = 24.0;
pub const SEP_H: f32 = 9.0;
pub const PANEL_PAD: f32 = 4.0;
/// Panels that can be open at once (top level counts as the first).
pub const MAX_DEPTH: i32 = 3;
/// Longest custom node / recipe list a submenu shows before it says how many more there are.
const MAX_LIST: usize = 16;

/// Horizontal placement mirrored by the Slint menu. Reserve three panel widths
/// for the root where possible, so a later flip cannot cover its grandparent.
#[cfg(test)]
fn menu_root_x(anchor: f32, window: f32, panel: f32, overlap: f32) -> f32 {
    let span = 3.0 * panel - 2.0 * overlap;
    anchor.clamp(0.0, (window - if window >= span { span } else { panel }).max(0.0))
}

/// Prefer the right side, then left; clamp into a narrow window if neither fits.
#[cfg(test)]
fn submenu_x(parent: f32, window: f32, panel: f32, overlap: f32) -> f32 {
    let right = parent + panel - overlap;
    let left = parent - panel + overlap;
    if right + panel <= window {
        right
    } else if left >= 0.0 {
        left
    } else {
        right.clamp(0.0, (window - panel).max(0.0))
    }
}

/// Categories of the add-node menu, in menu order.
pub const CATEGORY_ORDER: [&str; 9] = ["Input/Output", "Develop", "Tone", "Colour", "Detail", "Geometry", "Effects", "Collection", "Generators"];

/// Group colour presets of the group menu; `None` is the default colour.
pub const GROUP_COLORS: [(&str, Option<[u8; 3]>); 6] = [
    ("Default", None),
    ("Blue", Some([52, 92, 150])),
    ("Green", Some([48, 116, 84])),
    ("Orange", Some([160, 98, 40])),
    ("Red", Some([150, 62, 62])),
    ("Purple", Some([110, 72, 150])),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Item,
    Separator,
    Submenu,
    Disabled,
}

impl Kind {
    /// The number the Slint side switches on.
    pub fn code(self) -> i32 {
        match self {
            Kind::Item => 0,
            Kind::Separator => 1,
            Kind::Submenu => 2,
            Kind::Disabled => 3,
        }
    }
}

/// One row of a menu tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub label: String,
    pub shortcut: String,
    pub kind: Kind,
    pub id: String,
    pub children: Vec<Entry>,
}

impl Entry {
    pub fn item(label: impl Into<String>, shortcut: &str, id: impl Into<String>) -> Entry {
        Entry { label: label.into(), shortcut: shortcut.to_owned(), kind: Kind::Item, id: id.into(), children: Vec::new() }
    }

    pub fn disabled(label: impl Into<String>, shortcut: &str) -> Entry {
        Entry { label: label.into(), shortcut: shortcut.to_owned(), kind: Kind::Disabled, id: String::new(), children: Vec::new() }
    }

    /// An item that is greyed out (not selectable) unless `enabled`.
    pub fn when(enabled: bool, label: impl Into<String>, shortcut: &str, id: impl Into<String>) -> Entry {
        if enabled {
            Entry::item(label, shortcut, id)
        } else {
            Entry::disabled(label, shortcut)
        }
    }

    pub fn sep() -> Entry {
        Entry { label: String::new(), shortcut: String::new(), kind: Kind::Separator, id: String::new(), children: Vec::new() }
    }

    /// A submenu; without children it is a greyed-out row.
    pub fn sub(label: impl Into<String>, children: Vec<Entry>) -> Entry {
        let kind = if children.iter().any(|c| c.kind != Kind::Separator) { Kind::Submenu } else { Kind::Disabled };
        Entry { label: label.into(), shortcut: String::new(), kind, id: String::new(), children }
    }
}

// ------------------------------------------------------------------ flat model

/// One row of the flat model. `owner` is the index of the submenu row whose panel holds the row (-1: the top
/// panel); `y`/`h` are the row's place inside its panel; `next`/`prev` the neighbouring selectable rows of the
/// same panel (wrapping), `first_child`/`child_h` the first selectable row and the height of the submenu panel.
#[derive(Clone, Debug, PartialEq)]
pub struct FlatRow {
    pub label: String,
    pub shortcut: String,
    pub kind: Kind,
    pub id: String,
    pub owner: i32,
    pub depth: i32,
    pub y: f32,
    pub h: f32,
    pub next: i32,
    pub prev: i32,
    pub first_child: i32,
    pub child_h: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Flat {
    pub rows: Vec<FlatRow>,
    /// Height of the top panel and its first selectable row (-1: none).
    pub top_h: f32,
    pub top_first: i32,
}

/// Drops leading, trailing and doubled separators (a hidden section must not leave a stray line).
fn tidy(entries: &[Entry]) -> Vec<&Entry> {
    let mut out: Vec<&Entry> = Vec::new();
    for e in entries {
        if e.kind == Kind::Separator && out.last().is_none_or(|l| l.kind == Kind::Separator) {
            continue;
        }
        out.push(e);
    }
    while out.last().is_some_and(|l| l.kind == Kind::Separator) {
        out.pop();
    }
    out
}

/// Lays out one panel (`entries`, owned by row `owner` at panel `depth`) and, after it, the panels of its
/// submenus. Returns the panel height and its first selectable row.
fn lay(entries: &[Entry], owner: i32, depth: i32, out: &mut Vec<FlatRow>) -> (f32, i32) {
    let entries = tidy(entries);
    let base = out.len();
    let mut y = PANEL_PAD;
    let mut opens = Vec::new();
    for e in &entries {
        let can_open = e.kind == Kind::Submenu && depth + 1 < MAX_DEPTH;
        let kind = if e.kind == Kind::Submenu && !can_open { Kind::Disabled } else { e.kind };
        let h = if kind == Kind::Separator { SEP_H } else { ROW_H };
        opens.push(can_open);
        out.push(FlatRow {
            label: e.label.clone(),
            shortcut: e.shortcut.clone(),
            kind,
            id: e.id.clone(),
            owner,
            depth,
            y,
            h,
            next: -1,
            prev: -1,
            first_child: -1,
            child_h: 0.0,
        });
        y += h;
    }
    let selectable: Vec<usize> = (base..base + entries.len()).filter(|i| matches!(out[*i].kind, Kind::Item | Kind::Submenu)).collect();
    for (k, &i) in selectable.iter().enumerate() {
        out[i].next = selectable[(k + 1) % selectable.len()] as i32;
        out[i].prev = selectable[(k + selectable.len() - 1) % selectable.len()] as i32;
    }
    let first = selectable.first().map_or(-1, |i| *i as i32);
    for (k, e) in entries.iter().enumerate() {
        if opens[k] {
            let (h, f) = lay(&e.children, (base + k) as i32, depth + 1, out);
            out[base + k].child_h = h;
            out[base + k].first_child = f;
        }
    }
    (y + PANEL_PAD, first)
}

/// The tree as the flat row model of the Slint component.
pub fn flatten(entries: &[Entry]) -> Flat {
    let mut rows = Vec::new();
    let (top_h, top_first) = lay(entries, -1, 0, &mut rows);
    Flat { rows, top_h, top_first }
}

// ------------------------------------------------------------------ commands

/// What a picked row asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cmd {
    Add(NodeKind),
    AddDevelop,
    AddPreset(crate::graph_view::Preset),
    Custom(String),
    Recipe(String),
    Paste,
    SelectAll,
    GroupSelection,
    UpOneLevel,
    FrameAll,
    Open,
    Ungroup,
    RenameGroup,
    Color(usize),
    SaveNode,
    SaveRecipe,
    Bypass,
    Copy,
    Cut,
    Reset,
    View,
    Delete,
    DeleteKeep,
    RemoveExposed { output: bool, port: usize },
    PortRemoveGroup,
    PortRemoveExposed,
    PortExpose,
    /// Add Input: expose this parameter of the node as an intensity-map input.
    ExposeInput(String),
    /// Add Output: a channel alias of the node's image output.
    ExposeOutput(String),
    /// Canvas menu: per-node CPU timing pills on / off.
    Timing,
    /// Align or distribute the selected boxes.
    Arrange(crate::graph_edit::Arrange),
}

/// The Align submenu of the canvas and node menus for `selected` boxes (rows greyed out with too few).
pub fn align_menu(selected: usize) -> Entry {
    use crate::graph_edit::Arrange;
    let row = |how: Arrange, label: &str, shortcut: &str, id: &str| Entry::when(selected >= how.min_boxes(), label, shortcut, id);
    Entry::sub(
        "Align",
        vec![
            row(Arrange::AlignH, "Align horizontally", "Shift+H", "align-h"),
            row(Arrange::AlignV, "Align vertically", "Shift+V", "align-v"),
            Entry::sep(),
            row(Arrange::DistributeH, "Distribute horizontally", "", "distribute-h"),
            row(Arrange::DistributeV, "Distribute vertically", "", "distribute-v"),
        ],
    )
}

fn add_id(kind: NodeKind) -> String {
    format!("add:{}", NodeKind::ALL.iter().position(|k| *k == kind).unwrap_or(0))
}

/// The command of a row id (`None` for an id nobody made).
pub fn parse(id: &str) -> Option<Cmd> {
    if let Some(i) = id.strip_prefix("add:") {
        return NodeKind::ALL.get(i.parse::<usize>().ok()?).map(|k| Cmd::Add(*k));
    }
    if let Some(s) = id.strip_prefix("custom:") {
        return Some(Cmd::Custom(s.to_owned()));
    }
    if let Some(s) = id.strip_prefix("recipe:") {
        return Some(Cmd::Recipe(s.to_owned()));
    }
    if let Some(i) = id.strip_prefix("color:") {
        return i.parse::<usize>().ok().filter(|i| *i < GROUP_COLORS.len()).map(Cmd::Color);
    }
    if let Some(i) = id.strip_prefix("rm-in:") {
        return Some(Cmd::RemoveExposed { output: false, port: i.parse().ok()? });
    }
    if let Some(i) = id.strip_prefix("rm-out:") {
        return Some(Cmd::RemoveExposed { output: true, port: i.parse().ok()? });
    }
    if let Some(p) = id.strip_prefix("expose-in:") {
        return (!p.is_empty()).then(|| Cmd::ExposeInput(p.to_owned()));
    }
    if let Some(l) = id.strip_prefix("expose-out:") {
        return crate::graph_view::OUTPUT_ALIASES.contains(&l).then(|| Cmd::ExposeOutput(l.to_owned()));
    }
    Some(match id {
        "add-develop" => Cmd::AddDevelop,
        "add-grain" => Cmd::AddPreset(crate::graph_view::Preset::Grain),
        "add-vignette" => Cmd::AddPreset(crate::graph_view::Preset::Vignette),
        "add-liquify" => Cmd::AddPreset(crate::graph_view::Preset::Liquify),
        "paste" => Cmd::Paste,
        "select-all" => Cmd::SelectAll,
        "group" => Cmd::GroupSelection,
        "up" => Cmd::UpOneLevel,
        "frame" => Cmd::FrameAll,
        "open" => Cmd::Open,
        "ungroup" => Cmd::Ungroup,
        "rename" => Cmd::RenameGroup,
        "save-node" => Cmd::SaveNode,
        "save-recipe" => Cmd::SaveRecipe,
        "bypass" => Cmd::Bypass,
        "copy" => Cmd::Copy,
        "cut" => Cmd::Cut,
        "reset" => Cmd::Reset,
        "view" => Cmd::View,
        "delete" => Cmd::Delete,
        "delete-keep" => Cmd::DeleteKeep,
        "port-remove-group" => Cmd::PortRemoveGroup,
        "port-remove" => Cmd::PortRemoveExposed,
        "port-expose" => Cmd::PortExpose,
        "timing" => Cmd::Timing,
        "align-h" => Cmd::Arrange(crate::graph_edit::Arrange::AlignH),
        "align-v" => Cmd::Arrange(crate::graph_edit::Arrange::AlignV),
        "distribute-h" => Cmd::Arrange(crate::graph_edit::Arrange::DistributeH),
        "distribute-v" => Cmd::Arrange(crate::graph_edit::Arrange::DistributeV),
        _ => return None,
    })
}

// ------------------------------------------------------------------ canvas menu

/// Every node kind once, by category, categories in [`CATEGORY_ORDER`] (a category this build does not know
/// still gets its own entry at the end); Output is not offered (Export is the sink).
pub fn add_node_groups() -> Vec<(&'static str, Vec<NodeKind>)> {
    let mut groups: Vec<(&'static str, Vec<NodeKind>)> = CATEGORY_ORDER.iter().map(|c| (*c, Vec::new())).collect();
    for kind in NodeKind::ALL {
        if kind == NodeKind::Output {
            continue;
        }
        let cat = kind.category();
        match groups.iter_mut().find(|(c, _)| *c == cat) {
            Some((_, kinds)) => kinds.push(kind),
            None => groups.push((cat, vec![kind])),
        }
    }
    groups.retain(|(_, kinds)| !kinds.is_empty());
    groups
}

/// What the canvas menu depends on.
#[derive(Clone, Debug, Default)]
pub struct CanvasCtx {
    pub can_paste: bool,
    pub has_selection: bool,
    /// Number of selected boxes (the Align submenu needs two or three).
    pub selected: usize,
    pub inside_group: bool,
    /// Per-node CPU timing pills are shown (the Debug entry reads Hide then).
    pub timing: bool,
    /// Saved custom nodes as (stem, name) and saved recipe stems.
    pub custom: Vec<(String, String)>,
    pub recipes: Vec<String>,
}

fn capped(mut list: Vec<Entry>, total: usize) -> Vec<Entry> {
    if total > MAX_LIST {
        list.truncate(MAX_LIST);
        list.push(Entry::sep());
        list.push(Entry::disabled(format!("{} more not shown", total - MAX_LIST), ""));
    }
    list
}

/// Right click on empty canvas.
pub fn canvas_menu(ctx: &CanvasCtx) -> Vec<Entry> {
    let mut categories: Vec<Entry> = add_node_groups()
        .into_iter()
        .map(|(cat, kinds)| {
            let mut list = Vec::new();
            if cat == "Develop" {
                list.push(Entry::item("Develop (group)", "", "add-develop"));
            }
            if cat == crate::graph_view::PRESET_CATEGORY {
                list.push(Entry::item("Grain (group)", "", "add-grain"));
                list.push(Entry::item("Vignette (group)", "", "add-vignette"));
                list.push(Entry::item("Liquify (group)", "", "add-liquify"));
            }
            list.extend(kinds.into_iter().map(|k| Entry::item(k.label(), "", add_id(k))));
            Entry::sub(cat, list)
        })
        .collect();
    let custom = capped(ctx.custom.iter().take(MAX_LIST).map(|(stem, name)| Entry::item(name.clone(), "", format!("custom:{stem}"))).collect(), ctx.custom.len());
    let recipes = capped(ctx.recipes.iter().take(MAX_LIST).map(|stem| Entry::item(stem.clone(), "", format!("recipe:{stem}"))).collect(), ctx.recipes.len());
    let none = || vec![Entry::disabled("None saved", "")];
    categories.push(Entry::sub("Custom nodes", if custom.is_empty() { vec![Entry::disabled("None saved", ""), Entry::disabled("Save group as custom node…", "")] } else { custom }));
    vec![
        Entry::sub("Add node", categories),
        Entry::sub("Recipes", if recipes.is_empty() { none() } else { recipes }),
        Entry::sep(),
        Entry::when(ctx.can_paste, "Paste here", "Ctrl+V", "paste"),
        Entry::item("Select all", "Ctrl+A", "select-all"),
        Entry::when(ctx.has_selection, "Group selection", "Ctrl+G", "group"),
        if ctx.selected >= 2 { align_menu(ctx.selected) } else { Entry::sep() },
        if ctx.inside_group { Entry::item("Up one level", "Esc", "up") } else { Entry::sep() },
        Entry::sep(),
        Entry::item("Frame all", "", "frame"),
        Entry::sep(),
        Entry::sub("Debug", vec![Entry::item(if ctx.timing { "Hide per-node CPU timing" } else { "Show per-node CPU timing" }, "", "timing")]),
    ]
}

// ------------------------------------------------------------------ node, group and port menus

/// The rows of the Add Input (`output` false) or Add Output tab of `id`: the parameters that can still
/// become intensity-map inputs, or the channel aliases not added yet. Empty when nothing is left.
pub fn tab_menu(graph: &Graph, id: NodeId, output: bool) -> Vec<Entry> {
    let Some(node) = graph.node(id) else { return Vec::new() };
    if output {
        crate::graph_view::addable_outputs(node).into_iter().map(|l| Entry::item(l, "", format!("expose-out:{l}"))).collect()
    } else {
        crate::graph_view::addable_inputs(node).into_iter().map(|(p, l)| Entry::item(l, "", format!("expose-in:{p}"))).collect()
    }
}

/// Right click on a node or a group box; `selected` is the number of selected boxes.
pub fn node_menu(graph: &Graph, id: NodeId, selected: usize) -> Vec<Entry> {
    let Some(node) = graph.node(id) else { return Vec::new() };
    let is_group = node.group().is_some();
    let mut out = Vec::new();
    if is_group {
        out.push(Entry::item("Open group", "Enter", "open"));
        out.push(Entry::item("Ungroup", "Ctrl+Shift+G", "ungroup"));
        out.push(Entry::item("Rename…", "F2", "rename"));
        out.push(Entry::sub("Group colour", GROUP_COLORS.iter().enumerate().map(|(i, (name, _))| Entry::item(*name, "", format!("color:{i}"))).collect()));
        out.push(Entry::when(selected == 1, "Save group as custom node…", "", "save-node"));
        out.push(Entry::sep());
    } else {
        out.push(Entry::item("Rename…", "F2", "rename"));
        if crate::graph_view::has_input_tab(node.kind) {
            out.push(Entry::sub("Add Input", tab_menu(graph, id, false)));
        }
        if crate::graph_view::alias_source(node.kind).is_some() {
            out.push(Entry::sub("Add Output", tab_menu(graph, id, true)));
        }
        let mut ports = Vec::new();
        for (i, p) in node.exposed_inputs().iter().enumerate() {
            if let Some(p) = p {
                ports.push(Entry::item(format!("Input {}", p.parameter), "", format!("rm-in:{}", node.builtin_input_len() + i)));
            }
        }
        for (i, p) in node.exposed_outputs().iter().enumerate() {
            if let Some(p) = p {
                ports.push(Entry::item(format!("Output {}", p.label), "", format!("rm-out:{}", node.kind.outputs().len() + i)));
            }
        }
        if !ports.is_empty() {
            out.push(Entry::sub("Remove exposed port", ports));
            out.push(Entry::sep());
        }
    }
    out.push(Entry::item(if graph.is_bypassed(id) { "Enable" } else { "Bypass" }, "Ctrl+D", "bypass"));
    out.push(Entry::item("Group selection", "Ctrl+G", "group"));
    if selected >= 2 {
        out.push(align_menu(selected));
    }
    out.push(Entry::sep());
    out.push(Entry::item("Copy", "Ctrl+C", "copy"));
    out.push(Entry::item("Cut", "Ctrl+X", "cut"));
    out.push(Entry::item("Save selection as recipe…", "", "save-recipe"));
    if !is_group {
        out.push(Entry::item("Reset settings", "", "reset"));
    }
    out.push(Entry::sep());
    out.push(Entry::item("View this node", "", "view"));
    out.push(Entry::item(if is_group { "Delete group" } else { "Delete node" }, "Del", "delete"));
    out.push(Entry::item("Delete, keep connection", "Backspace", "delete-keep"));
    out
}

/// Right click on a port (`output` tells the side); empty when the port has nothing to offer (a built-in port
/// at the top level), in which case the node menu is shown instead.
pub fn port_menu(graph: &Graph, level: Option<NodeId>, id: NodeId, port: usize, output: bool) -> Vec<Entry> {
    let Some(node) = graph.node(id) else { return Vec::new() };
    let side = if output { "output" } else { "input" };
    let mut out = Vec::new();
    if node.group().is_some() {
        out.push(Entry::item("Remove port", "", "port-remove-group"));
    } else {
        let exposed = if output { port >= node.kind.outputs().len() } else { port >= node.builtin_input_len() };
        if exposed {
            out.push(Entry::item("Remove port", "", "port-remove"));
        }
        if level.is_some() {
            out.push(Entry::item(format!("Expose as group {side}"), "", "port-expose"));
        }
    }
    out
}

// ------------------------------------------------------------------ typing and grouping in the add-node list

/// A letter typed while the canvas menu is open starts the add-node search with it (`None`: not an ASCII letter
/// or digit, or the menu belongs to a node or port).
pub fn typed_query(text: &str, canvas_menu: bool) -> Option<String> {
    let mut chars = text.chars();
    let c = chars.next()?;
    (canvas_menu && chars.next().is_none() && c.is_ascii_alphanumeric()).then(|| c.to_string())
}

fn category_rank(category: &str) -> usize {
    match category {
        c if c == crate::graph_view::CUSTOM_CATEGORY => CATEGORY_ORDER.len() + 1,
        c if c == crate::graph_view::RECIPE_CATEGORY => CATEGORY_ORDER.len() + 2,
        c => CATEGORY_ORDER.iter().position(|o| *o == c).unwrap_or(CATEGORY_ORDER.len()),
    }
}

/// The unfiltered add-node list in category order (the Develop group first in Develop, custom nodes last), so
/// the dim category column reads as groups; a typed query keeps its relevance order.
pub fn group_by_category(choices: &mut [Choice]) {
    choices.sort_by_key(|c| (category_rank(c.category()), c.category().to_owned(), !matches!(c, Choice::DevelopGroup)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submenu_placement_fits_flips_and_handles_narrow_windows() {
        assert_eq!(submenu_x(0.0, 1000.0, 240.0, 4.0), 236.0);
        assert_eq!(submenu_x(700.0, 1000.0, 240.0, 4.0), 464.0);
        let root = menu_root_x(950.0, 1000.0, 240.0, 4.0);
        let child = submenu_x(root, 1000.0, 240.0, 4.0);
        let grandchild = submenu_x(child, 1000.0, 240.0, 4.0);
        assert!(grandchild >= root + 2.0 * 236.0);
        assert_eq!(submenu_x(100.0, 400.0, 240.0, 4.0), 160.0);
    }

    fn labels(entries: &[Entry]) -> Vec<&str> {
        entries.iter().filter(|e| e.kind != Kind::Separator).map(|e| e.label.as_str()).collect()
    }

    fn find<'a>(entries: &'a [Entry], label: &str) -> &'a Entry {
        entries.iter().find(|e| e.label == label).unwrap_or_else(|| panic!("no {label:?} in {:?}", labels(entries)))
    }

    fn ctx() -> CanvasCtx {
        CanvasCtx { can_paste: true, has_selection: true, selected: 1, inside_group: true, timing: false, custom: vec![("Warm".into(), "Warm".into())], recipes: vec!["Film".into()] }
    }

    #[test]
    fn the_align_submenu_needs_two_boxes_and_distribute_three() {
        let none = canvas_menu(&ctx());
        assert!(none.iter().all(|e| e.label != "Align"), "one box: no Align submenu");
        let two = canvas_menu(&CanvasCtx { selected: 2, ..ctx() });
        let align = find(&two, "Align");
        assert_eq!(find(&align.children, "Align horizontally").shortcut, "Shift+H");
        assert_eq!(find(&align.children, "Align vertically").shortcut, "Shift+V");
        assert_eq!(find(&align.children, "Align horizontally").kind, Kind::Item);
        assert_eq!(find(&align.children, "Distribute horizontally").kind, Kind::Disabled, "distribute needs three");
        let three = align_menu(3);
        assert_eq!(find(&three.children, "Distribute vertically").kind, Kind::Item);
        assert_eq!(parse("align-h"), Some(Cmd::Arrange(crate::graph_edit::Arrange::AlignH)));
        assert_eq!(parse("distribute-v"), Some(Cmd::Arrange(crate::graph_edit::Arrange::DistributeV)));
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        assert!(node_menu(&g, a, 2).iter().any(|e| e.label == "Align"));
        assert!(node_menu(&g, a, 1).iter().all(|e| e.label != "Align"));
    }

    fn walk<'a>(entries: &'a [Entry], out: &mut Vec<&'a Entry>) {
        for e in entries {
            out.push(e);
            walk(&e.children, out);
        }
    }

    #[test]
    fn canvas_menu_lists_add_custom_recipes_then_commands() {
        let m = canvas_menu(&ctx());
        assert_eq!(labels(&m), ["Add node", "Recipes", "Paste here", "Select all", "Group selection", "Up one level", "Frame all", "Debug"]);
        assert_eq!(find(&m, "Paste here").shortcut, "Ctrl+V");
        assert_eq!(find(&m, "Select all").shortcut, "Ctrl+A");
        assert_eq!(find(&m, "Group selection").shortcut, "Ctrl+G");
        assert_eq!(find(&m, "Up one level").shortcut, "Esc");
        assert!(m.iter().all(|e| e.label != "Add node…"), "the search is not a menu row");
    }

    #[test]
    fn canvas_menu_disables_what_cannot_run() {
        let m = canvas_menu(&CanvasCtx::default());
        assert_eq!(find(&m, "Paste here").kind, Kind::Disabled);
        assert_eq!(find(&m, "Group selection").kind, Kind::Disabled);
        assert!(m.iter().all(|e| e.label != "Up one level"), "only inside a group");
        assert_eq!(find(&m, "Select all").kind, Kind::Item);
        let custom = find(&find(&m, "Add node").children, "Custom nodes");
        assert_eq!(custom.children, vec![Entry::disabled("None saved", ""), Entry::disabled("Save group as custom node…", "")]);
        assert_eq!(find(&m, "Recipes").children, vec![Entry::disabled("None saved", "")]);
        let m = canvas_menu(&ctx());
        assert_eq!(find(&m, "Paste here").kind, Kind::Item);
        assert_eq!(find(&find(&find(&m, "Add node").children, "Custom nodes").children, "Warm").id, "custom:Warm");
        assert_eq!(find(&find(&m, "Recipes").children, "Film").id, "recipe:Film");
    }

    #[test]
    fn add_node_has_one_submenu_per_category_with_the_develop_group_first() {
        let m = canvas_menu(&CanvasCtx::default());
        let add = find(&m, "Add node");
        let cats: Vec<&str> = add.children.iter().map(|e| e.label.as_str()).collect();
        let expected: Vec<&str> = CATEGORY_ORDER.iter().copied().filter(|c| NodeKind::ALL.iter().any(|k| k.category() == *c)).collect();
        assert_eq!(&cats[..expected.len()], &expected[..]);
        assert_eq!(cats.last(), Some(&"Custom nodes"));
        assert_eq!(find(&add.children, "Develop").children[0].label, "Develop (group)");
        // Every kind but Output exactly once.
        let mut all = Vec::new();
        walk(&add.children, &mut all);
        let kinds: Vec<Cmd> = all.iter().filter(|e| e.kind == Kind::Item).filter_map(|e| parse(&e.id)).filter(|c| matches!(c, Cmd::Add(_))).collect();
        assert_eq!(kinds.len(), NodeKind::ALL.len() - 1);
        assert!(!kinds.contains(&Cmd::Add(NodeKind::Output)));
    }

    #[test]
    fn every_menu_item_id_parses() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        g.connect(a, b, 0).unwrap();
        let group = g.group_nodes(&[b], "Group").unwrap();
        let mut all = Vec::new();
        let menus = [canvas_menu(&ctx()), node_menu(&g, a, 1), node_menu(&g, group, 1), port_menu(&g, None, group, 0, false), port_menu(&g, Some(group), b, 0, false)];
        for m in &menus {
            walk(m, &mut all);
        }
        assert!(all.len() > 60);
        for e in all.iter().filter(|e| e.kind == Kind::Item) {
            assert!(parse(&e.id).is_some(), "{:?} has the id {:?}", e.label, e.id);
        }
        assert_eq!(parse("nonsense"), None);
        assert_eq!(parse("add:9999"), None);
        assert_eq!(parse("color:6"), None);
    }

    #[test]
    fn node_menu_of_a_plain_node_and_of_a_group() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        g.connect(a, b, 0).unwrap();
        let plain = node_menu(&g, b, 1);
        assert_eq!(labels(&plain), ["Rename…", "Add Input", "Add Output", "Bypass", "Group selection", "Copy", "Cut", "Save selection as recipe…", "Reset settings", "View this node", "Delete node", "Delete, keep connection"]);
        assert_eq!(&labels(&node_menu(&g, a, 1))[..2], ["Rename…", "Add Output"], "a Source has no intensity-map parameter");
        assert_eq!(find(&plain, "Bypass").shortcut, "Ctrl+D");
        assert_eq!(find(&plain, "Copy").shortcut, "Ctrl+C");
        assert_eq!(find(&plain, "Cut").shortcut, "Ctrl+X");
        assert_eq!(find(&plain, "Delete node").shortcut, "Del");
        assert_eq!(find(&plain, "Delete, keep connection").shortcut, "Backspace");
        g.set_bypassed(b, true);
        assert_eq!(find(&node_menu(&g, b, 1), "Enable").label, "Enable");

        let group = g.group_nodes(&[b], "Group").unwrap();
        let m = node_menu(&g, group, 1);
        assert_eq!(&labels(&m)[..5], ["Open group", "Ungroup", "Rename…", "Group colour", "Save group as custom node…"]);
        assert_eq!(find(&m, "Open group").shortcut, "Enter");
        assert_eq!(find(&m, "Ungroup").shortcut, "Ctrl+Shift+G");
        assert_eq!(find(&m, "Group colour").children.len(), GROUP_COLORS.len());
        assert_eq!(find(&m, "Save group as custom node…").kind, Kind::Item);
        assert!(m.iter().all(|e| e.label != "Reset settings"), "a group has no settings of its own");
        // Several boxes selected: the group cannot be saved on its own.
        assert_eq!(find(&node_menu(&g, group, 2), "Save group as custom node…").kind, Kind::Disabled);
    }

    #[test]
    fn tab_menus_offer_only_what_can_still_be_added() {
        let mut g = Graph::new();
        let e = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let d = g.add_node(NodeKind::DevelopTone, [0.0, 200.0]);
        let s = g.add_node(NodeKind::Source, [0.0, 400.0]);
        let x = g.add_node(NodeKind::Export, [0.0, 600.0]);
        assert_eq!(labels(&tab_menu(&g, e, false)), ["Exposure"]);
        assert_eq!(tab_menu(&g, e, false)[0].id, "expose-in:ev");
        assert_eq!(labels(&tab_menu(&g, d, false)).len(), 4, "Lights, Shadows, White, Black");
        assert!(tab_menu(&g, s, false).is_empty(), "a Source has nothing to expose");
        assert_eq!(labels(&tab_menu(&g, e, true)), ["Luma", "R", "G", "B", "A"]);
        assert!(tab_menu(&g, x, true).is_empty(), "Export has no image output");
        g.expose_parameter(e, "ev", rawgraph_core::PortType::Images).unwrap();
        g.expose_output(e, 0, "Luma").unwrap();
        assert!(tab_menu(&g, e, false).is_empty(), "already exposed");
        assert_eq!(labels(&tab_menu(&g, e, true)), ["R", "G", "B", "A"]);
        // The ids round-trip.
        assert_eq!(parse("expose-in:ev"), Some(Cmd::ExposeInput("ev".to_owned())));
        assert_eq!(parse("expose-out:R"), Some(Cmd::ExposeOutput("R".to_owned())));
        assert_eq!(parse("expose-out:Q"), None);
        assert_eq!(parse("expose-in:"), None);
        assert_eq!(parse("timing"), Some(Cmd::Timing));
        // The node menu holds the same rows as submenus.
        let m = node_menu(&g, d, 1);
        assert_eq!(find(&m, "Add Input").children.len(), 4);
        // A group box has no tabs.
        let grp = g.group_nodes(&[d], "G").unwrap();
        assert!(node_menu(&g, grp, 1).iter().all(|e| e.label != "Add Input" && e.label != "Add Output"));
    }

    #[test]
    fn the_debug_entry_switches_its_label() {
        let on = canvas_menu(&CanvasCtx { timing: true, ..CanvasCtx::default() });
        assert_eq!(find(&on, "Debug").children[0].label, "Hide per-node CPU timing");
        let off = canvas_menu(&CanvasCtx::default());
        assert_eq!(find(&off, "Debug").children[0].label, "Show per-node CPU timing");
        assert_eq!(find(&off, "Debug").children[0].id, "timing");
    }

    #[test]
    fn port_menus_follow_the_egui_rules() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        let c = g.add_node(NodeKind::Contrast, [600.0, 0.0]);
        g.connect(a, b, 0).unwrap();
        g.connect(b, c, 0).unwrap();
        // A built-in port at the top level offers nothing.
        assert!(port_menu(&g, None, b, 0, true).is_empty());
        assert!(port_menu(&g, None, b, 0, false).is_empty());
        let group = g.group_nodes(&[b], "Group").unwrap();
        // The group box's own ports can be removed.
        assert_eq!(labels(&port_menu(&g, None, group, 0, false)), ["Remove port"]);
        assert_eq!(labels(&port_menu(&g, None, group, 0, true)), ["Remove port"]);
        // Inside the group a port of an inner node can be exposed.
        assert_eq!(labels(&port_menu(&g, Some(group), b, 0, false)), ["Expose as group input"]);
        assert_eq!(labels(&port_menu(&g, Some(group), b, 0, true)), ["Expose as group output"]);
    }

    fn rows_of(entries: &[Entry]) -> Flat {
        flatten(entries)
    }

    fn nested() -> Vec<Entry> {
        vec![
            Entry::sub("A", vec![Entry::item("a1", "", "paste"), Entry::sub("B", vec![Entry::item("b1", "", "copy"), Entry::disabled("b2", ""), Entry::item("b3", "", "cut")])]),
            Entry::sep(),
            Entry::disabled("Off", "Ctrl+X"),
            Entry::item("Last", "Ctrl+L", "view"),
        ]
    }

    #[test]
    fn nested_submenus_become_one_flat_model() {
        let f = rows_of(&nested());
        // Panel order: top rows, then the panel of A, then the panel of B.
        let names: Vec<&str> = f.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(names, ["A", "", "Off", "Last", "a1", "B", "b1", "b2", "b3"]);
        let owner: Vec<i32> = f.rows.iter().map(|r| r.owner).collect();
        assert_eq!(owner, [-1, -1, -1, -1, 0, 0, 5, 5, 5]);
        let depth: Vec<i32> = f.rows.iter().map(|r| r.depth).collect();
        assert_eq!(depth, [0, 0, 0, 0, 1, 1, 2, 2, 2]);
        // Row heights: 24 per item, 9 per separator, 4px padding at both ends.
        assert_eq!(f.rows[0].y, 4.0);
        assert_eq!(f.rows[1].h, SEP_H);
        assert_eq!(f.rows[2].y, 4.0 + 24.0 + 9.0);
        assert_eq!(f.top_h, 4.0 + 24.0 + 9.0 + 24.0 + 24.0 + 4.0);
        assert_eq!(f.rows[0].child_h, 4.0 + 24.0 + 24.0 + 4.0);
        assert_eq!(f.rows[5].child_h, 4.0 + 3.0 * 24.0 + 4.0);
        // Keyboard links skip separators and disabled rows and wrap.
        assert_eq!((f.top_first, f.rows[0].next, f.rows[3].next, f.rows[0].prev), (0, 3, 0, 3));
        assert_eq!((f.rows[0].first_child, f.rows[5].first_child), (4, 6));
        assert_eq!((f.rows[6].next, f.rows[8].next, f.rows[6].prev), (8, 6, 8));
        assert_eq!(f.rows[2].next, -1, "disabled rows are not selectable");
        assert_eq!(f.rows[2].kind, Kind::Disabled);
    }

    #[test]
    fn submenus_stop_at_the_depth_limit_and_empty_ones_are_greyed() {
        let deep = vec![Entry::sub("1", vec![Entry::sub("2", vec![Entry::sub("3", vec![Entry::item("x", "", "copy")])])])];
        let f = flatten(&deep);
        assert_eq!(f.rows.iter().map(|r| r.depth).max(), Some(MAX_DEPTH - 1));
        let third = f.rows.iter().find(|r| r.label == "3").unwrap();
        assert_eq!(third.kind, Kind::Disabled, "a fourth panel would not open");
        assert_eq!(Entry::sub("Empty", vec![]).kind, Kind::Disabled);
        assert_eq!(Entry::sub("Only a line", vec![Entry::sep()]).kind, Kind::Disabled);
    }

    #[test]
    fn stray_separators_are_dropped() {
        let f = flatten(&[Entry::sep(), Entry::item("a", "", "copy"), Entry::sep(), Entry::sep(), Entry::item("b", "", "cut"), Entry::sep()]);
        let kinds: Vec<Kind> = f.rows.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, [Kind::Item, Kind::Separator, Kind::Item]);
    }

    #[test]
    fn the_canvas_menu_lists_the_grain_and_vignette_groups_under_effects() {
        let menu = canvas_menu(&CanvasCtx::default());
        let add = find(&menu, "Add node");
        let effects = find(&add.children, "Effects");
        for (label, id) in [("Grain (group)", "add-grain"), ("Vignette (group)", "add-vignette"), ("Liquify (group)", "add-liquify")] {
            assert_eq!(find(&effects.children, label).id, id);
        }
        assert_eq!(parse("add-grain"), Some(Cmd::AddPreset(crate::graph_view::Preset::Grain)));
        assert_eq!(parse("add-vignette"), Some(Cmd::AddPreset(crate::graph_view::Preset::Vignette)));
    }

    #[test]
    fn typing_a_letter_in_the_canvas_menu_starts_the_search() {
        assert_eq!(typed_query("e", true), Some("e".to_owned()));
        assert_eq!(typed_query("7", true), Some("7".to_owned()));
        assert_eq!(typed_query("e", false), None, "node and port menus keep their keys");
        assert_eq!(typed_query(" ", true), None);
        assert_eq!(typed_query("\n", true), None);
        assert_eq!(typed_query("\u{f700}", true), None, "arrow keys are not letters");
        assert_eq!(typed_query("ab", true), None);
        assert_eq!(typed_query("", true), None);
    }

    #[test]
    fn the_empty_search_list_is_grouped_by_category() {
        let mut g = Graph::new();
        g.add_node(NodeKind::Source, [0.0, 0.0]);
        let mut list = crate::graph_view::search_choices(&g, "", None, None, None, &[("Warm".to_owned(), "Warm".to_owned())]);
        group_by_category(&mut list);
        let cats: Vec<&str> = list.iter().map(|c| c.category()).collect();
        let mut seen: Vec<&str> = Vec::new();
        for c in &cats {
            if seen.last() != Some(c) {
                assert!(!seen.contains(c), "{c} appears in two runs");
                seen.push(*c);
            }
        }
        assert_eq!(cats.last(), Some(&"Custom nodes"));
        let first_develop = list.iter().position(|c| c.category() == "Develop").unwrap();
        assert_eq!(list[first_develop], Choice::DevelopGroup);
    }
}
