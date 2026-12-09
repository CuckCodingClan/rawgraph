//! Node graph editor painted directly on `rawgraph_core::Graph`.
//!
//! The graph is the single source of truth: node positions live in
//! `Node::pos`, selection and the viewed node in the [`Session`]. The editor
//! never keeps a second model of the graph.

use std::collections::HashMap;

use eframe::egui::{
    self, epaint::CubicBezierShape, Align2, Color32, CornerRadius, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke,
    StrokeKind, Vec2,
};
use rawgraph_core::{End, Graph, ImageId, Mode, Node, NodeId, NodeKind, PortType};

use crate::groups::{all_rows, box_row_count, limit_rows, parameter_row, MAX_BOX_ROWS};
use crate::selection::{band_hits, NodeSelection};
use crate::session::Session;
use crate::status::Status;

mod editing;
mod groups_ui;
pub use editing::{EditOp, PER_IMAGE_NOTE};
pub use groups_ui::GroupState;
use editing::{cached_list, Band, EditState};

// Geometry in graph units (one unit is one point at zoom 1).
pub const NODE_W: f32 = 196.0;
const TITLE_H: f32 = 26.0;
const ROW_H: f32 = 21.0;
const PARAM_H: f32 = 16.0;
const PAD: f32 = 8.0;
const PORT_R: f32 = 5.5;
const TAB_SIZE: f32 = 16.0;
const TAB_INSET: f32 = 6.0;
const TITLE_GAP: f32 = 4.0;
const TAB_INPUT: Color32 = Color32::from_rgb(58, 120, 190);
const TAB_OUTPUT: Color32 = Color32::from_rgb(180, 70, 74);

pub const COLOR_IMAGES: Color32 = Color32::from_rgb(92, 165, 240);
const COLOR_SELECTED: Color32 = Color32::from_rgb(255, 210, 90);
const COLOR_WARN: Color32 = Color32::from_rgb(255, 176, 40);
const COLOR_INSERT: Color32 = Color32::from_rgb(120, 230, 140);
const INSERT_SNAP_POINTS: f32 = 6.0;

pub fn port_color(ty: PortType) -> Color32 {
    match ty {
        PortType::Images => COLOR_IMAGES,
    }
}

/// Title colour of a node box, by category (Source and Output stand out).
fn title_color(kind: NodeKind) -> Color32 {
    match kind {
        NodeKind::Source | NodeKind::LiveCapture => return Color32::from_rgb(52, 104, 70),
        NodeKind::Output => return Color32::from_rgb(130, 56, 56),
        NodeKind::Export => return Color32::from_rgb(120, 62, 96),
        NodeKind::Layer => return Color32::from_rgb(36, 112, 126),
        _ => {}
    }
    category_color(kind.category())
}

pub fn category_color(category: &str) -> Color32 {
    match category {
        "Develop" => Color32::from_rgb(146, 88, 40),
        "Tone" => Color32::from_rgb(52, 82, 130),
        "Colour" => Color32::from_rgb(120, 64, 118),
        "Detail" => Color32::from_rgb(98, 66, 128),
        "Geometry" => Color32::from_rgb(56, 108, 92),
        "Effects" => Color32::from_rgb(100, 84, 56),
        "Collection" => Color32::from_rgb(40, 110, 104),
        "Generators" => Color32::from_rgb(128, 90, 34),
        "Structure" => groups_ui::GROUP_COLOR,
        _ => Color32::from_rgb(70, 76, 90),
    }
}

/// Categories in the order of the add-node menu and the Tab search.
pub const CATEGORY_ORDER: [&str; 9] = ["Input/Output", "Develop", "Tone", "Colour", "Detail", "Geometry", "Effects", "Collection", "Generators"];

/// Groups of the add-node menu and the Tab search: every node kind once, by
/// `NodeKind::category()`, categories in `CATEGORY_ORDER`, kinds in their
/// declaration order. Categories without kinds are left out.
pub fn node_groups() -> Vec<(&'static str, Vec<NodeKind>)> {
    let mut groups: Vec<(&'static str, Vec<NodeKind>)> = CATEGORY_ORDER.iter().map(|c| (*c, Vec::new())).collect();
    for kind in NodeKind::ALL {
        if kind == NodeKind::Output { continue; }
        let cat = kind.category();
        match groups.iter_mut().find(|(c, _)| *c == cat) {
            Some((_, kinds)) => kinds.push(kind),
            // A category this build does not know about still gets a menu.
            None => groups.push((cat, vec![kind])),
        }
    }
    groups.retain(|(_, kinds)| !kinds.is_empty());
    groups
}

/// Group name of a node kind.
pub fn group_of(kind: NodeKind) -> &'static str {
    kind.category()
}

const COUNT_H: f32 = 15.0;

/// Rows a group box shows: (label, value) of each published parameter, and of each setting of a
/// published node that differs from its default.
pub fn group_rows(graph: &Graph, node: &Node, image: ImageId) -> Vec<(String, String)> {
    let Some(g) = node.group() else { return Vec::new() };
    g.published
        .iter()
        .flat_map(|p| {
            let Some(inner) = graph.node(p.node) else { return Vec::new() };
            match &p.param {
                Some(param) => inner.kind.param_spec(param).map(|spec| (p.label.clone(), parameter_row(inner, image, spec).value)).into_iter().collect(),
                None => inner.kind.params().iter()
                    .filter(|spec| (inner.param(spec.name, image) - spec.default).abs() > 1e-6)
                    .map(|spec| (spec.label.to_owned(), parameter_row(inner, image, spec).value))
                    .collect(),
            }
        })
        .take(MAX_BOX_ROWS)
        .collect()
}

/// Number of parameter summary rows in the node box (at most four, plus a
/// "... +n" row when more parameters exist).
fn summary_row_count(kind: NodeKind) -> usize {
    if kind == NodeKind::MetadataFilter || kind == NodeKind::Export {
        2
    } else if kind == NodeKind::Layer {
        1
    } else if kind == NodeKind::ColorWheels {
        crate::groups::WHEELS.len()
    } else {
        box_row_count(kind)
    }
}

fn compact(v: f32) -> String {
    if (v - v.round()).abs() < 1e-3 {
        format!("{v:.0}")
    } else {
        format!("{v:.2}")
    }
}

/// Rows shown in the node box for `image`: (label, value). Choices appear by
/// their label, toggles as on/off.
pub fn summary_rows(node: &rawgraph_core::Node, image: ImageId) -> Vec<(String, String)> {
    if node.kind == NodeKind::MetadataFilter {
        let measure = node.choice("measure", image);
        if measure == rawgraph_core::Measure::Keyword as usize {
            let text = match node.data(image) {
                Some(rawgraph_core::NodeData::Keyword(t)) if !t.is_empty() => format!("\"{t}\""),
                _ => "any keyword".to_owned(),
            };
            let op = ["contains", "does not contain"].get(node.choice("keyword_op", image)).copied().unwrap_or("contains");
            return vec![("Keyword".to_owned(), format!("{op} {text}")), (String::new(), if node.toggle("invert", image) { "inverted".to_owned() } else { String::new() })];
        }
        let name = ["ISO", "Shutter", "Aperture", "EV100", "Flash"].get(measure).copied().unwrap_or("Value");
        let (lo, hi) = (node.param("min", image), node.param("max", image));
        let lo_t = if lo <= 0.0 { "0".to_owned() } else { compact(lo) };
        let hi_t = if hi >= 1_000_000.0 { "max".to_owned() } else { compact(hi) };
        let mut note = Vec::new();
        if node.toggle("invert", image) {
            note.push("inverted");
        }
        note.push(if node.choice("missing", image) == 1 { "missing: include" } else { "missing: exclude" });
        return vec![(name.to_owned(), format!("{lo_t} ... {hi_t}")), (String::new(), note.join(", "))];
    }
    if node.kind == NodeKind::ColorWheels {
        return crate::groups::wheels_rows(node, image).into_iter().filter(|r| r.changed).map(|r| (r.label, r.value)).collect();
    }
    // Exposed parameters always occupy the first summary rows, in stable port
    // order, regardless of the current image or which slider values changed.
    let mut rows: Vec<_> = node.exposed_inputs().iter().flatten()
        .map(|input| match node.kind.param_spec(&input.parameter) {
            Some(spec) => parameter_row(node, image, spec),
            // Vector inputs such as Filter direction have no slider: show the port's own label.
            None => crate::groups::Row { key: None, label: Graph::parameter_input_label(node.kind, &input.parameter).unwrap_or(&input.parameter).to_owned(), value: "image".to_owned(), changed: true },
        })
        .collect();
    let max = MAX_BOX_ROWS.saturating_sub(rows.len());
    let other = all_rows(node, image).into_iter()
        .filter(|row| row.changed && !rows.iter().any(|exposed| exposed.key == row.key))
        .collect();
    rows.extend(limit_rows(other, max));
    rows.into_iter().map(|r| (r.label, r.value)).collect()
}

/// The rows of a node box: like [`summary_rows`], but a Source shows its folder, a Layer a compact
/// summary of its layers and an Export node its format and folder (these need more than the
/// node's own values).
pub fn box_rows(graph: &Graph, node: &rawgraph_core::Node, image: ImageId) -> Vec<(String, String)> {
    match node.kind {
        NodeKind::Group => group_rows(graph, node, image),
        NodeKind::Source => vec![("Folder".to_owned(), crate::export::elide_middle(&crate::node_ui::source_label(node), 20))],
        NodeKind::Layer => vec![(String::new(), crate::node_ui::layer_summary(graph, node))],
        NodeKind::Export => crate::node_ui::export_box_rows(node, image).into_iter().map(|(l, v)| (l, crate::export::elide_middle(&v, 20))).collect(),
        _ => summary_rows(node, image),
    }
}

/// Size of a node in graph units.
pub fn node_size(kind: NodeKind) -> Vec2 {
    let rows = port_rows(kind) as f32;
    let params = summary_row_count(kind) as f32;
    let param_block = if params > 0.0 { params * PARAM_H + 4.0 } else { 0.0 };
    let count = COUNT_H;
    Vec2::new(NODE_W, TITLE_H + 6.0 + rows * ROW_H + param_block + count + PAD)
}

/// Port rows of the box: the larger of the input and output counts (at least one).
pub fn port_rows(kind: NodeKind) -> usize {
    kind.inputs().len().max(kind.outputs().len()).max(1)
}

fn node_port_rows(node: &rawgraph_core::Node) -> usize {
    if let Some(g) = node.group() {
        return g.inputs.len().max(g.outputs.len()).max(1);
    }
    node.builtin_input_len().max(node.kind.outputs().len() + node.exposed_outputs().len()).max(1)
}

#[cfg(test)]
fn record_port_control(response: &egui::Response, id: NodeId, name: &'static str) {
    response.ctx.data_mut(|data| data.insert_temp(egui::Id::unique(("port_control", id, name)), response.rect));
}

/// The macro list of the add-node menu, read again when the cached one is older than a moment.
fn cached_macros(slot: &mut Option<(std::time::Instant, Vec<crate::macros::MacroInfo>)>, dir: Option<&std::path::Path>) -> Vec<crate::macros::MacroInfo> {
    match dir {
        Some(dir) => groups_ui::cached_macro_list(slot, dir),
        None => Vec::new(),
    }
}

fn input_menu(ui: &mut egui::Ui, node: &rawgraph_core::Node, id: NodeId, actions: &mut Vec<Action>) {
    for &parameter in Graph::supported_parameter_inputs(node.kind) {
        if node.exposed_inputs().iter().flatten().any(|p| p.parameter == parameter) { continue; }
        let label = Graph::parameter_input_label(node.kind, parameter).unwrap();
        let hint = if parameter == "direction" { "Use linear RGB as an encoded Motion Blur direction" }
            else { "Scale this slider per pixel by luminance: black = no effect, white = the slider value" };
        let response = ui.button(label).on_hover_text(hint);
        #[cfg(test)] record_port_control(&response, id, "input_item");
        if response.clicked() { actions.push(Action::ExposeInput(id, parameter)); ui.close(); }
    }
}

fn output_menu(ui: &mut egui::Ui, node: &rawgraph_core::Node, id: NodeId, actions: &mut Vec<Action>) {
    if let Some(source) = node.kind.outputs().iter().position(|p| p.ty == PortType::Images) {
        for label in ["Luma", "R", "G", "B", "A"] {
            if node.exposed_outputs().iter().flatten().any(|p| p.label == label) { continue; }
            let response = ui.button(label);
            #[cfg(test)] if label == "Luma" { record_port_control(&response, id, "output_item"); }
            if response.clicked() { actions.push(Action::ExposeOutput(id, source, label)); ui.close(); }
        }
    }
}

fn has_input_tab(kind: NodeKind) -> bool {
    !Graph::supported_parameter_inputs(kind).is_empty()
}

fn has_output_tab(kind: NodeKind) -> bool {
    kind.outputs().iter().any(|p| p.ty == PortType::Images)
}

fn exposed_port_menus(ui: &mut egui::Ui, node: &rawgraph_core::Node, id: NodeId, actions: &mut Vec<Action>) {
    if has_input_tab(node.kind) {
        ui.menu_button("Add Input", |ui| input_menu(ui, node, id, actions));
    }
    if has_output_tab(node.kind) {
        ui.menu_button("Add Output", |ui| output_menu(ui, node, id, actions));
    }
}

fn actual_node_size(node: &Node) -> Vec2 {
    if let Some(g) = node.group() {
        let rows = g.published.len().clamp(0, MAX_BOX_ROWS);
        let params = if rows > 0 { rows as f32 * PARAM_H + 4.0 } else { 0.0 };
        return Vec2::new(NODE_W, TITLE_H + 6.0 + node_port_rows(node) as f32 * ROW_H + params + COUNT_H + PAD);
    }
    let extra_port_rows = node_port_rows(node) - port_rows(node.kind);
    let extra_param_rows = node.exposed_inputs().iter().flatten().count().saturating_sub(MAX_BOX_ROWS);
    node_size(node.kind) + Vec2::new(0.0, extra_port_rows as f32 * ROW_H + extra_param_rows as f32 * PARAM_H)
}

fn parameter_row_y(node: &Node, row: usize) -> f32 {
    TITLE_H + 6.0 + node_port_rows(node) as f32 * ROW_H + 4.0 + (row as f32 + 0.5) * PARAM_H
}

fn builtin_input_port(pos: [f32; 2], port: usize) -> Pos2 {
    Pos2::new(pos[0], pos[1] + TITLE_H + 6.0 + port as f32 * ROW_H + ROW_H / 2.0)
}

/// Centre of an input in graph units, including parameter inputs on summary rows.
fn input_port(node: &Node, port: usize) -> Pos2 {
    if node.group().is_some() {
        return builtin_input_port(node.pos, port);
    }
    if let Some(i) = port.checked_sub(node.builtin_input_len()) {
        // Removed inputs leave holes in their port indices, not in the layout.
        let row = node.exposed_inputs()[..i].iter().flatten().count();
        Pos2::new(node.pos[0], node.pos[1] + parameter_row_y(node, row))
    } else {
        builtin_input_port(node.pos, port)
    }
}

/// Centre of output port `port`, in graph units.
pub fn output_port(pos: [f32; 2], port: usize) -> Pos2 {
    Pos2::new(pos[0] + NODE_W, pos[1] + TITLE_H + 6.0 + port as f32 * ROW_H + ROW_H / 2.0)
}

struct TitleBar {
    rect: Rect,
    input: Option<Rect>,
    output: Option<Rect>,
    mode: Option<Rect>,
    count: Option<Rect>,
    warning: Option<Rect>,
    text: Rect,
}

impl TitleBar {
    fn new(node: &Node, node_rect: Rect, zoom: f32, has_warning: bool, inside_group: bool) -> Self {
        let rect = Rect::from_min_size(node_rect.min, Vec2::new(node_rect.width(), TITLE_H * zoom));
        let cy = rect.center().y;
        let side = TAB_SIZE * zoom;
        let gap = TITLE_GAP * zoom;
        let left = rect.left() + TAB_INSET * zoom;
        let mut right = rect.right() - TAB_INSET * zoom;
        let input = has_input_tab(node.kind)
            .then(|| Rect::from_min_size(Pos2::new(left, cy - side / 2.0), Vec2::splat(side)));
        let mut reserve = |width: f32| {
            let badge = Rect::from_min_size(Pos2::new(right - width, cy - side / 2.0), Vec2::new(width, side));
            right = badge.left() - gap;
            badge
        };
        let output = has_output_tab(node.kind).then(|| reserve(side));
        let show_mode = !inside_group && zoom >= 0.5 && !node.kind.params().is_empty();
        let mode = show_mode.then(|| reserve(side));
        let count = (show_mode && node.mode == Mode::Individual).then(|| {
            let digits = node.individual_count().to_string().len() as f32;
            reserve((10.0 + 6.5 * digits) * zoom)
        });
        let warning = (zoom >= 0.5 && has_warning).then(|| reserve(side));
        let text = Rect::from_min_max(
            Pos2::new(input.map_or(left, |tab| tab.right() + gap), rect.top()),
            Pos2::new(right, rect.bottom()),
        );
        Self { rect, input, output, mode, count, warning, text }
    }
}

/// Graph <-> screen mapping: `screen = origin + pan + graph * zoom`.
#[derive(Clone, Copy, Debug)]
pub struct Xform {
    pub origin: Pos2,
    pub pan: Vec2,
    pub zoom: f32,
}

impl Xform {
    pub fn to_screen(self, p: Pos2) -> Pos2 {
        self.origin + self.pan + p.to_vec2() * self.zoom
    }

    pub fn to_graph(self, p: Pos2) -> Pos2 {
        ((p - self.origin - self.pan) / self.zoom).to_pos2()
    }

    /// Zooms to `new_zoom` keeping the graph point under `cursor` fixed.
    pub fn zoom_at(&mut self, cursor: Pos2, new_zoom: f32) {
        let g = self.to_graph(cursor);
        self.zoom = new_zoom;
        self.pan = cursor - self.origin - g.to_vec2() * new_zoom;
    }
}

#[derive(Clone, Copy)]
enum ConnDrag {
    /// Dragging from an output port towards an input.
    FromOutput(NodeId, usize, Option<rawgraph_core::graph::Edge>),
    /// Dragging from an unconnected input towards an output.
    FromInput { node: NodeId, port: usize },
}

struct Search {
    graph_pos: [f32; 2],
    screen_pos: Pos2,
    query: String,
    selected: usize,

    connection: Option<ConnDrag>,
    splice: Option<rawgraph_core::graph::Edge>,
}

pub struct GraphEditor {
    pan: Vec2,
    zoom: f32,
    frame_all_pending: bool,
    /// Frames to wait before fitting, so panel sizes have settled.
    frame_all_delay: u8,
    /// The view was framed automatically and the user has not moved it since: it
    /// is framed again when the editor's size changes (window or panel resized).
    auto_framed: bool,
    framed_size: Vec2,
    conn: Option<ConnDrag>,
    search: Option<Search>,
    selected_wire: Option<rawgraph_core::graph::Edge>,
    wire_pos: Pos2,
    menu_graph_pos: [f32; 2],
    /// True while the pointer is over the editor (the app uses it for Tab).
    pub hovered: bool,
    /// Set by the app when Tab was pressed over the editor.
    pub open_search: bool,
    /// Copy and paste go through the system clipboard (off in screenshot runs and tests).
    pub use_system_clipboard: bool,
    last_copy: Option<String>,
    recipes_dir: Option<std::path::PathBuf>,
    manage_open: bool,
    edit: EditState,
    /// Debug > Per-node CPU timing: the last profiled preview, drawn under each node.
    pub timings: Option<NodeTimings>,
    /// Open groups, pan per level, and the group prompts.
    pub groups: GroupState,
}

/// Per-node CPU timing of the last profiled preview, for the on-node debug labels.
#[derive(Clone, Debug, Default)]
pub struct NodeTimings {
    pub rows: HashMap<NodeId, rawgraph_engine::NodeTiming>,
    pub total: std::time::Duration,
    /// The pointwise tail ran batched on the GPU, so those nodes have no CPU time.
    pub gpu_tail: bool,
}

impl NodeTimings {
    pub fn new(rows: &[rawgraph_engine::NodeTiming], gpu_tail: bool) -> Self {
        Self { total: rows.iter().map(|r| r.cpu).sum(), rows: rows.iter().map(|r| (r.node, r.clone())).collect(), gpu_tail }
    }

    /// Label, colour and hover text for one node, or None if it has no timing.
    fn label(&self, id: NodeId) -> Option<(String, Color32, String)> {
        let r = self.rows.get(&id)?;
        let ms = r.cpu.as_secs_f64() * 1000.0;
        let share = if self.total.is_zero() { 0.0 } else { r.cpu.as_secs_f64() / self.total.as_secs_f64() };
        let text = if r.computed == 0 && r.cache_hits > 0 { "cached".to_owned() } else if ms < 10.0 { format!("{ms:.1} ms") } else { format!("{ms:.0} ms") };
        let color = if r.computed == 0 { Color32::from_gray(120) }
            else if share >= 0.5 { Color32::from_rgb(235, 110, 95) }
            else if share >= 0.2 { Color32::from_rgb(230, 180, 90) }
            else { Color32::from_gray(185) };
        let mut tip = format!("{ms:.3} ms exclusive CPU time ({:.0} % of this preview), {} computed, {} cache hits", share * 100.0, r.computed, r.cache_hits);
        if self.gpu_tail { tip.push_str("\nThe tail (pointwise and neighbourhood operations) ran on the GPU; those nodes have no CPU time here."); }
        Some((text, color, tip))
    }
}

/// How a node takes part in the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sel {
    No,
    Member,
    /// The node selected last; the inspector shows it.
    Primary,
}

impl Default for GraphEditor {
    fn default() -> Self {
        Self {
            pan: Vec2::ZERO,
            zoom: DEFAULT_GRAPH_ZOOM,
            frame_all_pending: true,
            frame_all_delay: 2,
            auto_framed: false,
            framed_size: Vec2::ZERO,
            conn: None,
            search: None,
            selected_wire: None,
            wire_pos: Pos2::ZERO,
            menu_graph_pos: [0.0, 0.0],
            hovered: false,
            open_search: false,
            use_system_clipboard: true,
            last_copy: None,
            recipes_dir: None,
            manage_open: false,
            edit: EditState::default(),
            timings: None,
            groups: GroupState::default(),
        }
    }
}

/// Graph-space bounding rectangle of all nodes.
pub fn bounds(graph: &Graph) -> Option<Rect> {
    bounds_in(graph, None)
}

/// Graph-space bounding rectangle of the nodes shown at one level (`None`: the top level).
pub fn bounds_in(graph: &Graph, level: Option<NodeId>) -> Option<Rect> {
    let mut rect: Option<Rect> = None;
    for n in graph.children(level).into_iter().filter_map(|id| graph.node(id)) {
        let r = Rect::from_min_size(Pos2::new(n.pos[0], n.pos[1]), actual_node_size(n));
        rect = Some(rect.map_or(r, |acc| acc.union(r)));
    }
    rect
}

/// The normal canvas scale, matching the old graph at roughly 77% zoom.
const DEFAULT_GRAPH_ZOOM: f32 = 0.77;
/// Automatic framing stops here on crowded canvases instead of shrinking without limit.
const MIN_READABLE_ZOOM: f32 = 0.72;
const FRAME_MARGIN: f32 = 36.0;

/// Pan and zoom that show `content` in `viewport` (pan is relative to the
/// viewport's top-left corner). The zoom fits everything when that stays
/// readable; otherwise it stops at [`MIN_READABLE_ZOOM`] and the pan keeps
/// `focus` (the selected node, or the left end of the graph) in view, so the
/// user scrolls instead of squinting.
pub fn fit_view(content: Rect, viewport: Rect, focus: Option<Rect>) -> (Vec2, f32) {
    let avail = (viewport.size() - Vec2::splat(2.0 * FRAME_MARGIN)).max(Vec2::splat(40.0));
    let fit = (avail.x / content.width().max(1.0)).min(avail.y / content.height().max(1.0));
    let zoom = fit.clamp(MIN_READABLE_ZOOM, DEFAULT_GRAPH_ZOOM);
    let vp = viewport.size();
    let axis = |vp: f32, c_min: f32, c_max: f32, f: Option<(f32, f32)>| -> f32 {
        let size = (c_max - c_min) * zoom;
        if size + 2.0 * FRAME_MARGIN <= vp {
            return vp * 0.5 - (c_min + c_max) * 0.5 * zoom;
        }
        // Content wider than the viewport: leftmost pan shows the content's
        // start, rightmost its end; the focus decides in between.
        let start = FRAME_MARGIN - c_min * zoom;
        let end = vp - FRAME_MARGIN - c_max * zoom;
        match f {
            Some((f_min, f_max)) => (vp * 0.5 - (f_min + f_max) * 0.5 * zoom).clamp(end, start),
            None => start,
        }
    };
    let focus = focus.unwrap_or(Rect::from_min_size(content.min, Vec2::new(NODE_W, 1.0)));
    let pan = Vec2::new(
        axis(vp.x, content.min.x, content.max.x, Some((focus.min.x, focus.max.x))),
        axis(vp.y, content.min.y, content.max.y, Some((focus.min.y, focus.max.y))),
    );
    (pan, zoom)
}

// egui-winit's viewport inner rect is in screen points, using the same
// pixels_per_point (native DPI * egui zoom) as the canvas.
#[cfg(any(windows, test))]
fn screen_to_canvas(screen_px: [i32; 2], pixels_per_point: f32, inner: Rect, canvas: Rect) -> Option<Pos2> {
    if !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
        return None;
    }
    let screen = Pos2::new(screen_px[0] as f32, screen_px[1] as f32) / pixels_per_point;
    if !inner.contains(screen) {
        return None;
    }
    let local = (screen - inner.min).to_pos2();
    canvas.contains(local).then_some(local)
}

// Tests drive the hover with egui's pointer, not the OS cursor.
#[cfg(test)]
fn native_drop_pos(ctx: &egui::Context, canvas: Rect) -> Option<Pos2> {
    ctx.input(|i| i.pointer.hover_pos()).filter(|p| canvas.contains(*p))
}

#[cfg(all(windows, not(test)))]
fn native_drop_pos(ctx: &egui::Context, canvas: Rect) -> Option<Pos2> {
    use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: point is writable, and GetCursorPos only fills it synchronously.
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return None;
    }
    let inner = ctx.input(|i| i.viewport().inner_rect)?;
    screen_to_canvas([point.x, point.y], ctx.pixels_per_point(), inner, canvas)
}

#[cfg(all(not(windows), not(test)))]
fn native_drop_pos(ctx: &egui::Context, canvas: Rect) -> Option<Pos2> {
    ctx.input(|i| i.pointer.hover_pos()).filter(|p| canvas.contains(*p))
}

// Reach of the folder-drop autoconnect, in graph units (~0.6 of a card width, 2.5x the old 48),
// measured from the ghost's output. Graph units scale with zoom like the cards do, so the reach
// stays the same fraction of a card at every zoom. Group inputs are resolved by input_edge.
const FOLDER_SNAP_UNITS: f32 = 120.0;
fn folder_target(graph: &Graph, level: Option<NodeId>, pos: Pos2, xf: Xform) -> Option<(NodeId, usize)> {
    let source = xf.to_screen(output_port([pos.x, pos.y], 0));
    let reach = FOLDER_SNAP_UNITS * xf.zoom;
    graph.children(level).into_iter().filter_map(|id| graph.node(id)).flat_map(|node| {
        (0..node.input_len())
            .filter(move |&port| node.input_type(port) == Some(PortType::Images)
                && (graph.input_edge(node.id, port).is_none() || graph.input_accepts_multiple(node.id, port)))
            .map(move |port| ((node.id, port), source.distance(xf.to_screen(input_port(node, port)))))
    }).filter(|(_, distance)| *distance <= reach)
        .min_by(|a, b| a.1.total_cmp(&b.1)).map(|(target, _)| target)
}

fn add_dropped_folders(session: &mut Session, pos: Pos2, paths: &[std::path::PathBuf], level: Option<NodeId>, xf: Xform) {
    let target = folder_target(&session.project.graph, level, pos, xf);
    for (i, path) in paths.iter().enumerate() {
        let id = session.project.graph.add_node(NodeKind::Source, [pos.x, pos.y + i as f32 * 160.0]);
        crate::node_ui::set_source_folder(&mut session.project.graph, id, Some(path.to_string_lossy().into_owned()));
        if let Some(group) = level { let _ = session.project.graph.adopt(group, &[id]); }
        if i == 0 {
            if let Some((node, port)) = target {
                let _ = session.project.graph.connect_ports(id, 0, node, port);
            }
        }
        session.set_node_selection(NodeSelection::single(id));
    }
    session.dirty = true;
}

impl GraphEditor {
    pub fn request_frame_all(&mut self) {
        self.frame_all_pending = true;
        self.frame_all_delay = 2;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, session: &mut Session, status: &mut Status) {
        let rect = ui.available_rect_before_wrap();
        let bg = ui.allocate_rect(rect, Sense::click_and_drag());
        bg.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, true, "Node graph editor"));
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::from_rgb(26, 28, 32));

        self.groups.reconcile(&session.project.graph);
        self.enter_level_if_changed(session);
        let level = self.groups.level();
        let visible: Vec<NodeId> = session.project.graph.children(level);
        let stubs = level.map(|l| groups_ui::stubs_for(&session.project.graph, l));

        if self.auto_framed && !self.frame_all_pending && (rect.size() - self.framed_size).abs().max_elem() > 2.0 {
            self.request_frame_all();
        }
        if self.frame_all_pending && self.frame_all_delay > 0 {
            self.frame_all_delay -= 1;
            ui.ctx().request_repaint();
        } else if self.frame_all_pending && rect.width() > 120.0 && rect.height() > 80.0 {
            if let Some(b) = bounds_in(&session.project.graph, level).map(|b| stubs.map_or(b, |s| b.union(s.in_rect()).union(s.out_rect()))).or_else(|| stubs.map(|s| s.in_rect().union(s.out_rect()))) {
                let focus = session
                    .selected_node
                    .and_then(|id| session.project.graph.node(id))
                    .map(|n| Rect::from_min_size(Pos2::new(n.pos[0], n.pos[1]), actual_node_size(n)));
                let (pan, zoom) = fit_view(b, Rect::from_min_size(Pos2::ZERO, rect.size()), focus);
                self.pan = pan;
                self.zoom = zoom;
                self.auto_framed = true;
                self.framed_size = rect.size();
            }
            self.frame_all_pending = false;
        }

        let ctx = ui.ctx().clone();
        let pointer = ctx.input(|i| i.pointer.hover_pos());
        self.hovered = pointer.is_some_and(|p| rect.contains(p));
        // Windows OLE drops do not carry a cursor position through winit. Query
        // the cursor only for an actual drop; never import outside the canvas.
        let has_drop = ctx.input(|i| !i.raw.dropped_files.is_empty());
        if let Some(pos) = has_drop.then(|| native_drop_pos(&ctx, rect)).flatten() {
            let paths = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path()).filter(|p| p.is_dir()).map(|p| p.to_owned()).collect::<Vec<_>>());
            if !paths.is_empty() {
                if session.demo {
                    status.error("Create or open a project before dropping folders into the graph");
                } else {
                    let xf = Xform { origin: rect.min, pan: self.pan, zoom: self.zoom };
                    let graph_pos = xf.to_graph(pos);
                    add_dropped_folders(session, graph_pos, &paths, level, xf);
                    status.info(format!("Added {} Source node(s)", paths.len()));
                }
            }
        }
        let typing = ctx.egui_wants_keyboard_input();
        let space = ctx.input(|i| i.key_down(Key::Space)) && !typing;

        // Navigation: middle-drag or Space+drag pans, scroll pans, Ctrl+scroll zooms.
        if self.hovered {
            let (scroll, zoom_delta, middle, primary, delta) = ctx.input(|i| {
                (
                    i.smooth_scroll_delta,
                    i.zoom_delta(),
                    i.pointer.middle_down(),
                    i.pointer.primary_down(),
                    i.pointer.delta(),
                )
            });
            if middle || (space && primary) {
                self.pan += delta;
                self.auto_framed = false;
            }
            if scroll != Vec2::ZERO {
                self.pan += scroll;
                self.auto_framed = false;
            }
            if (zoom_delta - 1.0).abs() > 1e-4 {
                self.auto_framed = false;
                if let Some(c) = pointer {
                    let mut x = Xform { origin: rect.min, pan: self.pan, zoom: self.zoom };
                    x.zoom_at(c, (self.zoom * zoom_delta).clamp(0.2, 3.0));
                    self.pan = x.pan;
                    self.zoom = x.zoom;
                }
            }
            if self.open_search {
                self.open_search = false;
                if let Some(c) = pointer {
                    let x = Xform { origin: rect.min, pan: self.pan, zoom: self.zoom };
                    let g = x.to_graph(c);
                    self.search = Some(Search { graph_pos: [g.x, g.y], screen_pos: c, query: String::new(), selected: 0, connection: None, splice: None });
                }
            }
        }
        self.open_search = false;
        let xf = Xform { origin: rect.min, pan: self.pan, zoom: self.zoom };
        session.reconcile_selection();
        // Buttons and the canvas may take egui keyboard focus too; that is not
        // text editing. Only accept clipboard events for this graph or no focus.
        let focused = ctx.memory(|m| m.focused());
        let graph_focus = !crate::dropdown::menu_has_keyboard(&ctx) && (focused.is_none() || focused == Some(bg.id) || session.project.graph.nodes().any(|n| {
            focused == Some(ui.scope_id().with(("node", n.id.0)))
                || (0..n.input_len()).any(|i| focused == Some(ui.scope_id().with(("in", n.id.0, i))))
                || (0..n.output_len()).any(|i| focused == Some(ui.scope_id().with(("out", n.id.0, i))))
        }));
        if graph_focus && self.search.is_none() && !session.node_sel.is_empty()
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::NONE, Key::Backspace))
        {
            if let Err(reason) = session.delete_selected() { status.error(reason); }
        }
        self.run_edit_input(&ctx, session, status, rect, &xf, pointer, graph_focus);
        let mods = ctx.input(|i| i.modifiers);
        let additive = mods.shift || mods.command;

        self.paint_grid(&painter, rect, &xf);
        // HoveredFile provides paths but not positions; on Windows DragOver
        // itself emits no winit event, so continuous preview depends on frames
        // actually being delivered during the native OLE drag.
        let folder_hover = ctx.input(|i| i.raw.hovered_files.iter().any(|f| f.path.as_ref().is_some_and(|p| p.is_dir())));
        if folder_hover && !session.demo {
            ctx.request_repaint();
            if let Some(screen) = native_drop_pos(&ctx, rect) {
                let pos = xf.to_graph(screen);
                let ghost = Rect::from_min_size(screen, node_size(NodeKind::Source) * self.zoom);
                painter.rect_filled(ghost, 4.0, Color32::from_rgba_unmultiplied(52, 104, 70, 120));
                painter.rect_stroke(ghost, 4.0, Stroke::new(1.5, COLOR_IMAGES), StrokeKind::Inside);
                painter.text(ghost.min + Vec2::new(8.0, 6.0), Align2::LEFT_TOP, "Source", FontId::proportional(14.0 * self.zoom), Color32::WHITE);
                if let Some((id, port)) = folder_target(&session.project.graph, level, pos, xf) {
                    if let Some(node) = session.project.graph.node(id) {
                        draw_wire(&painter, xf.to_screen(output_port([pos.x, pos.y], 0)), xf.to_screen(input_port(node, port)), COLOR_IMAGES, self.zoom);
                    }
                }
            }
        }

        // Rubber band: dragging on empty space selects the nodes it touches.
        if bg.drag_started_by(egui::PointerButton::Primary) && !space && self.conn.is_none() && self.search.is_none() {
            if let Some(origin) = ctx.input(|i| i.pointer.press_origin()) {
                self.edit.band = Some(Band { start: origin, base: if additive { session.node_sel.ids().to_vec() } else { Vec::new() } });
            }
        }
        let mut band_rect = None;
        if let Some(band) = &self.edit.band {
            let now = pointer.or_else(|| ctx.input(|i| i.pointer.latest_pos()));
            if let Some(now) = now {
                let r = Rect::from_two_pos(band.start, now);
                let boxes = visible.iter().filter_map(|id| session.project.graph.node(*id)).map(|n| (n.id, Rect::from_min_size(xf.to_screen(Pos2::new(n.pos[0], n.pos[1])), actual_node_size(n) * self.zoom)));
                let hits = band_hits(boxes, r);
                let mut sel = NodeSelection::default();
                sel.replace(band.base.iter().copied().chain(hits));
                if !sel.ids().is_empty() && sel != session.node_sel {
                    session.set_node_selection(sel);
                }
                band_rect = Some(r);
            }
            if ctx.input(|i| i.pointer.primary_down()) {
                ctx.request_repaint();
            } else {
                self.edit.band = None;
            }
        }

        let image = session.current_image();
        let issues: HashMap<NodeId, String> = {
            let mut m: HashMap<NodeId, String> = HashMap::new();
            for issue in session.project.graph.validate() {
                // A problem inside a closed group shows on the group; problems outside the open group are not shown here.
                let Some(shown) = session.project.graph.visible_at(level, issue.node) else { continue };
                let message = if shown == issue.node {
                    issue.message
                } else {
                    let inner = session.project.graph.node(issue.node).map_or("node", |n| n.kind.label());
                    format!("Inside the group, {inner}: {}", issue.message)
                };
                m.entry(shown).and_modify(|t| {
                    t.push('\n');
                    t.push_str(&message);
                }).or_insert(message);
            }
            m
        };

        // Draw order: unselected nodes first, the selected one on top.
        let mut order: Vec<NodeId> = visible.clone();
        order.sort_by_key(|id| (session.node_sel.contains(*id), Some(*id) == session.selected_node));

        // Wires sit behind the nodes: the stored wires as this level shows them.
        let level_edges = session.project.graph.level_edges(level);
        if self.selected_wire.is_some_and(|e| !level_edges.iter().any(|le| le.edge == e)) { self.selected_wire = None; }
        let mut remove_boundary: Vec<(bool, usize)> = Vec::new();
        if let (Some(open), Some(st)) = (level, stubs) {
            let (mut edges_in, mut edges_out) = (Vec::new(), Vec::new());
            for le in &level_edges {
                if let End::Boundary { port } = le.from { if edges_in.len() <= port { edges_in.resize(port + 1, false); } edges_in[port] = true; }
                if let End::Boundary { port } = le.to { if edges_out.len() <= port { edges_out.resize(port + 1, false); } edges_out[port] = true; }
            }
            self.paint_stubs(ui, &painter, &xf, &session.project.graph, open, &edges_in, &edges_out, &mut remove_boundary);
            let _ = st;
        }
        for le in &level_edges {
            let graph = &session.project.graph;
            let Some([a, b]) = wire_endpoints(graph, le, stubs, &xf) else { continue };
            let color = match le.from {
                End::Node { node, port } => graph.node(node).and_then(|n| n.output_type(port)).map_or(Color32::GRAY, port_color),
                End::Boundary { .. } => port_color(PortType::Images),
            };
            if self.selected_wire == Some(le.edge) {
                let pts = wire_points(a, b, self.zoom);
                painter.add(CubicBezierShape::from_points_stroke(pts, false, Color32::TRANSPARENT, Stroke::new(6.0, Color32::WHITE)));
            }
            draw_wire(&painter, a, b, color, self.zoom);
        }

        // Reserve a paint slot behind the cards for a node-drag target highlight.
        let splice_highlight = painter.add(egui::Shape::Noop);
        // Port screen positions for the drop test, filled while drawing.
        let mut inputs: Vec<(NodeId, usize, Pos2, PortType)> = Vec::new();
        let mut outputs: Vec<(NodeId, usize, Pos2, PortType)> = Vec::new();
        let mut actions = Vec::new();

        for id in order {
            let Some(node) = session.project.graph.node(id).cloned() else { continue };
            let kind = node.kind;
            let pos = node.pos;
            let size = actual_node_size(&node) * self.zoom;
            let node_rect = Rect::from_min_size(xf.to_screen(Pos2::new(pos[0], pos[1])), size);
            if !node_rect.expand(40.0).intersects(rect) {
                // Still register ports for completeness of drops? Off-screen: skip.
                continue;
            }
            let selected = if session.selected_node == Some(id) {
                Sel::Primary
            } else if session.node_sel.contains(id) {
                Sel::Member
            } else {
                Sel::No
            };
            let viewed = session.target_node() == Some(id)
                || (node.group().is_some() && session.project.graph.view_target(id).map(|t| t.0) == session.target_node());
            let sense = if space { Sense::hover() } else { Sense::click_and_drag() };
            let resp = ui.interact(node_rect.intersect(rect), ui.scope_id().with(("node", id.0)), sense);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Node {}", kind.label())));

            let issue = issues.get(&id).map(String::as_str);
            let title = TitleBar::new(&node, node_rect, self.zoom, issue.is_some(), session.project.graph.parent_of(node.id).is_some());
            self.paint_node(&painter, session, id, node_rect, &title, image);
            self.badges(ui, &painter, &node, &title, issue);

            // Register tabs after the node so even a drag that starts on a tab
            // belongs to the tab, not to the node underneath it.
            for (input, tab) in [(true, title.input), (false, title.output)] {
                let Some(tab) = tab else { continue };
                let label = if input { "Add input port" } else { "Add output port" };
                let response = ui.interact(tab.intersect(rect), ui.scope_id().with(("port_tab", id.0, input)),
                    if space { Sense::hover() } else { Sense::click_and_drag() });
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !space, label));
                let response = response.on_hover_text(label);
                let fill = if input { TAB_INPUT } else { TAB_OUTPUT };
                let fill = if response.hovered() { fill.gamma_multiply(1.15) } else { fill };
                painter.rect_filled(tab, (4.0 * self.zoom).round() as u8, fill);
                painter.text(tab.center(), Align2::CENTER_CENTER, "+", FontId::proportional(13.0 * self.zoom),
                    Color32::from_white_alpha(217));
                #[cfg(test)] record_port_control(&response, id, if input { "input" } else { "output" });
                if !space {
                    egui::Popup::menu(&response).show(|ui| {
                        if input { input_menu(ui, &node, id, &mut actions); } else { output_menu(ui, &node, id, &mut actions); }
                    });
                }
            }
            // Keep the selection outline above the tabs, even at minimum zoom.
            self.paint_outline(&painter, node_rect, selected, viewed);
            self.paint_timing(ui, &painter, id, node_rect);

            // Ports.
            if self.zoom > 0.0 {
                for i in 0..node.input_len() {
                    let Some(ty) = node.input_type(i) else { continue };
                    let builtin = node.builtin_input_label(i).filter(|_| node.group().is_none());
                    let required = kind.inputs().get(i).is_some_and(|s| s.required);
                    let label: String = if let Some(p) = node.group().and_then(|g| g.inputs.get(i)) {
                        p.label.clone()
                    } else if let Some(s) = &builtin {
                        s.clone()
                    } else {
                        node.exposed_inputs().get(i - node.builtin_input_len()).and_then(Option::as_ref)
                            .and_then(|p| Graph::parameter_input_label(kind, &p.parameter)).unwrap_or("Input").to_owned()
                    };
                    let c = xf.to_screen(input_port(&node, i));
                    let feeding = level_edges.iter().find(|e| e.to == End::Node { node: id, port: i }).copied();
                    let connected = feeding.is_some();
                    inputs.push((id, i, c, ty));
                    let hover_rect = Rect::from_center_size(c, Vec2::splat((PORT_R * 2.6 * self.zoom).max(14.0)));
                    let pr = ui.interact(hover_rect, ui.scope_id().with(("in", id.0, i)), if space { Sense::hover() } else { Sense::click_and_drag() });
                    #[cfg(test)] if builtin.is_none() { record_port_control(&pr, id, "parameter_port"); }
                    pr.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{} input {}", kind.label(), label))
                    });
                    let pr = pr.on_hover_text(format!(
                        "{} input ({:?}{})",
                        label,
                        ty,
                        if required { ", required" } else { ", optional" }
                    ));
                    let is_group = node.group().is_some();
                    if builtin.is_none() || level.is_some() {
                        pr.context_menu(|ui| {
                            if is_group {
                                if ui.button("Remove port").clicked() { actions.push(Action::RemoveGroupPort(id, true, i)); ui.close(); }
                            } else {
                                if builtin.is_none() && ui.button("Remove port").clicked() { actions.push(Action::RemoveInput(id, i)); ui.close(); }
                                if level.is_some() && ui.button("Expose as group input").clicked() { actions.push(Action::ExposeGroupPort(id, true, i)); ui.close(); }
                            }
                        });
                    }
                    if pr.drag_started() {
                        match feeding {
                            Some(le) => {
                                // A wire that comes from outside the open group cannot be picked up from inside.
                                if let End::Node { node: src, port: src_port } = le.from {
                                    self.conn = Some(ConnDrag::FromOutput(src, src_port, Some(le.edge)));
                                }
                            }
                            None => self.conn = Some(ConnDrag::FromInput { node: id, port: i }),
                        }
                    }
                    draw_port(&painter, c, ty, connected, pr.hovered() || pr.dragged(), self.zoom);
                }
                for port in 0..node.output_len() {
                    let Some(ty) = node.output_type(port) else { continue };
                    let c = xf.to_screen(output_port(pos, port));
                    outputs.push((id, port, c, ty));
                    let hover_rect = Rect::from_center_size(c, Vec2::splat((PORT_R * 2.6 * self.zoom).max(14.0)));
                    let pr = ui.interact(hover_rect, ui.scope_id().with(("out", id.0, port)), if space { Sense::hover() } else { Sense::click_and_drag() });
                    let label = session.project.graph.output_label(id, port, image);
                    pr.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{} output {label}", kind.label())));
                    let tip = match session.collection.splits.get(&id).filter(|_| kind == NodeKind::MetadataSplit) {
                        Some(s) => format!("{label}: {} image(s) leave here. Drag to an input to connect.", s.per_port.get(port).copied().unwrap_or(0)),
                        None => format!("Output ({ty:?}): drag to an input to connect"),
                    };
                    let pr = pr.on_hover_text(tip);
                    let is_group = node.group().is_some();
                    if port >= kind.outputs().len() || level.is_some() {
                        pr.context_menu(|ui| {
                            if is_group {
                                if ui.button("Remove port").clicked() { actions.push(Action::RemoveGroupPort(id, false, port)); ui.close(); }
                            } else {
                                if port >= kind.outputs().len() && ui.button("Remove port").clicked() { actions.push(Action::RemoveOutput(id, port)); ui.close(); }
                                if level.is_some() && ui.button("Expose as group output").clicked() { actions.push(Action::ExposeGroupPort(id, false, port)); ui.close(); }
                            }
                        });
                    }
                    if pr.drag_started() {
                        self.conn = Some(ConnDrag::FromOutput(id, port, None));
                    }
                    let connected = level_edges.iter().any(|e| e.from == End::Node { node: id, port });
                    draw_port(&painter, c, ty, connected, pr.hovered() || pr.dragged(), self.zoom);
                }
            }

            // Node interaction (after ports so ports take priority where they overlap).
            if !space && self.conn.is_none() {
                if resp.drag_started_by(egui::PointerButton::Primary) {
                    // Dragging a selected node moves the whole selection; an unselected one is selected first.
                    let mut sel = session.node_sel.clone();
                    if sel.contains(id) || additive {
                        sel.add(id);
                    } else {
                        sel.set_single(id);
                    }
                    session.set_node_selection(sel);
                } else if resp.clicked() {
                    self.selected_wire = None;
                    let mut sel = session.node_sel.clone();
                    if additive {
                        sel.toggle(id);
                    } else {
                        sel.set_single(id);
                    }
                    session.set_node_selection(sel);
                } else if resp.secondary_clicked() && !session.node_sel.contains(id) {
                    session.set_node_selection(NodeSelection::single(id));
                }
                let dragging = resp.dragged_by(egui::PointerButton::Primary);
                let dropped = resp.drag_stopped_by(egui::PointerButton::Primary);
                let delta = if dragging { resp.drag_delta() } else if dropped { ctx.input(|i| i.pointer.delta()) } else { Vec2::ZERO };
                if delta != Vec2::ZERO {
                    actions.push(Action::Move(id, delta / self.zoom));
                }
                if (dragging || dropped) && session.node_sel.len() == 1 && session.node_sel.contains(id) {
                    let target = pointer.filter(|p| rect.contains(*p)).and_then(|p| {
                        node_drop_splice(&session.project.graph, id, &level_edges, &xf, node_rect.translate(delta), p)
                    });
                    if let Some((splice, points)) = target {
                        if dropped {
                            actions.push(Action::Splice(splice));
                        } else {
                            painter.set(splice_highlight, CubicBezierShape::from_points_stroke(points, false, Color32::TRANSPARENT, Stroke::new(4.0, COLOR_INSERT)));
                        }
                    }
                }
                if resp.double_clicked() && node.group().is_some() {
                    actions.push(Action::Edit(EditOp::OpenGroup(id)));
                }
            }
            resp.context_menu(|ui| {
                if node.group().is_some() {
                    if ui.button("Open group  (Enter)").clicked() { actions.push(Action::Edit(EditOp::OpenGroup(id))); ui.close(); }
                    if ui.button("Ungroup  (Ctrl+Shift+G)").clicked() { actions.push(Action::Edit(EditOp::Ungroup)); ui.close(); }
                    if ui.button("Rename group...").clicked() { actions.push(Action::Edit(EditOp::RenameGroup(id))); ui.close(); }
                    ui.menu_button("Group colour", |ui| {
                        for (name, color) in [("Default", None), ("Blue", Some([52, 92, 150])), ("Green", Some([48, 116, 84])), ("Orange", Some([160, 98, 40])), ("Red", Some([150, 62, 62])), ("Purple", Some([110, 72, 150]))] {
                            if ui.button(name).clicked() { actions.push(Action::GroupColor(id, color)); ui.close(); }
                        }
                    });
                    if ui.button("Save group as custom node...").on_hover_text(crate::macros::COPY_NOTE).clicked() { actions.push(Action::Edit(EditOp::SaveMacro)); ui.close(); }
                } else {
                    exposed_port_menus(ui, &node, id, &mut actions);
                    ui.menu_button("Remove exposed port", |ui| {
                        for (i, port) in node.exposed_inputs().iter().enumerate() {
                            if let Some(port) = port { if ui.button(format!("Input {}", port.parameter)).clicked() { actions.push(Action::RemoveInput(id, node.builtin_input_len() + i)); ui.close(); } }
                        }
                        for (i, port) in node.exposed_outputs().iter().enumerate() {
                            if let Some(port) = port { if ui.button(format!("Output {}", port.label)).clicked() { actions.push(Action::RemoveOutput(id, kind.outputs().len() + i)); ui.close(); } }
                        }
                    });
                }
                let bypassed = session.project.graph.is_bypassed(id);
                let bypass_label = if bypassed { "Enable (Bypass)  (Ctrl+D)" } else { "Disable (Bypass)  (Ctrl+D)" };
                let bypass_response = ui.button(bypass_label).on_hover_text("Pass the first image input through unchanged; a node without one outputs nothing");
                #[cfg(test)] record_port_control(&bypass_response, id, "bypass");
                if bypass_response.clicked() {
                    actions.push(Action::Edit(EditOp::SetBypass(id, !bypassed)));
                    ui.close();
                }
                if ui.button("Group selection  (Ctrl+G)").clicked() { actions.push(Action::Edit(EditOp::GroupSelection)); ui.close(); }
                ui.separator();
                if ui.button("Copy  (Ctrl+C)").on_hover_text(PER_IMAGE_NOTE).clicked() {
                    actions.push(Action::Edit(EditOp::Copy));
                    ui.close();
                }
                if ui.button("Cut  (Ctrl+X)").on_hover_text(PER_IMAGE_NOTE).clicked() {
                    actions.push(Action::Edit(EditOp::Cut));
                    ui.close();
                }
                if ui.button("Save selection as recipe...").on_hover_text(PER_IMAGE_NOTE).clicked() {
                    actions.push(Action::Edit(EditOp::SaveRecipe));
                    ui.close();
                }
                if node.group().is_none() && ui.button("Reset settings").on_hover_text("Every setting back to its default, for all images. Wires and the node's folder or file stay.").clicked() {
                    actions.push(Action::Reset(id));
                    ui.close();
                }
                ui.separator();
                if ui.button("View this node  (V)").clicked() {
                    actions.push(Action::View(id));
                    ui.close();
                }
                if ui.button("Delete node  (Del)").clicked() {
                    actions.push(Action::Delete(id));
                    ui.close();
                }
            });
        }

        // Context menu on the background: add nodes.
        if bg.hovered() && ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Secondary)) {
            if let Some(p) = pointer {
                let g = xf.to_graph(p);
                self.menu_graph_pos = [g.x, g.y];
            }
        }
        let menu_pos = self.menu_graph_pos;
        let recipes_dir = self.recipes_dir.clone();
        let mut list_slot = self.edit.list.take();
        let mut macro_slot = self.groups.macro_list.take();
        bg.context_menu(|ui| {
            if ui.button("Paste here  (Ctrl+V)").on_hover_text(PER_IMAGE_NOTE).clicked() {
                actions.push(Action::Edit(EditOp::PasteAt(menu_pos)));
                ui.close();
            }
            if ui.button("Select all  (Ctrl+A)").clicked() {
                actions.push(Action::Edit(EditOp::SelectAll));
                ui.close();
            }
            if ui.button("Group selection  (Ctrl+G)").clicked() {
                actions.push(Action::Edit(EditOp::GroupSelection));
                ui.close();
            }
            if level.is_some() && ui.button("Up one level  (Esc)").clicked() {
                actions.push(Action::Edit(EditOp::CloseGroup));
                ui.close();
            }
            ui.separator();
            ui.label(egui::RichText::new("Add node").weak());
            for (group, kinds) in node_groups() {
                ui.menu_button(group, |ui| {
                    if group == "Develop" && ui.button("Develop preset group").clicked() {
                        actions.push(Action::AddDevelopPreset(menu_pos));
                        ui.close();
                    }
                    if group == "Effects" {
                        if ui.button("Grain preset group").clicked() {
                            actions.push(Action::AddGrainPreset(menu_pos));
                            ui.close();
                        }
                        if ui.button("Vignette preset group").clicked() {
                            actions.push(Action::AddVignettePreset(menu_pos));
                            ui.close();
                        }
                    }
                    for kind in kinds {
                        if ui.button(kind.label()).clicked() {
                            actions.push(Action::Add(kind, menu_pos));
                            ui.close();
                        }
                    }
                    if group == "Collection" {
                        ui.separator();
                        if ui.button("HDR panorama (HDR Merge + Panorama)").on_hover_text(HDR_PANORAMA_NOTE).clicked() {
                            actions.push(Action::AddHdrPanorama(menu_pos));
                            ui.close();
                        }
                    }
                });
            }
            ui.separator();
            ui.menu_button("Custom nodes", |ui| {
                let has_dir = recipes_dir.is_some();
                let list = cached_macros(&mut macro_slot, recipes_dir.as_deref());
                ui.label(egui::RichText::new("Inserting makes a copy; later edits of the file do not update it.").weak().small());
                if !has_dir {
                    ui.label(egui::RichText::new("Custom nodes are not available").weak());
                } else if list.is_empty() {
                    ui.label(egui::RichText::new("No custom nodes yet: right-click a group and choose \"Save group as custom node...\"").weak());
                }
                for m in &list {
                    let label = if m.usable { m.stem.clone() } else { format!("{} (unusable)", m.stem) };
                    let hover = if m.usable { format!("{}\n{} input(s), {} output(s), {} published parameter(s)", m.description, m.inputs, m.outputs, m.published) } else { m.note.clone() };
                    if ui.add_enabled(m.usable, egui::Button::new(label)).on_hover_text(hover).clicked() {
                        actions.push(Action::Edit(EditOp::InsertMacro(m.stem.clone(), Some(menu_pos))));
                        ui.close();
                    }
                }
                ui.separator();
                if ui.add_enabled(has_dir, egui::Button::new("Import custom node file...")).clicked() {
                    actions.push(Action::Edit(EditOp::ImportMacroFile));
                    ui.close();
                }
            });
            ui.menu_button("Recipes", |ui| {
                let has_dir = recipes_dir.is_some();
                let list = cached_list(&mut list_slot, recipes_dir.as_deref());
                if !has_dir {
                    ui.label(egui::RichText::new("Recipes are not available").weak());
                } else if list.is_empty() {
                    ui.label(egui::RichText::new("No recipes yet").weak());
                }
                for r in &list {
                    let label = if r.usable { r.stem.clone() } else { format!("{} (unusable)", r.stem) };
                    let hover = if r.usable { format!("Inserts {} node(s), not connected", r.nodes) } else { r.note.clone() };
                    if ui.add_enabled(r.usable, egui::Button::new(label)).on_hover_text(hover).clicked() {
                        actions.push(Action::Edit(EditOp::InsertRecipe(r.stem.clone(), Some(menu_pos))));
                        ui.close();
                    }
                }
                ui.separator();
                if ui.add_enabled(has_dir, egui::Button::new("Manage recipes...")).clicked() {
                    actions.push(Action::Edit(EditOp::ManageRecipes));
                    ui.close();
                }
                if ui.add_enabled(has_dir, egui::Button::new("Import recipe file...")).clicked() {
                    actions.push(Action::Edit(EditOp::ImportRecipeFile));
                    ui.close();
                }
            });
        });
        self.edit.list = list_slot;
        self.groups.macro_list = macro_slot;
        if graph_focus && !typing && self.search.is_none() && self.selected_wire.is_some()
            && ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Space)) {
            let p = self.wire_pos;
            let g = xf.to_graph(p);
            self.search = Some(Search { graph_pos: [g.x, g.y], screen_pos: p, query: String::new(), selected: 0, connection: None, splice: self.selected_wire });
        }
        if bg.clicked() && !space && self.conn.is_none() && self.search.is_none() {
            if let Some(p) = pointer {
                let over_port = nearest_input(&inputs, p, self.zoom, None).is_some() || nearest_output(&outputs, p, self.zoom, None).is_some();
                let over_node = visible.iter().filter_map(|id| session.project.graph.node(*id)).any(|n| Rect::from_min_size(xf.to_screen(Pos2::new(n.pos[0], n.pos[1])), actual_node_size(n) * self.zoom).contains(p));
                self.selected_wire = if over_port || over_node { None } else { nearest_wire(&session.project.graph, &level_edges, stubs, &xf, p) };
                self.wire_pos = p;
            }
        }
        if bg.double_clicked() && !space && self.conn.is_none() && self.search.is_none() {
            if let Some(p) = pointer {
                if let Some(edge) = nearest_wire(&session.project.graph, &level_edges, stubs, &xf, p) {
                    session.project.graph.disconnect_edge(edge);
                }
            }
        }
        if let Some(r) = band_rect {
            painter.rect_filled(r, 2.0, Color32::from_rgba_unmultiplied(90, 140, 220, 36));
            painter.rect_stroke(r, 2.0, Stroke::new(1.0, Color32::from_rgb(120, 170, 240)), StrokeKind::Inside);
        }

        // In-progress wire.
        if let Some(conn) = &self.conn {
            if let Some(p) = pointer.or_else(|| ctx.input(|i| i.pointer.latest_pos())) {
                match conn {
                    ConnDrag::FromOutput(src, src_port, _) => {
                        if let Some(n) = session.project.graph.node(*src) {
                            let ty = n.output_type(*src_port).unwrap_or(PortType::Images);
                            draw_wire(&painter, xf.to_screen(output_port(n.pos, *src_port)), p, port_color(ty), self.zoom);
                            let target = nearest_input(&inputs, p, self.zoom, Some(ty));
                            if let Some((_, _, c, _)) = target {
                                painter.circle_stroke(c, 9.0 * self.zoom.max(0.8), Stroke::new(2.0, Color32::from_rgb(120, 230, 140)));
                            }
                        }
                    }
                    ConnDrag::FromInput { node, port } => {
                        if let Some(n) = session.project.graph.node(*node) {
                            let ty = n.input_type(*port).unwrap_or(PortType::Images);
                            draw_wire(&painter, p, xf.to_screen(input_port(n, *port)), port_color(ty), self.zoom);
                            let target = nearest_output(&outputs, p, self.zoom, Some(ty));
                            if let Some((_, _, c, _)) = target {
                                painter.circle_stroke(c, 9.0 * self.zoom.max(0.8), Stroke::new(2.0, Color32::from_rgb(120, 230, 140)));
                            }
                        }
                    }
                }
            }
            // Release: connect or drop.
            if !ctx.input(|i| i.pointer.any_down()) {
                let release = pointer.or_else(|| ctx.input(|i| i.pointer.latest_pos()));
                let conn = self.conn.take();
                if let (Some(conn), Some(p)) = (conn, release) {
                    let over_port = nearest_input(&inputs, p, self.zoom, None).is_some() || nearest_output(&outputs, p, self.zoom, None).is_some();
                    let over_node = visible.iter().filter_map(|id| session.project.graph.node(*id)).any(|n| Rect::from_min_size(xf.to_screen(Pos2::new(n.pos[0], n.pos[1])), actual_node_size(n) * self.zoom).contains(p));
                    if rect.contains(p) && !over_port && !over_node {
                        let g = xf.to_graph(p);
                        self.search = Some(Search { graph_pos: [g.x, g.y], screen_pos: p, query: String::new(), selected: 0, connection: Some(conn), splice: None });
                    } else { match conn {
                        ConnDrag::FromOutput(src, from_port, old) => {
                            if let Some((to, port, _, _)) = nearest_input(&inputs, p, self.zoom, None) {
                                actions.push(Action::Connect { from: src, from_port, to, port, old });
                            }
                        }
                        ConnDrag::FromInput { node, port } => {
                            if let Some((from, from_port, _, _)) = nearest_output(&outputs, p, self.zoom, None) {
                                actions.push(Action::Connect { from, from_port, to: node, port, old: None });
                            }
                        }
                    }}
                }
            }
            ctx.request_repaint();
        }

        for (input, k) in remove_boundary {
            if let Some(open) = level { actions.push(Action::RemoveGroupPort(open, input, k)); }
        }
        self.apply(actions, session, status);
        self.search_popup(&ctx, session, status);
        self.recipe_windows(&ctx, session, status, rect, &xf);
        self.group_windows(&ctx, session, status);
        let mut crumb_ops = Vec::new();
        self.breadcrumb(ui, &painter, rect, &session.project.graph, &mut crumb_ops);
        self.edit.ops.extend(crumb_ops);

        // Empty-graph hint.
        if visible.is_empty() && level.is_none() {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "Right-click or press Tab to add a node",
                FontId::proportional(15.0),
                Color32::from_gray(130),
            );
        }
    }

    fn paint_grid(&self, painter: &egui::Painter, rect: Rect, xf: &Xform) {
        let step = 32.0 * self.zoom;
        if step < 8.0 {
            return;
        }
        let color = Color32::from_rgb(38, 41, 47);
        let origin = xf.to_screen(Pos2::ZERO);
        let mut x = rect.min.x + (origin.x - rect.min.x).rem_euclid(step);
        while x < rect.max.x {
            painter.line_segment([Pos2::new(x, rect.min.y), Pos2::new(x, rect.max.y)], Stroke::new(1.0, color));
            x += step;
        }
        let mut y = rect.min.y + (origin.y - rect.min.y).rem_euclid(step);
        while y < rect.max.y {
            painter.line_segment([Pos2::new(rect.min.x, y), Pos2::new(rect.max.x, y)], Stroke::new(1.0, color));
            y += step;
        }
    }

    fn paint_outline(&self, painter: &egui::Painter, node_rect: Rect, selected: Sel, viewed: bool) {
        let outline = if selected == Sel::Primary {
            Stroke::new(2.5, COLOR_SELECTED)
        } else if selected == Sel::Member {
            Stroke::new(2.0, Color32::from_rgb(214, 168, 64))
        } else if viewed {
            Stroke::new(1.5, Color32::from_rgb(150, 205, 255))
        } else {
            Stroke::new(1.0, Color32::from_rgb(84, 89, 99))
        };
        painter.rect_stroke(node_rect, self.node_radius(), outline, StrokeKind::Inside);
    }

    fn node_radius(&self) -> u8 {
        (7.0 * self.zoom).round().clamp(2.0, 20.0) as u8
    }

    fn paint_node(
        &self,
        painter: &egui::Painter,
        session: &Session,
        id: NodeId,
        node_rect: Rect,
        title: &TitleBar,
        image: ImageId,
    ) {
        let Some(node) = session.project.graph.node(id) else { return };
        let z = self.zoom;
        let r = self.node_radius();
        if node.group().is_some() {
            // A second outline behind the box: a group stands for several nodes.
            painter.rect_filled(node_rect.translate(Vec2::new(5.0, 5.0) * z), r, Color32::from_rgb(36, 38, 46));
            painter.rect_stroke(node_rect.translate(Vec2::new(5.0, 5.0) * z), r, Stroke::new(1.0, Color32::from_rgb(88, 92, 112)), StrokeKind::Inside);
        }
        painter.rect_filled(node_rect.translate(Vec2::new(2.0, 3.0) * z), r, Color32::from_black_alpha(70));
        painter.rect_filled(node_rect, r, Color32::from_rgb(44, 47, 54));
        let head = match node.group() {
            Some(g) => g.color.map_or(groups_ui::GROUP_COLOR, |c| Color32::from_rgb(c[0], c[1], c[2])),
            None => title_color(node.kind),
        };
        let head = if session.project.graph.is_bypassed(node.id) { head.gamma_multiply(0.65) } else { head };
        painter.rect_filled(title.rect, CornerRadius { nw: r, ne: r, sw: 0, se: 0 }, head);

        if z < 0.35 {
            return;
        }
        let color = Color32::from_gray(240);
        let title_text = node.display_name().to_owned();
        let mut job = egui::text::LayoutJob::simple_singleline(title_text, FontId::proportional(13.0 * z), color);
        job.wrap.max_width = title.text.width();
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = painter.layout_job(job);
        let text_rect = Align2::CENTER_CENTER.anchor_size(title.text.center(), galley.size());
        painter.with_clip_rect(title.text).galley(text_rect.min, galley, color);
        if z < 0.5 {
            return;
        }
        let label_font = FontId::proportional(11.5 * z);
        let label_color = Color32::from_gray(176);
        for i in 0..node.builtin_input_len() {
            let label = node.builtin_input_label(i).unwrap_or_default();
            let p = node_rect.min + (builtin_input_port([0.0, 0.0], i).to_vec2()) * z;
            painter.text(p + Vec2::new(11.0 * z, 0.0), Align2::LEFT_CENTER, label, label_font.clone(), label_color);
        }
        if let Some(g) = node.group() {
            for (i, p) in g.inputs.iter().enumerate() {
                let at = node_rect.min + (builtin_input_port([0.0, 0.0], i).to_vec2()) * z;
                painter.text(at + Vec2::new(11.0 * z, 0.0), Align2::LEFT_CENTER, crate::export::elide_middle(&p.label, 12), label_font.clone(), label_color);
            }
            for (i, p) in g.outputs.iter().enumerate() {
                let at = node_rect.min + output_port([0.0, 0.0], i).to_vec2() * z;
                painter.text(at - Vec2::new(11.0 * z, 0.0), Align2::RIGHT_CENTER, crate::export::elide_middle(&p.label, 12), label_font.clone(), label_color);
            }
        }
        for (i, output) in node.exposed_outputs().iter().enumerate() {
            if let Some(output) = output {
                let p = node_rect.min + output_port([0.0, 0.0], node.kind.outputs().len() + i).to_vec2() * z;
                painter.text(p - Vec2::new(11.0 * z, 0.0), Align2::RIGHT_CENTER, &output.label, label_font.clone(), label_color);
            }
        }
        let is_split = node.kind == NodeKind::MetadataSplit;
        let defined = match node.data(image) {
            Some(rawgraph_core::NodeData::Ranges(r)) => r.len(),
            _ => 0,
        };
        for (port, spec) in node.kind.outputs().iter().enumerate() {
            let p = node_rect.min + output_port([0.0, 0.0], port).to_vec2() * z;
            if !is_split {
                painter.text(p - Vec2::new(11.0 * z, 0.0), Align2::RIGHT_CENTER, spec.label, label_font.clone(), label_color);
                continue;
            }
            // Split by Metadata: range name and how many images leave through the port.
            let unused = port < rawgraph_core::graph::SPLIT_RANGES && port >= defined;
            let name = session.project.graph.output_label(id, port, image);
            let name = if unused { format!("{name} (unused)") } else { name };
            let (name_color, count_color) = if unused { (Color32::from_gray(98), Color32::from_gray(80)) } else { (Color32::from_gray(214), Color32::from_rgb(130, 190, 175)) };
            let count = session.collection.splits.get(&id).and_then(|s| s.per_port.get(port)).map_or_else(|| "...".to_owned(), |n| crate::collection::with_thousands(*n));
            painter.text(p - Vec2::new(11.0 * z, 0.0), Align2::RIGHT_CENTER, if unused { String::new() } else { count }, FontId::monospace(11.0 * z), count_color);
            painter.text(p - Vec2::new(54.0 * z, 0.0), Align2::RIGHT_CENTER, name, label_font.clone(), name_color);
        }
        // Parameter summary for the selected image.
        let own = node.mode == Mode::Individual && node.has_individual(image);
        let color = if own { Color32::from_rgb(255, 196, 120) } else { Color32::from_gray(150) };
        for (i, (label, value)) in box_rows(&session.project.graph, node, image).into_iter().enumerate() {
            let y = parameter_row_y(node, i);
            #[cfg(test)] if i == 0 && node.exposed_inputs().iter().any(Option::is_some) {
                painter.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("parameter_row", id)), node_rect.top() + y * z));
            }
            painter.text(node_rect.min + Vec2::new(10.0, y) * z, Align2::LEFT_CENTER, label, FontId::proportional(11.0 * z), Color32::from_gray(130));
            painter.text(node_rect.min + Vec2::new(NODE_W - 10.0, y) * z, Align2::RIGHT_CENTER, value, FontId::monospace(11.0 * z), color);
        }
        {
            let text = match session.count_for(node) {
                Some(n) => format!("{} img", crate::collection::with_thousands(n)),
                None => "... img".to_owned(),
            };
            let cy = node_rect.max.y - (PAD * 0.5 + COUNT_H * 0.5) * z;
            painter.text(Pos2::new(node_rect.max.x - 10.0 * z, cy), Align2::RIGHT_CENTER, text, FontId::proportional(10.5 * z), Color32::from_rgb(130, 190, 175));
        }
    }

    /// Debug timing pill just below the node: time spent in this node for the last preview.
    fn paint_timing(&self, ui: &mut egui::Ui, painter: &egui::Painter, id: NodeId, node_rect: Rect) {
        let Some(timings) = &self.timings else { return };
        let z = self.zoom;
        if z < 0.35 { return; }
        let Some((text, color, tip)) = timings.label(id) else { return };
        let font = FontId::monospace(10.5 * z);
        let galley = painter.layout_no_wrap(text, font, color);
        let size = galley.size() + Vec2::new(10.0, 4.0) * z;
        let pill = Rect::from_min_size(Pos2::new(node_rect.right() - size.x, node_rect.bottom() + 4.0 * z), size);
        painter.rect_filled(pill, (4.0 * z).round() as u8, Color32::from_rgb(28, 30, 35));
        painter.galley(pill.center() - galley.size() / 2.0, galley, color);
        ui.interact(pill, ui.scope_id().with(("timing", id.0)), Sense::hover()).on_hover_text(tip);
        #[cfg(test)] painter.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("timing_pill", id.0)), pill));
    }

    fn badges(&self, ui: &mut egui::Ui, painter: &egui::Painter, node: &Node, title: &TitleBar, issue: Option<&str>) {
        let id = node.id;
        let z = self.zoom;
        if let (Some(rect), Some(msg)) = (title.warning, issue) {
            let c = rect.center();
            let tri = vec![
                Pos2::new(c.x, c.y - 7.5 * z),
                Pos2::new(c.x + 8.0 * z, c.y + 6.5 * z),
                Pos2::new(c.x - 8.0 * z, c.y + 6.5 * z),
            ];
            painter.add(egui::Shape::convex_polygon(tri, COLOR_WARN, Stroke::new(1.0, Color32::from_rgb(90, 50, 0))));
            painter.text(Pos2::new(c.x, c.y + 1.5 * z), Align2::CENTER_CENTER, "!", FontId::proportional(11.0 * z), Color32::BLACK);
            ui.interact(rect, ui.scope_id().with(("warn", id.0)), Sense::hover()).on_hover_text(msg);
        }
        if let Some(rect) = title.count {
            let n = node.individual_count();
            painter.rect_filled(rect, (4.0 * z).round() as u8, Color32::from_rgb(30, 32, 38));
            painter.text(rect.center(), Align2::CENTER_CENTER, n.to_string(), FontId::monospace(11.0 * z), Color32::from_rgb(255, 205, 140));
            ui.interact(rect, ui.scope_id().with(("count", id.0)), Sense::hover())
                .on_hover_text(format!("{n} image(s) have their own values on this node"));
        }
        let Some(rect) = title.mode else { return };
        let (letter, fill, tip) = match node.mode {
            Mode::All => ("A", Color32::from_rgb(70, 76, 90), "Mode All: the same values for every image"),
            Mode::Individual => ("I", Color32::from_rgb(214, 128, 40), "Mode Individual: values per image"),
        };
        painter.rect_filled(rect, (4.0 * z).round() as u8, fill);
        painter.text(rect.center(), Align2::CENTER_CENTER, letter, FontId::proportional(11.5 * z), Color32::WHITE);
        let _badge = ui.interact(rect, ui.scope_id().with(("mode", id.0)), Sense::hover()).on_hover_text(tip);
        #[cfg(test)] record_port_control(&_badge, id, "mode");
    }

    /// Inserts a built-in preset group at `pos` (inside the open group), selected; nothing changes on error.
    fn add_preset_group(&mut self, session: &mut Session, status: &mut Status, preset: Result<rawgraph_core::graph::MacroFile, rawgraph_core::GraphError>, pos: [f32; 2]) {
        let mut graph = session.project.graph.clone();
        match preset.and_then(|preset| graph.insert_macro(&preset, pos)) {
            Ok(id) => {
                let adopted = if let Some(open) = self.groups.level() { graph.adopt(open, &[id]) } else { Ok(()) };
                match adopted {
                    Ok(()) => { session.project.graph = graph; session.set_node_selection(NodeSelection::single(id)); }
                    Err(e) => status.error(e.to_string()),
                }
            }
            Err(e) => status.error(e.to_string()),
        }
    }

    fn apply(&mut self, actions: Vec<Action>, session: &mut Session, status: &mut Status) {
        for a in actions {
            match a {
                Action::ExposeInput(id, parameter) => {
                    if let Err(e) = session.project.graph.expose_parameter(id, parameter, PortType::Images) { status.error(format!("Cannot expose input: {e}")); }
                }
                Action::ExposeOutput(id, source, label) => {
                    if let Err(e) = session.project.graph.expose_output(id, source, label) { status.error(format!("Cannot expose output: {e}")); }
                }
                Action::RemoveInput(id, port) => { session.project.graph.remove_exposed_input(id, port); }
                Action::RemoveOutput(id, port) => { session.project.graph.remove_exposed_output(id, port); }
                Action::Move(id, d) => {
                    // A selected node drags the whole selection along.
                    let ids: Vec<NodeId> = if session.node_sel.contains(id) && session.node_sel.len() > 1 { session.node_sel.ids().to_vec() } else { vec![id] };
                    for id in ids {
                        if let Some(n) = session.project.graph.node_mut(id) {
                            n.pos[0] += d.x;
                            n.pos[1] += d.y;
                        }
                    }
                }
                Action::Splice(splice) => {
                    match session.project.graph.splice_edge(splice.edge, splice.node, splice.input, splice.output) {
                        Ok(()) => {
                            make_room_after_splice(&mut session.project.graph, self.groups.level(), splice.node);
                            self.selected_wire = None;
                            status.info("Inserted node into connection");
                        }
                        Err(e) => status.error(format!("Cannot insert node: {e}")),
                    }
                }
                Action::RemoveGroupPort(id, input, k) => {
                    if let Err(e) = session.project.graph.remove_group_port(id, input, k) { status.error(e.to_string()); }
                }
                Action::ExposeGroupPort(node, input, port) => {
                    if let Some(open) = self.groups.level() {
                        if let Err(e) = session.project.graph.expose_group_port(open, input, node, port) { status.error(e.to_string()); }
                    }
                }
                Action::GroupColor(id, color) => { let _ = session.project.graph.set_group_color(id, color); }
                Action::Reset(id) => {
                    if let Some(n) = session.project.graph.node_mut(id) { n.reset_settings(); }
                    if let Some(n) = session.project.graph.node(id) { status.info(format!("Reset {}", n.kind.label())); }
                }
                Action::Connect { from, from_port, to, port, old } => {
                    let mut graph = session.project.graph.clone();
                    if let Some(edge) = old { graph.disconnect_edge(edge); }
                    match graph.connect_ports(from, from_port, to, port) {
                        Ok(()) => session.project.graph = graph,
                        Err(e) => status.error(format!("Cannot connect: {e}")),
                    }
                },
                Action::Add(kind, pos) => {
                    let id = session.project.graph.add_node(kind, pos);
                    if kind == NodeKind::Source { crate::node_ui::set_source_folder(&mut session.project.graph, id, None); }
                    if let Some(open) = self.groups.level() {
                        if let Err(e) = session.project.graph.adopt(open, &[id]) { status.error(e.to_string()); }
                    }
                    session.set_node_selection(NodeSelection::single(id));
                }
                Action::AddDevelopPreset(pos) => self.add_preset_group(session, status, rawgraph_core::graph::develop_preset(), pos),
                Action::AddGrainPreset(pos) => self.add_preset_group(session, status, rawgraph_core::graph::grain_preset(), pos),
                Action::AddVignettePreset(pos) => self.add_preset_group(session, status, rawgraph_core::graph::vignette_preset(), pos),
                Action::AddHdrPanorama(pos) => {
                    let (hdr, pano) = insert_hdr_panorama(&mut session.project.graph, pos);
                    let mut sel = NodeSelection::single(hdr);
                    sel.add(pano);
                    session.set_node_selection(sel);
                }
                Action::View(id) => { session.viewed_node = None; session.set_node_selection(NodeSelection::single(id)); },
                Action::Delete(id) => {
                    let result = if session.node_sel.contains(id) && session.node_sel.len() > 1 { session.delete_selected().map(|_| ()) } else { session.delete_node(id) };
                    if let Err(why) = result {
                        status.error(why);
                    }
                }
                Action::Edit(op) => self.edit.ops.push(op),
            }
        }
    }

    fn search_popup(&mut self, ctx: &egui::Context, session: &mut Session, status: &mut Status) {
        let Some(search) = &mut self.search else { return };
        let mut close = false;
        let mut add: Option<NodeKind> = None;
        let mut add_macro: Option<String> = None;
        let q = search.query.to_lowercase();
        let macro_matches: Vec<crate::macros::MacroInfo> = match (&self.recipes_dir, search.connection) {
            (Some(dir), None) if search.splice.is_none() => groups_ui::cached_macro_list(&mut self.groups.macro_list, dir)
                .into_iter()
                .filter(|m| m.usable && (m.stem.to_lowercase().contains(&q) || "custom nodes".contains(&q) && !q.is_empty() || q.is_empty()))
                .collect(),
            _ => Vec::new(),
        };
        let matches: Vec<NodeKind> = node_groups().into_iter().flat_map(|(_, kinds)| kinds).filter(|k| (k.label().to_lowercase().contains(&q) || group_of(*k).to_lowercase().contains(&q)) && search.connection.is_none_or(|c| compatible_port(&session.project.graph, c, *k).is_some()) && search.splice.is_none_or(|e| splice_ports(&session.project.graph, e, *k, self.groups.level()).is_some())).collect();
        let total = matches.len() + macro_matches.len();
        search.selected = search.selected.min(total.saturating_sub(1));

        let (down, up, enter, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        if down && total > 0 {
            search.selected = (search.selected + 1) % total;
        }
        if up && total > 0 {
            search.selected = (search.selected + total - 1) % total;
        }
        if enter {
            add = matches.get(search.selected).copied();
            add_macro = search.selected.checked_sub(matches.len()).and_then(|i| macro_matches.get(i)).map(|m| m.stem.clone());
            close = true;
        }
        if esc {
            close = true;
        }

        let area = egui::Area::new(egui::Id::unique("node_search"))
            .order(egui::Order::Foreground)
            .fixed_pos(search.screen_pos)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_width(230.0);
                    let input_id = egui::Id::unique("rawgraph_node_search_text");
                    // Search is the active keyboard target for the lifetime of
                    // the popup, even when canvas focus is reassigned.
                    ui.memory_mut(|memory| memory.request_focus(input_id));
                    ui.add(egui::TextEdit::singleline(&mut search.query).id(input_id).hint_text("Add node...").desired_width(f32::INFINITY));
                    ui.add_space(4.0);
                    if total == 0 {
                        ui.label(egui::RichText::new("No matching node").weak());
                    }
                    for (i, kind) in matches.iter().enumerate() {
                        if ui.selectable_label(i == search.selected, format!("{}    ({})", kind.label(), group_of(*kind))).clicked() {
                            add = Some(*kind);
                            close = true;
                        }
                    }
                    for (j, m) in macro_matches.iter().enumerate() {
                        let resp = ui.selectable_label(matches.len() + j == search.selected, format!("{}    (Custom nodes)", m.stem)).on_hover_text(format!("{}\n{}", m.description, crate::macros::COPY_NOTE));
                        if resp.clicked() {
                            add_macro = Some(m.stem.clone());
                            close = true;
                        }
                    }
                });
            });
        let clicked_outside = ctx.input(|i| i.pointer.any_pressed())
            && ctx.input(|i| i.pointer.interact_pos()).is_some_and(|p| !area.response.rect.contains(p));
        if clicked_outside {
            close = true;
        }
        if let Some(stem) = add_macro {
            let pos = search.graph_pos;
            self.edit.ops.push(EditOp::InsertMacro(stem, Some(pos)));
        }
        if let Some(kind) = add {
            let pos = search.graph_pos;
            let mut graph = session.project.graph.clone();
            let port = search.connection.and_then(|c| compatible_port(&graph, c, kind));
            let id = graph.add_node(kind, pos);
            if kind == NodeKind::Source { crate::node_ui::set_source_folder(&mut graph, id, None); }
            if let Some(open) = self.groups.level() {
                if let Err(e) = graph.adopt(open, &[id]) { status.error(e.to_string()); self.search = None; return; }
            }
            let result = if let Some(edge) = search.splice {
                if let Some((input, output)) = splice_ports(&session.project.graph, edge, kind, self.groups.level()) { graph.splice_edge(edge, id, input, output) } else { self.search = None; return; }
            } else { match (search.connection, port) {
                (Some(ConnDrag::FromOutput(src, src_port, old)), Some(port)) => {
                    if let Some(edge) = old { graph.disconnect_edge(edge); }
                    graph.connect_ports(src, src_port, id, port)
                }
                (Some(ConnDrag::FromInput { node, port }), Some(from_port)) => graph.connect_ports(id, from_port, node, port),
                (None, _) => Ok(()),
                _ => { self.search = None; return; }
            }};
            match result {
                Ok(()) => { if search.splice.is_some() { make_room_after_splice(&mut graph, self.groups.level(), id); } self.selected_wire = None; session.project.graph = graph; session.set_node_selection(NodeSelection::single(id)); status.info(format!("Added {}", kind.label())); }
                Err(e) => status.error(format!("Cannot connect: {e}")),
            }
        }
        if close {
            ctx.memory_mut(|m| m.surrender_focus(egui::Id::unique("rawgraph_node_search_text")));
            self.search = None;
        }
    }
}

enum Action {
    ExposeInput(NodeId, &'static str),

    ExposeOutput(NodeId, usize, &'static str),
    RemoveInput(NodeId, usize),
    RemoveOutput(NodeId, usize),
    Move(NodeId, Vec2),
    Splice(NodeSplice),
    Connect { from: NodeId, from_port: usize, to: NodeId, port: usize, old: Option<rawgraph_core::graph::Edge> },
    RemoveGroupPort(NodeId, bool, usize),
    ExposeGroupPort(NodeId, bool, usize),
    GroupColor(NodeId, Option<[u8; 3]>),
    Add(NodeKind, [f32; 2]),
    AddDevelopPreset([f32; 2]),
    AddGrainPreset([f32; 2]),
    AddVignettePreset([f32; 2]),
    /// HDR Merge followed by Panorama, connected.
    AddHdrPanorama([f32; 2]),
    View(NodeId),
    /// Every setting of the node back to its default (see `Node::reset_settings`).
    Reset(NodeId),
    Delete(NodeId),
    /// An editing command that runs at the start of the next frame.
    Edit(EditOp),
}

const HDR_PANORAMA_NOTE: &str = "Adds an HDR Merge and a Panorama node, connected: every bracket becomes one HDR image, the HDR images of a sweep become one panorama. Connect a Source to the HDR Merge.";

/// The "HDR panorama" preset: an HDR Merge with a Panorama behind it, side by side at `pos`. Returns
/// (HDR Merge, Panorama). The HDR Merge's input is left open for the Source.
fn insert_hdr_panorama(graph: &mut Graph, pos: [f32; 2]) -> (NodeId, NodeId) {
    let hdr = graph.add_node(NodeKind::HdrMerge, pos);
    let pano = graph.add_node(NodeKind::Panorama, [pos[0] + 230.0, pos[1]]);
    // Both are image nodes with one image input and output: this connection cannot fail.
    let _ = graph.connect(hdr, pano, 0);
    (hdr, pano)
}

fn splice_ports(graph: &Graph, edge: rawgraph_core::graph::Edge, kind: NodeKind, level: Option<NodeId>) -> Option<(usize, usize)> {
    for input in 0..kind.inputs().len() {
        for output in 0..kind.outputs().len() {
            let mut trial = graph.clone();
            let id = trial.add_node(kind, [0.0, 0.0]);
            if let Some(group) = level { if trial.adopt(group, &[id]).is_err() { continue; } }
            if trial.splice_edge(edge, id, input, output).is_ok() { return Some((input, output)); }
        }
    }
    None
}

fn compatible_port(graph: &Graph, conn: ConnDrag, kind: NodeKind) -> Option<usize> {
    match conn {
        ConnDrag::FromOutput(node, port, _) => {
            let ty = graph.node(node)?.output_type(port)?;
            kind.inputs().iter().position(|p| p.ty == ty)
        }
        ConnDrag::FromInput { node, port } => {
            let ty = graph.node(node)?.input_type(port)?;
            kind.outputs().iter().position(|p| p.ty == ty)
        }
    }
}

fn hit_radius(zoom: f32) -> f32 {
    (PORT_R * 2.4 * zoom).max(14.0)
}

fn nearest_input(
    inputs: &[(NodeId, usize, Pos2, PortType)],
    p: Pos2,
    zoom: f32,
    ty: Option<PortType>,
) -> Option<(NodeId, usize, Pos2, PortType)> {
    let r = hit_radius(zoom);
    inputs
        .iter()
        .filter(|(_, _, c, t)| c.distance(p) <= r && ty.is_none_or(|want| want == *t))
        .min_by(|a, b| a.2.distance(p).total_cmp(&b.2.distance(p)))
        .copied()
}

fn nearest_output(outputs: &[(NodeId, usize, Pos2, PortType)], p: Pos2, zoom: f32, ty: Option<PortType>) -> Option<(NodeId, usize, Pos2, PortType)> {
    let r = hit_radius(zoom);
    outputs
        .iter()
        .filter(|(_, _, c, t)| c.distance(p) <= r && ty.is_none_or(|want| want == *t))
        .min_by(|a, b| a.2.distance(p).total_cmp(&b.2.distance(p)))
        .copied()
}

fn wire_points(from: Pos2, to: Pos2, zoom: f32) -> [Pos2; 4] {
    let dx = ((to.x - from.x).abs() * 0.5).max(50.0 * zoom);
    [from, from + Vec2::new(dx, 0.0), to - Vec2::new(dx, 0.0), to]
}

fn wire_endpoints(graph: &Graph, edge: &rawgraph_core::LevelEdge, stubs: Option<groups_ui::Stubs>, xf: &Xform) -> Option<[Pos2; 2]> {
    let from = match edge.from {
        End::Node { node, port } => output_port(graph.node(node)?.pos, port),
        End::Boundary { port } => stubs?.in_port(port),
    };
    let to = match edge.to {
        End::Node { node, port } => input_port(graph.node(node)?, port),
        End::Boundary { port } => stubs?.out_port(port),
    };
    Some([xf.to_screen(from), xf.to_screen(to)])
}

/// Horizontal gap kept between an inserted node and the downstream node it feeds.
const ROOM_GAP: f32 = 40.0;
/// Gap kept to a shifted node by an unrelated node that it would otherwise overlap.
const ROOM_CLEARANCE: f32 = 16.0;

/// Make room after `inserted` was spliced into a wire. Rule: the nodes the inserted node now feeds
/// must start at least `ROOM_GAP` right of its right edge; if not, they and everything reachable
/// downstream of them on this level move right by the same amount (each node once). Upstream nodes
/// never move. An unrelated node moves only if the shift made it newly overlap a moved node: it is
/// pushed right to clear it (and may push further nodes the same way). Nothing moves when it fits.
fn make_room_after_splice(graph: &mut Graph, level: Option<NodeId>, inserted: NodeId) {
    let Some(ins) = graph.node(inserted) else { return };
    let need = ins.pos[0] + NODE_W + ROOM_GAP;
    let wires: Vec<(NodeId, NodeId)> = graph.level_edges(level).iter().filter_map(|le| match (le.from, le.to) {
        (End::Node { node: a, .. }, End::Node { node: b, .. }) => Some((a, b)),
        _ => None,
    }).collect();
    let seeds: Vec<NodeId> = wires.iter().filter(|w| w.0 == inserted).map(|w| w.1).collect();
    let Some(left) = seeds.iter().filter_map(|id| graph.node(*id)).map(|n| n.pos[0]).reduce(f32::min) else { return };
    let dx = need - left;
    if dx <= 0.0 { return; }
    let walk = |starts: &[NodeId], forward: bool| {
        let mut seen: Vec<NodeId> = Vec::new();
        let mut stack = starts.to_vec();
        while let Some(id) = stack.pop() {
            if seen.contains(&id) { continue; }
            seen.push(id);
            stack.extend(wires.iter().filter(|w| if forward { w.0 == id } else { w.1 == id }).map(|w| if forward { w.1 } else { w.0 }));
        }
        seen
    };
    let chain = walk(&seeds, true);
    let mut fixed = walk(&[inserted], false);
    let rect = |graph: &Graph, id: NodeId| graph.node(id).map(|n| Rect::from_min_size(Pos2::new(n.pos[0], n.pos[1]), actual_node_size(n)));
    // (old rect, new rect) of every node that moved.
    let mut moved: Vec<(Rect, Rect)> = Vec::new();
    for id in &chain {
        let Some(old) = rect(graph, *id) else { continue };
        if let Some(n) = graph.node_mut(*id) { n.pos[0] += dx; }
        moved.push((old, old.translate(Vec2::new(dx, 0.0))));
        fixed.push(*id);
    }
    let others = graph.children(level);
    while let Some((id, push_to)) = others.iter().filter(|id| !fixed.contains(id)).find_map(|&id| {
        let r = rect(graph, id)?;
        moved.iter().find(|(old, new)| r.intersects(*new) && !r.intersects(*old)).map(|(_, new)| (id, new.max.x + ROOM_CLEARANCE))
    }) {
        let Some(old) = rect(graph, id) else { break };
        if let Some(n) = graph.node_mut(id) { n.pos[0] = push_to; }
        moved.push((old, old.translate(Vec2::new(push_to - old.min.x, 0.0))));
        fixed.push(id);
    }
}

#[derive(Clone, Copy)]
struct NodeSplice { edge: rawgraph_core::graph::Edge, node: NodeId, input: usize, output: usize }

/// Pick a wire crossed by the moving card. The cursor wins when it is on a wire;
/// otherwise prefer the curve nearest the middle of the card. Only use unambiguous
/// main image ports, never overwrite a wire, and don't consider group boundary stubs.
fn node_drop_splice(graph: &Graph, node: NodeId, edges: &[rawgraph_core::LevelEdge], xf: &Xform, card: Rect, pointer: Pos2) -> Option<(NodeSplice, [Pos2; 4])> {
    let n = graph.node(node)?;
    let mut main_inputs = (0..n.input_len()).filter(|&port| {
        let (leaf, port) = graph.resolve_input(node, port);
        graph.node(leaf).is_some_and(|n| n.is_collection_input(port) && n.input_type(port) == Some(PortType::Images))
    });
    let input = main_inputs.next()?;
    if main_inputs.next().is_some() || graph.input_edge(node, input).is_some() { return None; }
    let outputs = n.group().map_or(n.kind.outputs().len(), |g| g.outputs.len());
    if outputs != 1 || n.output_type(0) != Some(PortType::Images) { return None; }
    let upstream = graph.resolve_input(node, input).0;
    let downstream = graph.resolve_output(node, 0);
    if !graph.depends_on(downstream.0, upstream) { return None; }

    let area = card.expand(INSERT_SNAP_POINTS);
    edges.iter().filter_map(|le| {
        let (End::Node { node: from, .. }, End::Node { node: to, .. }) = (le.from, le.to) else { return None };
        if node == from || node == to { return None; }
        let [a, b] = wire_endpoints(graph, le, None, xf)?;
        let points = wire_points(a, b, xf.zoom);
        let curve = CubicBezierShape::from_points_stroke(points, false, Color32::TRANSPARENT, Stroke::NONE);
        if !area.intersects(curve.logical_bounding_rect()) { return None; }
        let mut cursor_distance = f32::INFINITY;
        let mut center_distance = f32::INFINITY;
        let mut crosses = false;
        for seg in curve.flatten(Some(0.5)).windows(2) {
            let (a, b) = (seg[0], seg[1]);
            cursor_distance = cursor_distance.min(segment_distance(pointer, a, b));
            center_distance = center_distance.min(segment_distance(card.center(), a, b));
            crosses |= segment_crosses(area, a, b);
        }
        if !crosses { return None; }
        let e = le.edge;
        if graph.depends_on(e.from, upstream) || graph.depends_on(downstream.0, e.to)
            || graph.input_edges(e.to, e.to_port).any(|s| (s.from, s.from_port) == downstream)
        {
            return None;
        }
        let score = if cursor_distance <= INSERT_SNAP_POINTS { (false, cursor_distance) } else { (true, center_distance) };
        Some((score, NodeSplice { edge: e, node, input, output: 0 }, points))
    }).min_by(|a, b| a.0.0.cmp(&b.0.0).then_with(|| a.0.1.total_cmp(&b.0.1)))
        .map(|(_, splice, points)| (splice, points))
}

fn segment_distance(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let d = b - a;
    let len = d.length_sq();
    let t = if len > 0.0 { ((p - a).dot(d) / len).clamp(0.0, 1.0) } else { 0.0 };
    p.distance(a + d * t)
}

fn segment_crosses(rect: Rect, a: Pos2, b: Pos2) -> bool {
    let (mut enter, mut exit) = (0.0_f32, 1.0_f32);
    for (a, b, min, max) in [(a.x, b.x, rect.left(), rect.right()), (a.y, b.y, rect.top(), rect.bottom())] {
        let d = b - a;
        if d == 0.0 {
            if a < min || a > max { return false; }
        } else {
            let (lo, hi) = ((min - a) / d, (max - a) / d);
            enter = enter.max(lo.min(hi));
            exit = exit.min(lo.max(hi));
        }
    }
    enter <= exit
}

fn nearest_wire(graph: &Graph, edges: &[rawgraph_core::LevelEdge], stubs: Option<groups_ui::Stubs>, xf: &Xform, p: Pos2) -> Option<rawgraph_core::graph::Edge> {
    let mut best = 8.0_f32;
    let mut hit = None;
    for le in edges {
        let edge = &le.edge;
        let Some([start, end]) = wire_endpoints(graph, le, stubs, xf) else { continue };
        let pts = wire_points(start, end, xf.zoom);
        let mut prev = pts[0];
        for i in 1..=64 {
            let t = i as f32 / 64.0;
            let u = 1.0 - t;
            let q = (pts[0].to_vec2() * (u*u*u) + pts[1].to_vec2() * (3.0*u*u*t) + pts[2].to_vec2() * (3.0*u*t*t) + pts[3].to_vec2() * (t*t*t)).to_pos2();
            let distance = segment_distance(p, prev, q);
            if distance < best { best = distance; hit = Some(*edge); }
            prev = q;
        }
    }
    hit
}

fn draw_wire(painter: &egui::Painter, from: Pos2, to: Pos2, color: Color32, zoom: f32) {
    let pts = wire_points(from, to, zoom);
    painter.add(CubicBezierShape::from_points_stroke(pts, false, Color32::TRANSPARENT, Stroke::new((2.2 * zoom).max(1.2), color)));
}

fn draw_port(painter: &egui::Painter, c: Pos2, ty: PortType, connected: bool, hot: bool, zoom: f32) {
    let r = PORT_R * zoom;
    let color = port_color(ty);
    let fill = if connected || hot { color } else { Color32::from_rgb(30, 32, 38) };
    let stroke = Stroke::new((1.6 * zoom).max(1.0), if hot { Color32::WHITE } else { color });
    painter.circle_filled(c, r, fill);
    painter.circle_stroke(c, r, stroke);
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::demo_graph;

    #[test]
    fn windows_drop_coordinates_use_screen_dpi_and_canvas_bounds() {
        let inner = Rect::from_min_size(Pos2::new(-800.0, 100.0), Vec2::new(800.0, 600.0));
        let canvas = Rect::from_min_max(Pos2::new(200.0, 100.0), Pos2::new(700.0, 500.0));
        assert_eq!(screen_to_canvas([-900, 450], 1.5, inner, canvas), Some(Pos2::new(200.0, 200.0)));
        assert_eq!(screen_to_canvas([-1050, 450], 1.5, inner, canvas), None); // sidebar
        assert_eq!(screen_to_canvas([100, 450], 1.5, inner, canvas), None); // other window
        assert_eq!(screen_to_canvas([-900, 450], 0.0, inner, canvas), None);
        let xf = Xform { origin: canvas.min, pan: Vec2::new(40.0, -20.0), zoom: 2.0 };
        assert_eq!(xf.to_graph(Pos2::new(200.0, 200.0)), Pos2::new(-20.0, 60.0));
    }

    #[test]
    fn dropped_folders_create_sources_and_schedule_scans() {
        let mut session = crate::session::tests::demo_session();
        session.new_project();
        let before = crate::node_ui::source_states(&session.project.graph);
        let paths = vec![std::path::PathBuf::from("/test/a"), std::path::PathBuf::from("/test/b")];
        add_dropped_folders(&mut session, Pos2::new(40.0, 60.0), &paths, None, Xform { origin: Pos2::ZERO, pan: Vec2::ZERO, zoom: 1.0 });
        let after = crate::node_ui::source_states(&session.project.graph);
        let scans = crate::node_ui::scans_needed(&before, &after, &|_, _| false);
        assert_eq!(scans.len(), 2);
        assert!(paths.iter().all(|p| scans.iter().any(|(folder, _)| folder == p)));
        let created: Vec<_> = session.project.graph.nodes().filter(|n| crate::node_ui::source_folder(n).is_some_and(|f| f == "/test/a" || f == "/test/b")).collect();
        assert_eq!(created.len(), 2);
        assert_eq!(created[0].pos, [40.0, 60.0]);
        assert_eq!(created[1].pos, [40.0, 220.0]);
        assert!(session.dirty);
    }

    #[test]
    fn folder_snap_adds_to_occupied_collection_and_undoes_atomically() {
        let mut g = Graph::new();
        let occupied = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        let free = g.add_node(NodeKind::Contrast, [300.0, 30.0]);
        let old = g.add_node(NodeKind::Source, [-400.0, 0.0]);
        g.connect_ports(old, 0, occupied, 0).unwrap();
        let mut h = Harness::new(g);
        let original = h.s.project.graph.clone();
        let xf = Xform { origin: Pos2::ZERO, pan: Vec2::ZERO, zoom: 1.0 };
        let pos = Pos2::new(104.0, 0.0);
        assert_eq!(folder_target(&h.s.project.graph, None, pos, xf), Some((occupied, 0)));
        add_dropped_folders(&mut h.s, pos, &["/test/new".into()], None, xf);
        h.hist.commit_if_changed(&h.s.project.graph, false);
        let added = h.s.selected_node.unwrap();
        assert_eq!(h.s.project.graph.input_of(free, 0), None);
        assert_eq!(h.s.project.graph.input_edges(occupied, 0).map(|edge| edge.from).collect::<Vec<_>>(), vec![old, added]);
        assert!(h.s.project.graph.node(old).is_some());
        assert_eq!(h.hist.undo().unwrap(), original);
        assert_eq!(folder_target(&original, None, Pos2::new(-1000.0, -1000.0), xf), None);
        let mut s = crate::session::tests::demo_session();
        s.new_project();
        let before = s.project.graph.edges().len();
        add_dropped_folders(&mut s, Pos2::new(-1000.0, -1000.0), &["/test/free".into()], None, xf);
        assert_eq!(s.project.graph.edges().len(), before);
    }

    #[derive(Debug)]
    struct TestDroppedFile(std::path::PathBuf);

    impl egui::DroppedFile for TestDroppedFile {
        fn path(&self) -> &std::path::Path { &self.0 }
        fn bytes(&self) -> Result<Vec<u8>, String> { std::fs::read(&self.0).map_err(|e| e.to_string()) }
    }

    #[test]
    fn folder_hover_and_drop_choose_same_non_destructive_target() {
        let mut g = Graph::new();
        let single = g.add_node(NodeKind::Merge, [400.0, 100.0]);
        let collection = g.add_node(NodeKind::Exposure, [400.0, 120.0]);
        let free = g.add_node(NodeKind::Contrast, [400.0, 150.0]);
        let old = g.add_node(NodeKind::Source, [20.0, 300.0]);
        g.connect_ports(old, 0, single, 0).unwrap();
        g.connect_ports(old, 0, collection, 0).unwrap();
        let mut h = Harness::new(g);
        h.ed.pan = Vec2::ZERO;
        h.ed.zoom = 1.0;
        h.ed.auto_framed = false;
        let before = h.s.project.graph.clone();
        let dest = input_port(before.node(collection).unwrap(), 0);
        let blocked = input_port(before.node(single).unwrap(), 0);
        let position = blocked - output_port([0.0, 0.0], 0).to_vec2();
        assert_eq!(folder_target(&before, None, position, h.xf()), Some((collection, 0)));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_owned();
        let steps = h.hist.undo_len();
        let shapes = h.frame_files(vec![Event::PointerMoved(position)], vec![egui::HoveredFile { path: Some(path.clone()), ..Default::default() }], vec![]);
        let expected = wire_points(output_port([position.x, position.y], 0), dest, 1.0);
        // Compare with a tolerance: egui rounds positions to physical pixels, which differs by platform.
        let close = |a: &[Pos2; 4]| a.iter().zip(expected.iter()).all(|(p, q)| (*p - *q).length() < 1.0);
        let beziers: Vec<[Pos2; 4]> = shapes.iter().filter_map(|s| match &s.shape { egui::Shape::CubicBezier(b) => Some(b.points), _ => None }).collect();
        assert!(beziers.iter().any(close), "preview must paint the selected wire {expected:?}; painted {beziers:?}");
        assert_eq!(h.s.project.graph, before);
        h.frame_files(vec![], vec![], vec![std::sync::Arc::new(TestDroppedFile(path))]);
        let added = h.s.selected_node.unwrap();
        assert_eq!(h.s.project.graph.input_edges(collection, 0).map(|e| e.from).collect::<Vec<_>>(), vec![old, added]);
        assert_eq!(h.s.project.graph.input_of(single, 0), Some(old));
        assert_eq!(h.s.project.graph.input_of(free, 0), None);
        assert_eq!(h.hist.undo_len(), steps + 1);
        assert_eq!(h.hist.undo().unwrap(), before);
    }

    #[test]
    fn folder_reach_is_in_graph_units_at_every_zoom() {
        let mut g = Graph::new();
        let target = g.add_node(NodeKind::Contrast, [500.0, 300.0]);
        let port = input_port(g.node(target).unwrap(), 0);
        let ghost_at = |d: f32| port - Vec2::new(d, 0.0) - output_port([0.0, 0.0], 0).to_vec2();
        for zoom in [0.5_f32, 1.0, 2.0] {
            let xf = Xform { origin: Pos2::new(30.0, 20.0), pan: Vec2::new(-10.0, 5.0), zoom };
            // The old reach was 48 points; the new one is FOLDER_SNAP_UNITS graph units.
            assert_eq!(folder_target(&g, None, ghost_at(FOLDER_SNAP_UNITS - 2.0), xf), Some((target, 0)), "inside at zoom {zoom}");
            assert_eq!(folder_target(&g, None, ghost_at(100.0), xf), Some((target, 0)), "100 units at zoom {zoom}");
            assert_eq!(folder_target(&g, None, ghost_at(FOLDER_SNAP_UNITS + 2.0), xf), None, "beyond at zoom {zoom}");
        }
        const { assert!(FOLDER_SNAP_UNITS >= 2.0 * 48.0) };
    }

    #[test]
    fn folder_drop_at_extended_reach_connects_additively_and_beyond_does_not() {
        let mut g = Graph::new();
        let target = g.add_node(NodeKind::Exposure, [600.0, 0.0]);
        let old = g.add_node(NodeKind::Source, [0.0, 300.0]);
        g.connect_ports(old, 0, target, 0).unwrap();
        let port = input_port(g.node(target).unwrap(), 0);
        let xf = Xform { origin: Pos2::ZERO, pan: Vec2::ZERO, zoom: 1.0 };
        let near = port - Vec2::new(110.0, 0.0) - output_port([0.0, 0.0], 0).to_vec2();
        let far = port - Vec2::new(130.0, 0.0) - output_port([0.0, 0.0], 0).to_vec2();
        let mut s = crate::session::tests::demo_session();
        s.new_project();
        s.project.graph = g;
        add_dropped_folders(&mut s, near, &["/test/near".into()], None, xf);
        let added = s.selected_node.unwrap();
        assert_eq!(s.project.graph.input_edges(target, 0).map(|e| e.from).collect::<Vec<_>>(), vec![old, added]);
        let edges = s.project.graph.edges().len();
        add_dropped_folders(&mut s, far, &["/test/far".into()], None, xf);
        assert_eq!(s.project.graph.edges().len(), edges, "beyond the reach nothing connects");
    }

    fn room_graph(insert_x: f32) -> (Graph, NodeId, NodeId, NodeId, NodeId, NodeId) {
        // src -> exp -> {a, b} -> c (diamond), plus an upstream-only node.
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        let a = g.add_node(NodeKind::Contrast, [600.0, -100.0]);
        let b = g.add_node(NodeKind::Contrast, [600.0, 100.0]);
        let c = g.add_node(NodeKind::Merge, [900.0, 0.0]);
        g.connect(src, exp, 0).unwrap();
        g.connect(exp, a, 0).unwrap();
        g.connect(exp, b, 0).unwrap();
        g.connect(a, c, 0).unwrap();
        g.connect(b, c, 1).unwrap();
        let ins = g.add_node(NodeKind::HueSaturation, [insert_x, 400.0]);
        (g, src, exp, a, c, ins)
    }

    #[test]
    fn splice_into_tight_gap_shifts_downstream_chain_once() {
        let (mut g, src, exp, a, c, ins) = room_graph(230.0);
        let before = g.clone();
        let edge = *g.input_edges(exp, 0).next().unwrap();
        g.splice_edge(edge, ins, 0, 0).unwrap();
        make_room_after_splice(&mut g, None, ins);
        let dx = 230.0 + NODE_W + ROOM_GAP - 300.0;
        for id in [exp, a, c] {
            assert_eq!(g.node(id).unwrap().pos[0], before.node(id).unwrap().pos[0] + dx);
            assert_eq!(g.node(id).unwrap().pos[1], before.node(id).unwrap().pos[1]);
        }
        let b = g.nodes().find(|n| n.pos[1] == 100.0).unwrap();
        assert_eq!(b.pos[0], 600.0 + dx, "branch shifted exactly once");
        assert_eq!(g.node(src).unwrap().pos, before.node(src).unwrap().pos, "upstream stays");
        assert_eq!(g.node(ins).unwrap().pos, [230.0, 400.0]);
    }

    #[test]
    fn splice_with_enough_gap_moves_nothing() {
        let (mut g, _, exp, _, _, ins) = room_graph(40.0);
        let edge = *g.input_edges(exp, 0).next().unwrap();
        g.splice_edge(edge, ins, 0, 0).unwrap();
        let spliced = g.clone();
        make_room_after_splice(&mut g, None, ins);
        assert_eq!(g, spliced);
    }

    #[test]
    fn unrelated_node_is_pushed_only_when_the_shift_would_overlap_it() {
        let (mut g, _, exp, _, _, ins) = room_graph(230.0);
        let clear = g.add_node(NodeKind::Source, [300.0, 900.0]); // far below: untouched
        let blocker = g.add_node(NodeKind::Source, [500.0, 0.0]); // sits where exp moves to
        let edge = *g.input_edges(exp, 0).next().unwrap();
        g.splice_edge(edge, ins, 0, 0).unwrap();
        make_room_after_splice(&mut g, None, ins);
        assert_eq!(g.node(clear).unwrap().pos, [300.0, 900.0]);
        assert!(g.node(blocker).unwrap().pos[0] > 500.0);
        let (e, k) = (g.node(exp).unwrap(), g.node(blocker).unwrap());
        assert!(!Rect::from_min_size(Pos2::new(e.pos[0], e.pos[1]), actual_node_size(e)).intersects(Rect::from_min_size(Pos2::new(k.pos[0], k.pos[1]), actual_node_size(k))));
    }

    #[test]
    fn dropping_a_node_on_a_tight_wire_makes_room_as_one_undo_step() {
        let (mut g, src, exp, ..) = loose_graph();
        let insert = g.add_node(NodeKind::Contrast, [230.0, 170.0]);
        g.connect(src, exp, 0).unwrap();
        let out = g.nodes().find(|n| n.kind == NodeKind::Output).unwrap().id;
        g.connect(exp, out, 0).unwrap();
        let original = g.clone();
        let mut h = Harness::new(g);
        let from = h.node_title_pos(insert);
        let wire = h.out_port(src).lerp(h.in_port(exp, 0), 0.5);
        h.drag(from, wire - Vec2::new(0.0, 20.0) * h.xf().zoom);
        let graph = &h.s.project.graph;
        assert_eq!(graph.input_of(insert, 0), Some(src));
        let (i, e, o) = (graph.node(insert).unwrap(), graph.node(exp).unwrap(), graph.node(out).unwrap());
        assert!(e.pos[0] >= i.pos[0] + NODE_W + ROOM_GAP - 0.01, "gap to the inserted node");
        assert_eq!(o.pos[0] - e.pos[0], 300.0, "chain keeps its spacing");
        assert_eq!(graph.node(src).unwrap().pos, [0.0, 0.0]);
        assert_eq!(h.hist.undo().unwrap(), original, "one undo restores positions and wire");
    }

    #[test]
    fn transform_roundtrip_and_zoom_anchor() {
        let mut x = Xform { origin: Pos2::new(100.0, 50.0), pan: Vec2::new(20.0, -10.0), zoom: 1.0 };
        let p = Pos2::new(37.0, 91.0);
        assert!((x.to_graph(x.to_screen(p)) - p).length() < 1e-4);
        let cursor = Pos2::new(400.0, 300.0);
        let before = x.to_graph(cursor);
        x.zoom_at(cursor, 2.5);
        assert!((x.to_graph(cursor) - before).length() < 1e-3);
        assert_eq!(x.zoom, 2.5);
    }

    #[test]
    fn exposed_ports_layout_hit_testing_and_removal() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        let input = g.expose_parameter(exp, "ev", PortType::Images).unwrap();
        let output = g.expose_output(src, 0, "Luma").unwrap();
        g.connect_ports(src, output, exp, input).unwrap();
        let n = g.node(exp).unwrap();
        assert!(input_port(n, input).y < n.pos[1] + actual_node_size(n).y);
        let p = input_port(n, input);
        assert_eq!(nearest_input(&[(exp, input, p, PortType::Images)], p, 1.0, Some(PortType::Images)).unwrap().1, input);
        assert_eq!(compatible_port(&g, ConnDrag::FromOutput(src, output, None), NodeKind::Exposure), Some(0));
        assert!(g.remove_exposed_input(exp, input));
        assert!(g.edges().is_empty());
        let next = g.expose_parameter(exp, "ev", PortType::Images).unwrap();
        assert!(next > input);
        assert!(g.node(exp).unwrap().input_type(input).is_none());
    }

    fn port_control(h: &Harness, id: NodeId, name: &'static str) -> Rect {
        h.ctx.data(|d| d.get_temp(egui::Id::unique(("port_control", id, name))).expect(name))
    }

    #[test]
    fn per_node_timing_is_drawn_under_each_node_and_hidden_when_off() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [40.0, 40.0]);
        let exp = g.add_node(NodeKind::Exposure, [300.0, 40.0]);
        g.connect(src, exp, 0).unwrap();
        let mut h = Harness::new(g);
        let pill = |h: &Harness, id: NodeId| h.ctx.data(|d| d.get_temp::<Rect>(egui::Id::unique(("timing_pill", id.0))));
        assert!(pill(&h, exp).is_none(), "no timing labels while the debug option is off");
        let row = |node, ms: u64, computed, cache_hits| rawgraph_engine::NodeTiming { node, cpu: std::time::Duration::from_millis(ms), computed, cache_hits };
        let t = NodeTimings::new(&[row(src, 0, 0, 1), row(exp, 12, 1, 0)], false);
        assert_eq!(t.label(exp).unwrap().0, "12 ms");
        assert_eq!(t.label(src).unwrap().0, "cached");
        assert_eq!(t.label(exp).unwrap().1, Color32::from_rgb(235, 110, 95), "the node with most of the time is highlighted");
        h.ed.timings = Some(t);
        h.settle();
        let node_rect = |h: &Harness, id: NodeId| {
            let n = h.s.project.graph.node(id).unwrap();
            let xf = h.xf();
            Rect::from_min_size(xf.to_screen(Pos2::new(n.pos[0], n.pos[1])), actual_node_size(n) * xf.zoom)
        };
        let (rect, p) = (node_rect(&h, exp), pill(&h, exp).expect("timing pill drawn"));
        assert!(p.top() >= rect.bottom() && (p.right() - rect.right()).abs() < 1e-3, "pill sits right under the node");
        assert!(pill(&h, src).is_some());
    }

    #[test]
    fn inset_port_tabs_open_menus_without_selecting_or_dragging_the_node() {
        let (graph, src, id, _) = loose_graph();
        let mut h = Harness::new(graph);
        h.click(h.node_title_pos(src));
        let original = h.s.project.graph.node(id).unwrap().pos;
        let xf = h.xf();
        let node_rect = Rect::from_min_size(xf.to_screen(Pos2::from(original)), node_size(NodeKind::Exposure) * xf.zoom);
        let title_rect = Rect::from_min_size(node_rect.min, Vec2::new(node_rect.width(), TITLE_H * xf.zoom));
        let input = port_control(&h, id, "input");
        let output = port_control(&h, id, "output");
        let mode = port_control(&h, id, "mode");
        for tab in [input, output] {
            assert!(title_rect.contains_rect(tab));
            assert!(node_rect.shrink(4.0 * xf.zoom).contains_rect(tab));
            assert!((tab.width() - TAB_SIZE * xf.zoom).abs() < 1e-4);
            assert!((tab.center().y - title_rect.center().y).abs() < 1e-4);
        }
        assert!((input.left() - node_rect.left() - TAB_INSET * xf.zoom).abs() < 1e-4);
        assert!((node_rect.right() - output.right() - TAB_INSET * xf.zoom).abs() < 1e-4);
        assert!(output.left() - mode.right() >= TITLE_GAP * xf.zoom - 1e-4);

        h.drag(input.center(), input.center() + Vec2::new(65.0, 20.0));
        assert_eq!(h.s.selected_node, Some(src));
        assert_eq!(h.s.project.graph.node(id).unwrap().pos, original);
        h.click(input.center());
        assert_eq!(h.s.selected_node, Some(src));
        h.click(port_control(&h, id, "input_item").center());
        let node = h.s.project.graph.node(id).unwrap();
        let port = node.kind.inputs().len();
        assert_eq!(node.exposed_inputs()[0].as_ref().unwrap().parameter, "ev");
        assert_eq!(summary_rows(node, h.s.current_image()), vec![("Exposure".into(), "0.00 EV".into())]);
        let row_y = h.ctx.data(|d| d.get_temp::<f32>(egui::Id::unique(("parameter_row", id))).unwrap());
        assert!((port_control(&h, id, "parameter_port").center().y - row_y).abs() < 1e-4);
        assert!((h.in_port(id, port).y - row_y).abs() < 1e-4);

        h.click(output.center());
        assert_eq!(h.s.selected_node, Some(src));
        h.click(port_control(&h, id, "output_item").center());
        let node = h.s.project.graph.node(id).unwrap();
        assert_eq!(node.exposed_outputs()[0].as_ref().unwrap().label, "Luma");
        assert_eq!(node.pos, original);
        let undo_output = h.hist.undo().unwrap();
        assert!(undo_output.node(id).unwrap().exposed_outputs().iter().flatten().next().is_none());
        assert_eq!(undo_output.node(id).unwrap().exposed_inputs()[0].as_ref().unwrap().parameter, "ev");
        let undo_input = h.hist.undo().unwrap();
        assert!(undo_input.node(id).unwrap().exposed_inputs().iter().flatten().next().is_none());
    }

    #[test]
    fn dragging_a_wire_to_and_from_an_inline_parameter_port() {
        let (mut graph, src, id, _) = loose_graph();
        let port = graph.expose_parameter(id, "ev", PortType::Images).unwrap();
        let mut h = Harness::new(graph);
        let image = h.s.current_image();
        h.s.project.graph.node_mut(id).unwrap().set_param("ev", image, 1.51);
        h.settle();
        assert_eq!(summary_rows(h.s.project.graph.node(id).unwrap(), image), vec![("Exposure".into(), "1.51 EV".into())]);
        let source = h.out_port(src);
        let parameter = port_control(&h, id, "parameter_port").center();
        h.drag(source, parameter);
        assert_eq!(h.s.project.graph.input_edge(id, port), Some((src, 0)));
        h.drag(parameter, h.in_port(id, 0));
        assert_eq!(h.s.project.graph.input_edge(id, port), None);
        assert_eq!(h.s.project.graph.input_edge(id, 0), Some((src, 0)));
    }

    #[test]
    fn all_exposed_develop_parameters_fit_and_removed_slots_leave_no_gap() {
        let mut graph = Graph::new();
        // Presence: both parameters exposed; Tone: four. Use the four-slider Tone node.
        let id = graph.add_node(NodeKind::DevelopTone, [0.0, 0.0]);
        let keys = Graph::supported_parameter_inputs(NodeKind::DevelopTone);
        let ports: Vec<_> = keys.iter().map(|key| graph.expose_parameter(id, key, PortType::Images).unwrap()).collect();
        let image = ImageId(1);
        let node = graph.node_mut(id).unwrap();
        let rows = summary_rows(node, image);
        assert_eq!(rows.len(), 4); // Four exposed parameters, nothing left over.
        for (i, (&port, key)) in ports.iter().zip(keys).enumerate() {
            assert_eq!(rows[i].0, node.kind.param_spec(key).unwrap().label);
            assert_eq!(input_port(node, port).y, parameter_row_y(node, i));
        }
        assert!(parameter_row_y(node, 3) < actual_node_size(node).y);
        assert!(graph.remove_exposed_input(id, ports[0]));
        let node = graph.node(id).unwrap();
        assert_eq!(input_port(node, ports[1]).y, parameter_row_y(node, 0));
    }

    #[test]
    fn ports_lie_on_the_node_edges() {
        for kind in NodeKind::ALL {
            let size = node_size(kind);
            let origin = [0.0, 0.0];
            for i in 0..kind.inputs().len() {
                let p = builtin_input_port(origin, i);
                assert_eq!(p.x, 0.0);
                assert!(p.y > TITLE_H && p.y < size.y, "{kind:?} input {i} inside node");
            }
            assert_eq!(output_port(origin, 0).x, NODE_W);
            for port in 0..kind.outputs().len() {
                assert!(output_port(origin, port).y < size.y, "{kind:?} output {port} inside node");
            }
        }
    }

    #[test]
    fn fit_view_contains_a_graph_that_fits_at_a_readable_zoom() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [240.0, 0.0]);
        g.connect(a, b, 0).unwrap();
        let content = bounds(&g).unwrap();
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 400.0));
        let (pan, zoom) = fit_view(content, viewport, None);
        assert_eq!(zoom, 0.77, "automatic framing must not enlarge a graph past the default scale");
        assert_eq!(GraphEditor::default().zoom, zoom);
        let tl = content.min.to_vec2() * zoom + pan;
        let br = content.max.to_vec2() * zoom + pan;
        assert!(tl.x >= 0.0 && tl.y >= 0.0, "{tl:?}");
        assert!(br.x <= viewport.width() && br.y <= viewport.height(), "{br:?} in {viewport:?}");
    }

    #[test]
    fn automatic_zoom_never_drops_below_the_readable_minimum() {
        let g = demo_graph();
        let content = bounds(&g).unwrap();
        // Wide graph, small viewports: the zoom stops at the minimum.
        for size in [Vec2::new(900.0, 300.0), Vec2::new(600.0, 250.0), Vec2::new(400.0, 200.0)] {
            let viewport = Rect::from_min_size(Pos2::ZERO, size);
            let (_, zoom) = fit_view(content, viewport, None);
            assert!(zoom >= MIN_READABLE_ZOOM - 1e-6, "{zoom} in {size:?}");
        }

        // With a focus, the focused node stays on screen after panning.
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(700.0, 300.0));
        let target = g.nodes().nth(5).unwrap();
        let focus = Rect::from_min_size(Pos2::new(target.pos[0], target.pos[1]), node_size(target.kind));
        let (pan, zoom) = fit_view(content, viewport, Some(focus));
        assert_eq!(zoom, MIN_READABLE_ZOOM);
        let left = focus.min.x * zoom + pan.x;
        let right = focus.max.x * zoom + pan.x;
        assert!(left >= 0.0 && right <= viewport.width(), "focused node at {left}..{right}");
        // Without a focus the graph starts at its left end.
        let (pan, _) = fit_view(content, viewport, None);
        assert!((content.min.x * MIN_READABLE_ZOOM + pan.x - FRAME_MARGIN).abs() < 1e-3);
        // A focus beyond the content cannot push the graph out of the viewport.
        let (pan, _) = fit_view(content, viewport, Some(Rect::from_min_size(Pos2::new(1e6, 0.0), Vec2::new(10.0, 10.0))));
        assert!(content.max.x * MIN_READABLE_ZOOM + pan.x >= viewport.width() - FRAME_MARGIN - 1e-3);
    }

    // ---- headless interaction tests: the editor is driven with synthetic input ----

    use eframe::egui::{Event, PointerButton};
    use std::sync::Arc;

    struct Harness {
        ctx: egui::Context,
        ed: GraphEditor,
        s: Session,
        st: Status,
        t: f64,
        pos: Pos2,
        mods: Modifiers,
        last_mods: Modifiers,
        other_input: Option<String>,
        hist: crate::history::History,
    }

    impl Harness {
        fn new(graph: Graph) -> Self {
            let mut h = Self {
                ctx: egui::Context::default(),
                ed: GraphEditor::default(),
                s: {
                    let mut p = rawgraph_project::Project::new();
                    p.graph = graph;
                    Session::new(p, Arc::new(crate::provider::FileProvider::new(1 << 20)))
                },
                st: Status::default(),
                t: 0.0,
                pos: Pos2::new(5.0, 5.0),
                mods: Modifiers::NONE,
                last_mods: Modifiers::NONE,
                other_input: None,
                hist: crate::history::History::new(&Graph::new()),
            };
            h.hist.reset(&h.s.project.graph);
            h.ed.use_system_clipboard = false;
            h.settle();
            h
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.frame_files(events, Vec::new(), Vec::new());
        }

        fn frame_files(&mut self, mut events: Vec<Event>, hovered_files: Vec<egui::HoveredFile>, dropped_files: Vec<egui::DroppedFileHandle>) -> Vec<egui::epaint::ClippedShape> {
            if self.mods != self.last_mods {
                events.insert(0, Event::ModifiersChanged(self.mods));
                self.last_mods = self.mods;
            }
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 500.0))),
                time: Some(self.t),
                events,
                hovered_files,
                dropped_files,
                ..Default::default()
            };
            self.t += 0.04;
            let (ed, s, st, other_input) = (&mut self.ed, &mut self.s, &mut self.st, &mut self.other_input);
            let out = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                    if let Some(text) = other_input {
                        ui.add(egui::TextEdit::singleline(text).id(egui::Id::unique("test_other_input")));
                    }
                    ed.show(ui, s, st);
                });
            });
            let shapes = out.shapes.clone();
            out.drop_without_applying_deltas();
            let gesture = self.ctx.input(|i| i.pointer.any_down());
            self.hist.commit_if_changed(&self.s.project.graph, gesture);
            // After every frame (every edit the editor made): the group rules hold and the saved graph opens again.
            let graph = &self.s.project.graph;
            if graph.has_groups() {
                if let Err(e) = graph.check_group_structure() {
                    panic!("the editor broke the group rules: {e}");
                }
                if let Err(e) = Graph::from_json(&graph.to_json()) {
                    panic!("the graph the editor left cannot be opened again: {e}");
                }
            }
            shapes
        }

        fn settle(&mut self) {
            for _ in 0..6 {
                self.frame(vec![]);
            }
        }

        fn xf(&self) -> Xform {
            Xform { origin: Pos2::ZERO, pan: self.ed.pan, zoom: self.ed.zoom }
        }

        fn move_to(&mut self, p: Pos2) {
            self.pos = p;
            self.frame(vec![Event::PointerMoved(p)]);
        }

        fn button(&mut self, pressed: bool) {
            let ev = Event::PointerButton { pos: self.pos, button: PointerButton::Primary, pressed, modifiers: self.mods };
            self.frame(vec![ev]);
        }

        fn key(&mut self, key: Key) {
            let ev = Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: Modifiers::NONE };
            self.frame(vec![ev]);
        }

        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.move_to(from);
            self.button(true);
            self.move_to(from + (to - from) * 0.1);
            self.move_to(from + (to - from) * 0.6);
            self.move_to(to);
            self.button(false);
            self.settle();
        }

        fn click(&mut self, p: Pos2) {
            self.move_to(p);
            self.button(true);
            self.button(false);
            self.settle();
        }

        fn node_title_pos(&self, id: NodeId) -> Pos2 {
            let n = self.s.project.graph.node(id).unwrap();
            self.xf().to_screen(Pos2::new(n.pos[0] + 60.0, n.pos[1] + TITLE_H / 2.0))
        }

        fn out_port(&self, id: NodeId) -> Pos2 {
            self.xf().to_screen(output_port(self.s.project.graph.node(id).unwrap().pos, 0))
        }

        fn out_port_n(&self, id: NodeId, port: usize) -> Pos2 {
            self.xf().to_screen(output_port(self.s.project.graph.node(id).unwrap().pos, port))
        }

        fn in_port(&self, id: NodeId, port: usize) -> Pos2 {
            self.xf().to_screen(input_port(self.s.project.graph.node(id).unwrap(), port))
        }
    }

    #[test]
    fn wire_click_ctrl_space_cancel_and_insert_undo() {
        let (mut g, src, exp, _) = loose_graph();
        g.connect(src, exp, 0).unwrap();
        let original = g.clone();
        let edge = g.edges()[0];
        let mut h = Harness::new(g);
        let p = h.out_port(src).lerp(h.in_port(exp, 0), 0.5);
        h.click(p);
        assert_eq!(h.ed.selected_wire, Some(edge));
        h.mods = Modifiers::CTRL;
        h.frame(vec![Event::Key { key: Key::Space, physical_key: Some(Key::Space), pressed: true, repeat: false, modifiers: Modifiers::CTRL }]);
        assert!(h.ed.search.is_some());
        assert_eq!(splice_ports(&h.s.project.graph, edge, NodeKind::Exposure, None), Some((0, 0)));
        assert_eq!(splice_ports(&h.s.project.graph, edge, NodeKind::Source, None), None);
        assert_eq!(splice_ports(&h.s.project.graph, edge, NodeKind::Output, None), None);
        h.mods = Modifiers::NONE;
        h.key(Key::Escape);
        assert_eq!(h.s.project.graph, original);
        h.mods = Modifiers::CTRL;
        h.frame(vec![Event::Key { key: Key::Space, physical_key: Some(Key::Space), pressed: true, repeat: false, modifiers: Modifiers::CTRL }]);
        h.mods = Modifiers::NONE;
        h.frame(vec![Event::Text("exposure".to_owned())]);
        h.key(Key::Enter);
        let added = h.s.selected_node.unwrap();
        assert_eq!(h.s.project.graph.node(added).unwrap().kind, NodeKind::Exposure);
        assert_eq!(h.s.project.graph.edges().len(), 2);
        assert!(h.s.project.graph.edges().contains(&rawgraph_core::graph::Edge { from: src, from_port: 0, to: added, to_port: 0 }));
        assert!(h.s.project.graph.edges().contains(&rawgraph_core::graph::Edge { from: added, from_port: 0, to: exp, to_port: 0 }));
        assert_eq!(h.hist.undo().unwrap(), original);
    }

    fn node_splice_highlight(shapes: &[egui::epaint::ClippedShape]) -> bool {
        shapes.iter().any(|s| matches!(&s.shape, egui::Shape::CubicBezier(curve)
            if curve.stroke == egui::epaint::PathStroke::new(4.0, COLOR_INSERT)))
    }

    #[test]
    fn node_splice_highlights_exact_wire_and_undoes_move_and_insert() {
        let (mut g, src, exp, _) = loose_graph();
        let insert = g.add_node(NodeKind::Contrast, [230.0, 170.0]);
        let other = g.add_node(NodeKind::Source, [0.0, 280.0]);
        g.node_mut(exp).unwrap().pos = [620.0, 0.0];
        g.connect(src, exp, 0).unwrap();
        g.connect(other, exp, 0).unwrap();
        let original = g.clone();
        let mut h = Harness::new(g);
        let from = h.node_title_pos(insert);
        let wire = h.out_port(src).lerp(h.in_port(exp, 0), 0.5);
        // Grab by the title, not at the wire: the body itself crosses the wire.
        let to = wire - Vec2::new(0.0, 20.0) * h.xf().zoom;
        h.move_to(from);
        h.button(true);
        h.move_to(from.lerp(to, 0.5));
        h.pos = to;
        let shapes = h.frame_files(vec![Event::PointerMoved(to)], vec![], vec![]);
        assert!(node_splice_highlight(&shapes));
        assert_eq!(h.s.project.graph.edges(), original.edges(), "preview does not edit wires");
        h.button(false);
        h.settle();
        let graph = &h.s.project.graph;
        assert_eq!(graph.input_of(insert, 0), Some(src));
        assert_eq!(graph.input_edges(exp, 0).map(|e| e.from).collect::<Vec<_>>(), vec![insert, other]);
        assert_ne!(graph.node(insert).unwrap().pos, original.node(insert).unwrap().pos);
        assert_eq!(h.hist.undo().unwrap(), original);
    }

    #[test]
    fn node_splice_declines_occupied_inputs_and_cycles() {
        let (mut g, src, exp, _) = loose_graph();
        let insert = g.add_node(NodeKind::Contrast, [230.0, 170.0]);
        let other = g.add_node(NodeKind::Source, [0.0, 280.0]);
        g.node_mut(exp).unwrap().pos = [620.0, 0.0];
        g.connect(src, exp, 0).unwrap();
        g.connect(other, insert, 0).unwrap();
        let mut h = Harness::new(g);
        let edges = h.s.project.graph.edges().to_vec();
        let wire = h.out_port(src).lerp(h.in_port(exp, 0), 0.5);
        h.drag(h.node_title_pos(insert), wire);
        assert_eq!(h.s.project.graph.edges(), edges);

        let mut g = h.s.project.graph.clone();
        g.disconnect(insert, 0);
        let head = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        g.disconnect(exp, 0);
        g.connect(insert, head, 0).unwrap();
        g.connect(head, exp, 0).unwrap();
        let e = *g.input_edges(exp, 0).next().unwrap();
        let old = g.clone();
        assert!(matches!(g.splice_edge(e, insert, 0, 0), Err(rawgraph_core::graph::GraphError::WouldCycle)));
        assert_eq!(g, old);
    }

    #[test]
    fn clicking_blank_canvas_keeps_the_viewed_node() {
        let (g, _, exp, _) = loose_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(exp));
        h.click(Pos2::new(450.0, 420.0));
        assert_eq!(h.s.selected_node, Some(exp));
        assert_eq!(h.s.target_node(), Some(exp));
    }

    fn loose_graph() -> (Graph, NodeId, NodeId, NodeId) {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        let out = g.add_node(NodeKind::Output, [600.0, 0.0]);
        (g, src, exp, out)
    }

    #[test]
    fn dragging_from_output_to_input_connects() {
        let (g, src, exp, _) = loose_graph();
        let mut h = Harness::new(g);
        let (from, to) = (h.out_port(src), h.in_port(exp, 0));
        h.drag(from, to);
        assert_eq!(h.s.project.graph.input_of(exp, 0), Some(src));
    }

    #[test]
    fn dropping_an_output_on_blank_canvas_adds_and_wires_a_node() {
        let (g, src, _, _) = loose_graph();
        let mut h = Harness::new(g);
        h.drag(h.out_port(src), Pos2::new(450.0, 420.0));
        assert!(h.ed.search.is_some());
        h.frame(vec![Event::Text("Exposure".to_owned())]);
        h.key(Key::Enter);
        let added = h.s.selected_node.expect("the added node is selected");
        assert_eq!(h.s.project.graph.nodes().count(), 4);
        assert_eq!(h.s.project.graph.node(added).unwrap().kind, NodeKind::Exposure);
        assert_eq!(h.s.project.graph.input_of(added, 0), Some(src));
    }

    #[test]
    fn dragging_a_wire_off_an_input_preserves_it_until_confirmed() {
        let (mut g, src, exp, _) = loose_graph();
        g.connect(src, exp, 0).unwrap();
        let mut h = Harness::new(g);
        let from = h.in_port(exp, 0);
        h.drag(from, Pos2::new(450.0, 420.0));
        assert_eq!(h.s.project.graph.input_of(exp, 0), Some(src));
        assert!(h.ed.search.is_some());
    }

    #[test]
    fn dragging_a_node_moves_it_and_selects_it() {
        let (g, _, exp, _) = loose_graph();
        let mut h = Harness::new(g);
        let before = h.s.project.graph.node(exp).unwrap().pos;
        let from = h.node_title_pos(exp);
        let zoom = h.ed.zoom;
        h.drag(from, from + Vec2::new(60.0, 40.0));
        let after = h.s.project.graph.node(exp).unwrap().pos;
        assert!((after[0] - before[0] - 60.0 / zoom).abs() < 2.0, "{before:?} -> {after:?}");
        assert!((after[1] - before[1] - 40.0 / zoom).abs() < 2.0);
        assert_eq!(h.s.selected_node, Some(exp));
    }

    #[test]
    fn backspace_deletes_the_selection_including_the_last_source() {
        let (g, src, exp, _) = loose_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(exp));
        assert_eq!(h.s.selected_node, Some(exp));
        h.key(Key::Backspace);
        assert!(h.s.project.graph.node(exp).is_none());
        h.click(h.node_title_pos(src));
        h.key(Key::Backspace);
        assert!(h.s.project.graph.node(src).is_none());
        assert!(!h.st.current().is_some_and(|(_, error)| error));
        assert!(h.hist.undo().unwrap().node(src).is_some());
    }

    #[test]
    fn single_click_views_a_node() {
        let (g, _, exp, _) = loose_graph();
        let mut h = Harness::new(g);
        let p = h.node_title_pos(exp);
        h.click(p);
        assert_eq!(h.s.target_node(), Some(exp));
        assert_eq!(h.s.viewed_node, None);
    }

    #[test]
    fn tab_search_adds_the_typed_node() {
        let (g, ..) = loose_graph();
        let mut h = Harness::new(g);
        let before = h.s.project.graph.nodes().count();
        h.move_to(Pos2::new(450.0, 300.0));
        h.ed.open_search = true; // the app sets this from the Tab key
        h.settle();
        assert!(h.ed.search.is_some(), "the search box opens");
        h.frame(vec![Event::Text("fi".to_owned())]);
        h.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("test_canvas_focus")));
        h.frame(vec![Event::Text("lte".to_owned())]);
        assert_eq!(h.ed.search.as_ref().unwrap().query, "filte");
        h.key(Key::Enter);
        h.settle();
        assert_eq!(h.s.project.graph.nodes().count(), before + 1);
        let added = h.s.project.graph.nodes().last().unwrap();
        assert_eq!(added.kind, NodeKind::Blur);
        assert_eq!(h.s.selected_node, Some(added.id));
        assert!(h.ed.search.is_none());
    }

    #[test]
    fn every_node_kind_is_in_exactly_one_menu_group() {
        let groups = node_groups();
        for kind in NodeKind::ALL {
            let n = groups.iter().filter(|(_, ks)| ks.contains(&kind)).count();
            assert_eq!(n, usize::from(kind != NodeKind::Output), "{kind:?}");
        }
        assert_eq!(group_of(NodeKind::Merge), "Collection");
        assert!(groups.iter().any(|(g, ks)| *g == "Effects" && ks.contains(&NodeKind::PixelSort)));
    }

    #[test]
    fn menu_groups_follow_the_category_order() {
        let groups = node_groups();
        let names: Vec<&str> = groups.iter().map(|(g, _)| *g).collect();
        let expected: Vec<&str> = CATEGORY_ORDER.iter().copied().filter(|c| NodeKind::ALL.iter().any(|k| k.category() == *c)).collect();
        assert_eq!(names, expected, "the order given for the menu");
        assert_eq!(names[0], "Input/Output");
        assert_eq!(names[1], "Develop");
        assert_eq!(*names.last().unwrap(), "Generators");
        for (cat, kinds) in &groups {
            assert!(kinds.iter().all(|k| k.category() == *cat));
        }
        let develop = groups.iter().find(|(g, _)| *g == "Develop").unwrap();
        assert_eq!(develop.1, vec![NodeKind::Develop]);
        let tone: Vec<NodeKind> = groups.iter().find(|(g, _)| *g == "Tone").unwrap().1.clone();
        assert!(tone.contains(&NodeKind::Exposure) && tone.contains(&NodeKind::PointCurve) && tone.contains(&NodeKind::DevelopTone));
        let generators = &groups.iter().find(|(g, _)| *g == "Generators").unwrap().1;
        assert_eq!(generators.len(), 5);
        for kind in [NodeKind::Generator, NodeKind::Draw, NodeKind::DepthMap, NodeKind::NormalMap, NodeKind::ColourRange] {
            assert!(generators.contains(&kind));
        }
    }

    #[test]
    fn long_nodes_stay_compact() {
        // Hue / Saturation has 18 parameters but the box shows at most four plus a counter.
        let hs = node_size(NodeKind::HueSaturation);
        let one = node_size(NodeKind::Exposure);
        assert!(hs.y <= one.y + 5.0 * PARAM_H, "{hs:?} vs {one:?}");
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::HueSaturation, [0.0, 0.0]);
        assert!(summary_rows(g.node(id).unwrap(), ImageId(1)).is_empty());
        for spec in NodeKind::HueSaturation.params() {
            g.node_mut(id).unwrap().set_param(spec.name, ImageId(1), spec.max);
        }
        let rows = summary_rows(g.node(id).unwrap(), ImageId(1));
        assert_eq!(rows.len(), 5);
        assert!(rows[4].0.starts_with('\u{2026}') && rows[4].0.contains("+16"));
    }

    #[test]
    fn node_boxes_show_choices_by_label() {
        let mut g = Graph::new();
        let f = g.add_node(NodeKind::MetadataFilter, [0.0, 0.0]);
        let first = ImageId(1);
        let n = g.node_mut(f).unwrap();
        n.set_param("min", first, 100.0);
        n.set_param("max", first, 800.0);
        let rows = summary_rows(g.node(f).unwrap(), first);
        assert_eq!(rows[0], ("ISO".to_owned(), "100 ... 800".to_owned()));
        assert_eq!(rows[1].1, "missing: exclude");
        let n = g.node_mut(f).unwrap();
        n.set_param("invert", first, 1.0);
        n.set_param("missing", first, 1.0);
        assert_eq!(summary_rows(g.node(f).unwrap(), first)[1].1, "inverted, missing: include");
        let e = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        assert!(summary_rows(g.node(e).unwrap(), first).is_empty());
        g.node_mut(e).unwrap().set_param("ev", first, 1.0);
        assert_eq!(summary_rows(g.node(e).unwrap(), first)[0].0, "Exposure");
    }

    #[test]
    fn merge_has_four_input_ports_in_the_box() {
        let size = node_size(NodeKind::Merge);
        for i in 0..4 {
            assert!(builtin_input_port([0.0, 0.0], i).y < size.y);
        }
        assert!(node_size(NodeKind::MetadataFilter).y > node_size(NodeKind::Dehaze).y);
    }

    #[test]
    fn nearest_port_respects_distance() {
        let a = NodeId(1);
        let inputs = vec![(a, 0, Pos2::new(10.0, 10.0), PortType::Images), (a, 1, Pos2::new(10.0, 40.0), PortType::Images)];
        assert_eq!(nearest_input(&inputs, Pos2::new(12.0, 12.0), 1.0, None).map(|x| x.1), Some(0));
        assert!(nearest_input(&inputs, Pos2::new(300.0, 300.0), 1.0, None).is_none());
    }

    /// Source -> Split by Metadata, plus two Exposure nodes and a Merge to wire up.
    fn split_graph_loose() -> (Graph, NodeId, NodeId, NodeId, NodeId, NodeId) {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let split = g.add_node(NodeKind::MetadataSplit, [260.0, 0.0]);
        let a = g.add_node(NodeKind::Exposure, [560.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [560.0, 200.0]);
        let merge = g.add_node(NodeKind::Merge, [860.0, 100.0]);
        g.connect(src, split, 0).unwrap();
        (g, src, split, a, b, merge)
    }

    #[test]
    fn a_split_box_has_seven_output_ports_in_rows_inside_the_box() {
        let size = node_size(NodeKind::MetadataSplit);
        assert!(size.y > node_size(NodeKind::Merge).y, "seven output rows are taller than four input rows: {size:?}");
        assert_eq!(port_rows(NodeKind::MetadataSplit), 7);
        assert_eq!(port_rows(NodeKind::Source), 1);
        assert_eq!(port_rows(NodeKind::Merge), 4);
        let ys: Vec<f32> = (0..7).map(|p| output_port([0.0, 0.0], p).y).collect();
        assert!(ys.windows(2).all(|w| (w[1] - w[0] - ROW_H).abs() < 1e-4), "one row per port: {ys:?}");
        assert!(ys[6] < size.y);
        // Single-output nodes look as before: the one output sits in the first row.
        assert_eq!(output_port([0.0, 0.0], 0), Pos2::new(NODE_W, TITLE_H + 6.0 + ROW_H / 2.0));
    }

    #[test]
    fn dragging_from_a_specific_output_port_connects_that_port() {
        let (g, _, split, a, b, _) = split_graph_loose();
        let mut h = Harness::new(g);
        let (from, to) = (h.out_port_n(split, 1), h.in_port(a, 0));
        h.drag(from, to);
        assert_eq!(h.s.project.graph.input_edge(a, 0), Some((split, 1)), "Range 2 feeds the first Exposure");
        let (from, to) = (h.out_port_n(split, 6), h.in_port(b, 0));
        h.drag(from, to);
        assert_eq!(h.s.project.graph.input_edge(b, 0), Some((split, 6)), "Unmatched feeds the second one");
        assert_eq!(h.s.project.graph.input_edge(a, 0), Some((split, 1)), "the first wire is untouched");
    }

    #[test]
    fn wires_start_at_the_port_they_belong_to() {
        let (mut g, _, split, a, _, _) = split_graph_loose();
        g.connect_ports(split, 3, a, 0).unwrap();
        let h = Harness::new(g);
        let e = h.s.project.graph.edges().iter().find(|e| e.to == a).copied().unwrap();
        assert_eq!(e.from_port, 3);
        let start = h.out_port_n(split, e.from_port);
        let first = h.out_port_n(split, 0);
        assert!((start.y - first.y - 3.0 * ROW_H * h.ed.zoom).abs() < 0.5, "the wire leaves from the fourth row");
    }

    #[test]
    fn dragging_a_wire_off_an_input_and_onto_another_keeps_the_source_port() {
        let (mut g, _, split, a, b, _) = split_graph_loose();
        g.connect_ports(split, 2, a, 0).unwrap();
        let mut h = Harness::new(g);
        let (from, to) = (h.in_port(a, 0), h.in_port(b, 0));
        h.drag(from, to);
        assert_eq!(h.s.project.graph.input_of(a, 0), None, "disconnected from the first input");
        assert_eq!(h.s.project.graph.input_edge(b, 0), Some((split, 2)), "reconnected from the same output port");
    }

    #[test]
    fn dragging_from_an_input_to_an_output_port_picks_that_port() {
        let (g, _, split, a, _, _) = split_graph_loose();
        let mut h = Harness::new(g);
        let (from, to) = (h.in_port(a, 0), h.out_port_n(split, 4));
        h.drag(from, to);
        assert_eq!(h.s.project.graph.input_edge(a, 0), Some((split, 4)));
    }

    #[test]
    fn port_labels_follow_the_ranges_of_the_split() {
        use rawgraph_core::{NamedRange, NodeData};
        let (mut g, _, split, ..) = split_graph_loose();
        let img = ImageId(1);
        let rows = vec![NamedRange { name: "Low".into(), min: 0.0, max: 400.0 }, NamedRange { name: "High".into(), min: 401.0, max: 6400.0 }];
        assert!(g.node_mut(split).unwrap().set_data(img, Some(NodeData::Ranges(rows))));
        assert_eq!(g.output_label(split, 0, img), "Low");
        assert_eq!(g.output_label(split, 1, img), "High");
        assert_eq!(g.output_label(split, 2, img), "Range 3", "an undefined range keeps its default label");
        assert_eq!(g.output_label(split, 6, img), "Unmatched");
        assert_eq!(g.output_label(split, 7, img), "", "no such port");
    }

    // ---- wave 5b: multi-selection, copy / paste, recipes ----

    fn row_graph() -> (Graph, NodeId, NodeId, NodeId) {
        // Three nodes in a row, well apart; no edges, so every move is a pure position change.
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        let c = g.add_node(NodeKind::Contrast, [600.0, 0.0]);
        (g, a, b, c)
    }

    impl Harness {
        fn sel(&self) -> Vec<NodeId> {
            self.s.node_sel.ids().to_vec()
        }

        fn click_with(&mut self, p: Pos2, mods: Modifiers) {
            self.mods = mods;
            self.click(p);
            self.mods = Modifiers::NONE;
            self.settle();
        }

        fn key_with(&mut self, key: Key, mods: Modifiers) {
            let ev = Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: mods };
            self.mods = mods;
            self.frame(vec![ev]);
            self.mods = Modifiers::NONE;
            self.settle();
        }

        fn undo_steps(&self) -> usize {
            self.hist.undo_len()
        }
    }

    #[test]
    fn shift_and_ctrl_click_toggle_nodes_and_the_last_clicked_is_primary() {
        let (g, a, b, c) = row_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(a));
        assert_eq!((h.sel(), h.s.selected_node), (vec![a], Some(a)));
        h.click_with(h.node_title_pos(b), Modifiers::SHIFT);
        h.click_with(h.node_title_pos(c), Modifiers::COMMAND);
        assert_eq!(h.sel(), vec![a, b, c]);
        assert_eq!(h.s.selected_node, Some(c), "the node clicked last is the primary one");
        h.click_with(h.node_title_pos(c), Modifiers::SHIFT);
        assert_eq!((h.sel(), h.s.selected_node), (vec![a, b], Some(b)), "toggling the primary off hands over to the previous one");
        // A plain click collapses the selection to the clicked node.
        h.click(h.node_title_pos(a));
        assert_eq!(h.sel(), vec![a]);
        // Clicking empty space preserves the selection with or without Shift.
        h.click_with(h.node_title_pos(b), Modifiers::SHIFT);
        h.click_with(Pos2::new(300.0, 420.0), Modifiers::SHIFT);
        assert_eq!(h.sel().len(), 2);
        h.click(Pos2::new(300.0, 420.0));
        assert_eq!((h.sel(), h.s.selected_node), (vec![a, b], Some(b)));
    }

    #[test]
    fn dragging_on_empty_space_draws_a_rubber_band() {
        let (g, a, b, c) = row_graph();
        let mut h = Harness::new(g);
        let (pa, pc) = (h.node_title_pos(a), h.node_title_pos(c));
        // From below-right of the third node to above-left of the first: touches all three.
        h.drag(Pos2::new(pc.x + 60.0, pc.y + 190.0), Pos2::new(pa.x - 40.0, pa.y - 10.0));
        let mut all = h.sel();
        all.sort();
        assert_eq!(all, vec![a, b, c]);
        // A small band around the middle node only.
        let pb = h.node_title_pos(b);
        h.drag(Pos2::new(pb.x - 20.0, pb.y + 190.0), Pos2::new(pb.x + 30.0, pb.y + 10.0));
        assert_eq!(h.sel(), vec![b]);
        // With Shift the band adds to what is selected.
        h.mods = Modifiers::SHIFT;
        h.drag(Pos2::new(pc.x - 10.0, pc.y + 190.0), Pos2::new(pc.x + 30.0, pc.y + 10.0));
        h.mods = Modifiers::NONE;
        assert_eq!(h.sel(), vec![b, c]);
        assert_eq!(h.s.project.graph.nodes().count(), 3, "a band never changes the graph");
    }

    #[test]
    fn ctrl_a_selects_every_node() {
        let (g, a, b, c) = row_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(b));
        h.key_with(Key::A, Modifiers::COMMAND);
        let mut all = h.sel();
        all.sort();
        assert_eq!(all, vec![a, b, c]);
        assert_eq!(h.s.selected_node, Some(b), "the node that was primary stays primary");
    }

    #[test]
    fn dragging_a_selected_node_moves_the_whole_selection_as_one_undo_step() {
        let (g, a, b, c) = row_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(a));
        h.click_with(h.node_title_pos(b), Modifiers::SHIFT);
        let before: Vec<[f32; 2]> = [a, b, c].iter().map(|id| h.s.project.graph.node(*id).unwrap().pos).collect();
        let steps = h.undo_steps();
        let from = h.node_title_pos(b);
        let zoom = h.ed.zoom;
        h.drag(from, from + Vec2::new(0.0, 80.0));
        let after: Vec<[f32; 2]> = [a, b, c].iter().map(|id| h.s.project.graph.node(*id).unwrap().pos).collect();
        assert!((after[0][1] - before[0][1] - 80.0 / zoom).abs() < 2.0 && (after[1][1] - before[1][1] - 80.0 / zoom).abs() < 2.0, "both selected nodes moved");
        assert_eq!(after[2], before[2], "the unselected one stayed");
        assert_eq!(after[0][0], before[0][0], "same shift for both");
        assert_eq!(h.undo_steps(), steps + 1, "the whole drag is one undo step");
        assert_eq!(h.sel(), vec![a, b], "the selection survives the drag");
        // Dragging an unselected node selects it alone and moves only it.
        let pc = h.node_title_pos(c);
        h.drag(pc, pc + Vec2::new(0.0, -40.0));
        assert_eq!(h.sel(), vec![c]);
        assert_eq!(h.s.project.graph.node(a).unwrap().pos, after[0]);
    }

    #[test]
    fn delete_removes_the_selection_in_one_step_and_can_empty_the_graph() {
        let (g, a, b, c) = row_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(b));
        h.click_with(h.node_title_pos(c), Modifiers::SHIFT);
        let steps = h.undo_steps();
        h.key(Key::Backspace);
        assert!(h.s.project.graph.node(b).is_none() && h.s.project.graph.node(c).is_none());
        assert!(h.s.project.graph.node(a).is_some());
        assert_eq!(h.undo_steps(), steps + 1, "one undo step for both nodes");
        assert!(h.sel().is_empty());
        // Everything selected: deleting the Source leaves a valid empty graph.
        h.key_with(Key::A, Modifiers::COMMAND);
        h.key(Key::Backspace);
        assert_eq!(h.s.project.graph.nodes().count(), 0);
        assert!(h.s.project.graph.validate().is_empty());
        assert!(!h.st.current().is_some_and(|(_, error)| error));
        assert!(h.hist.undo().unwrap().node(a).is_some());
        // The earlier back-history returns the other deleted nodes.
        let g = h.hist.undo().unwrap();
        assert!(g.node(b).is_some() && g.node(c).is_some());
    }

    #[test]
    fn double_click_wire_disconnects_one_edge_and_undo_restores_it() {
        let (mut g, a, b, c) = row_graph();
        g.connect(a, b, 0).unwrap();
        g.connect(b, c, 0).unwrap();
        let mut h = Harness::new(g);
        let from = h.out_port(a);
        let to = h.xf().to_screen(input_port(h.s.project.graph.node(b).unwrap(), 0));
        let p = from + (to - from) * 0.5;
        let steps = h.undo_steps();
        h.move_to(p);
        h.button(true); h.button(false);
        assert_eq!(h.s.project.graph.input_of(b, 0), Some(a));
        h.button(true); h.button(false);
        assert_eq!(h.s.project.graph.input_of(b, 0), None);
        assert_eq!(h.s.project.graph.input_of(c, 0), Some(b));
        assert_eq!(h.undo_steps(), steps + 1);
        assert_eq!(h.hist.undo().unwrap().input_of(b, 0), Some(a));
    }

    #[test]
    fn clipboard_events_work_with_focused_node_but_not_other_widgets() {
        let (g, _, b, _) = row_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(b));
        h.frame(vec![Event::Copy]);
        let text = h.ed.last_copy().expect("copy with graph focus").to_owned();
        h.frame(vec![Event::Paste(text.clone())]);
        assert_eq!(h.s.project.graph.nodes().count(), 4);
        h.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("other widget")));
        h.frame(vec![Event::Paste(text)]);
        assert_eq!(h.s.project.graph.nodes().count(), 4);
    }

    #[test]
    fn bypass_menu_clicks_are_atomic_and_a_source_is_muted() {
        let (g, src, effect, _) = row_graph();
        let mut h = Harness::new(g);
        let open = |h: &mut Harness, id| {
            let p = h.node_title_pos(id);
            h.move_to(p);
            for pressed in [true, false] {
                h.frame(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE }]);
            }
            h.frame(vec![]);
        };
        let before = h.s.project.graph.clone();
        let steps = h.undo_steps();
        open(&mut h, effect);
        h.click(port_control(&h, effect, "bypass").center());
        h.settle();
        assert!(h.s.project.graph.node(effect).unwrap().is_bypassed());
        assert_eq!(h.undo_steps(), steps + 1);
        assert_eq!(h.hist.undo().unwrap(), before);
        assert!(h.hist.redo().unwrap().node(effect).unwrap().is_bypassed());
        open(&mut h, effect);
        h.click(port_control(&h, effect, "bypass").center());
        h.settle();
        assert!(!h.s.project.graph.node(effect).unwrap().is_bypassed());
        // A Source can be bypassed too: it is muted.
        open(&mut h, src);
        h.click(port_control(&h, src, "bypass").center());
        h.settle();
        assert!(h.s.project.graph.is_bypassed(src));
    }

    #[test]
    fn bypass_shortcut_is_undoable_and_respects_text_focus() {
        let (g, a, b, _) = row_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(b));
        let before = h.s.project.graph.clone();
        let steps = h.undo_steps();
        h.key(Key::D);
        assert!(!h.s.project.graph.node(b).unwrap().is_bypassed(), "plain D is left to tools");
        h.key_with(Key::D, Modifiers::COMMAND);
        assert!(h.s.project.graph.node(b).unwrap().is_bypassed());
        assert_eq!(h.undo_steps(), steps + 1);
        assert_eq!(h.hist.undo().unwrap(), before);
        assert!(h.hist.redo().unwrap().node(b).unwrap().is_bypassed());
        h.other_input = Some("abc".into());
        h.frame(vec![]);
        h.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("test_other_input")));
        h.key_with(Key::D, Modifiers::COMMAND);
        assert!(h.s.project.graph.node(b).unwrap().is_bypassed());
        assert!(!h.s.project.graph.node(a).unwrap().is_bypassed());
    }

    #[test]
    fn delete_respects_graph_focus_and_can_be_undone() {
        let (g, _, b, _) = row_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(b));
        h.other_input = Some("abc".into());
        h.frame(vec![]);
        let other = egui::Id::unique("test_other_input");
        h.ctx.memory_mut(|m| m.request_focus(other));
        h.key(Key::Delete);
        assert_eq!(h.ctx.memory(|m| m.focused()), Some(other));
        assert!(h.s.project.graph.node(b).is_some());
        h.key(Key::Backspace);
        assert_eq!(h.ctx.memory(|m| m.focused()), Some(other));
        assert!(h.s.project.graph.node(b).is_some());
        h.other_input = None;
        h.click(h.node_title_pos(b));
        h.key(Key::Delete);
        assert!(h.s.project.graph.node(b).is_none());
        assert!(h.hist.undo().unwrap().node(b).is_some());
    }

    #[test]
    fn copy_and_paste_round_trip_through_clipboard_events() {
        let (mut g, a, b, c) = row_graph();
        g.node_mut(b).unwrap().set_param("ev", ImageId(0), 1.5);
        g.connect(b, c, 0).unwrap();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(b));
        h.click_with(h.node_title_pos(c), Modifiers::SHIFT);
        h.frame(vec![Event::Copy]);
        let text = h.ed.last_copy().expect("the copy text").to_owned();
        assert!(text.contains("format_version"), "JSON of the sub-graph");
        assert_eq!(h.s.project.graph.nodes().count(), 3, "copy changes nothing");
        // Paste with the pointer over the editor: the group lands under the pointer.
        let steps = h.undo_steps();
        let at = Pos2::new(200.0, 300.0);
        h.move_to(at);
        h.frame(vec![Event::Paste(text.clone())]);
        h.settle();
        assert_eq!(h.s.project.graph.nodes().count(), 5);
        assert_eq!(h.undo_steps(), steps + 1, "one undo step");
        let new = h.sel();
        assert_eq!(new.len(), 2);
        assert!(!new.contains(&b) && !new.contains(&c), "the new nodes are selected, not the originals");
        let g = &h.s.project.graph;
        assert_eq!(g.input_of(new[1], 0), Some(new[0]), "the edge between the copies is kept");
        assert!((g.node(new[0]).unwrap().param("ev", ImageId(0)) - 1.5).abs() < 1e-6);
        let gp = h.xf().to_graph(at);
        let pos = g.node(new[0]).unwrap().pos;
        assert!((pos[0] - gp.x).abs() < 1.5 && (pos[1] - gp.y).abs() < 1.5, "{pos:?} vs {gp:?}");
        assert_eq!(g.node(a).unwrap().pos, [0.0, 0.0], "originals untouched");
        // Undo takes the whole paste back.
        let back = h.hist.undo().unwrap();
        assert_eq!(back.nodes().count(), 3);
    }

    #[test]
    fn paste_without_a_pointer_in_the_editor_is_offset_from_the_originals() {
        let (g, _, b, _) = row_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(b));
        h.frame(vec![Event::Copy]);
        let text = h.ed.last_copy().unwrap().to_owned();
        h.frame(vec![Event::PointerGone]);
        h.frame(vec![Event::Paste(text.clone())]);
        let first = h.sel()[0];
        assert_eq!(h.s.project.graph.node(first).unwrap().pos, [300.0 + crate::graph_clip::PASTE_STEP, crate::graph_clip::PASTE_STEP]);
        h.frame(vec![Event::Paste(text)]);
        let second = h.sel()[0];
        assert_ne!(h.s.project.graph.node(second).unwrap().pos, h.s.project.graph.node(first).unwrap().pos, "a second paste does not sit on the first");
    }

    #[test]
    fn invalid_clipboard_text_changes_nothing_and_says_so() {
        let (g, ..) = row_graph();
        let mut h = Harness::new(g);
        let steps = h.undo_steps();
        for bad in ["hello world", "{\"nodes\": 5}", ""] {
            h.frame(vec![Event::Paste(bad.to_owned())]);
            assert_eq!(h.s.project.graph.nodes().count(), 3, "{bad:?}");
        }
        h.frame(vec![Event::Paste("hello world".to_owned())]);
        assert!(h.st.current().is_some_and(|(t, e)| e && t.contains("RawGraph nodes")), "{:?}", h.st.current());
        assert_eq!(h.undo_steps(), steps);
    }

    #[test]
    fn cut_removes_the_nodes_and_paste_brings_them_back() {
        let (g, a, b, c) = row_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(b));
        h.key_with(Key::D, Modifiers::COMMAND);
        assert_eq!(h.s.project.graph.nodes().count(), 3, "Ctrl+D bypasses, it does not duplicate");
        assert!(h.s.project.graph.node(b).unwrap().is_bypassed());
        h.click(h.node_title_pos(c));
        h.frame(vec![Event::Cut]);
        assert!(h.s.project.graph.node(c).is_none(), "cut removes the node");
        assert!(h.ed.last_copy().is_some());
        h.frame(vec![Event::Paste(h.ed.last_copy().unwrap().to_owned())]);
        assert_eq!(h.s.project.graph.nodes().filter(|n| n.kind == NodeKind::Contrast).count(), 1, "and paste brings it back");
        let _ = a;
    }

    #[test]
    fn recipes_insert_unconnected_next_to_the_pointer() {
        let dir = tempfile::tempdir().unwrap();
        let (mut g, a, b, c) = row_graph();
        g.connect(b, c, 0).unwrap();
        let mut h = Harness::new(g);
        h.ed.set_recipes_dir(Some(dir.path().join("recipes")));
        h.click(h.node_title_pos(b));
        h.click_with(h.node_title_pos(c), Modifiers::SHIFT);
        let path = h.ed.save_selection_as_recipe(&h.s, "Look / one").unwrap();
        assert!(path.starts_with(dir.path().join("recipes")) && path.to_string_lossy().ends_with(crate::recipes::RECIPE_EXT));
        assert!(h.ed.save_selection_as_recipe(&h.s, "Look / one").is_err(), "no silent overwrite");
        let list = h.ed.recipe_list();
        assert_eq!(list.len(), 1);
        assert!(list[0].usable && list[0].nodes == 2);
        let steps = h.undo_steps();
        h.ed.request(EditOp::InsertRecipe(list[0].stem.clone(), Some([100.0, 250.0])));
        h.settle();
        assert_eq!(h.s.project.graph.nodes().count(), 5);
        assert_eq!(h.undo_steps(), steps + 1);
        let new = h.sel();
        assert_eq!(h.s.project.graph.node(new[0]).unwrap().pos, [100.0, 250.0]);
        assert_eq!(h.s.project.graph.input_of(new[0], 0), None, "not connected to anything outside the recipe");
        assert_eq!(h.s.project.graph.input_of(new[1], 0), Some(new[0]), "the recipe's own edge is there");
        let _ = a;
    }

    #[test]
    fn the_inspector_shows_the_primary_node_and_the_count() {
        let (g, _, b, c) = row_graph();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(b));
        h.click_with(h.node_title_pos(c), Modifiers::SHIFT);
        h.key_with(Key::A, Modifiers::COMMAND);
        assert_eq!(h.s.node_sel.len(), 3);
        // The inspector reads the same session state.
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, 800.0))), ..Default::default() }, |ui| {
            egui::CentralPanel::default().show(ui, |ui| crate::inspector::show(ui, &mut h.s));
        });
        out.textures_delta.clear();
        let text: String = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::epaint::Shape::Text(t) => Some(t.galley.text().to_owned()),
            _ => None,
        }).collect::<Vec<_>>().join("\n");
        assert!(text.contains("3 nodes selected"), "{text}");
        assert!(text.contains("Contrast"), "the primary node (clicked last, before Ctrl+A) is shown: {text}");
    }

    // ------------------------------------------------------------ groups

    /// Source -> Exposure -> Contrast -> Saturation -> Output in a row, 300 apart.
    fn chain_graph() -> (Graph, [NodeId; 5]) {
        let mut g = Graph::new();
        let kinds = [NodeKind::Source, NodeKind::Exposure, NodeKind::Contrast, NodeKind::HueSaturation, NodeKind::Output];
        let ids: Vec<NodeId> = kinds.iter().enumerate().map(|(i, k)| g.add_node(*k, [i as f32 * 300.0, 40.0 + i as f32 * 8.0])).collect();
        for w in ids.windows(2) {
            g.connect(w[0], w[1], 0).unwrap();
        }
        g.node_mut(ids[1]).unwrap().set_param("ev", ImageId(0), 0.5);
        (g, [ids[0], ids[1], ids[2], ids[3], ids[4]])
    }

    fn select_two(h: &mut Harness, a: NodeId, b: NodeId) {
        h.click(h.node_title_pos(a));
        h.click_with(h.node_title_pos(b), Modifiers::SHIFT);
    }

    #[test]
    fn ctrl_g_groups_the_selection_ctrl_shift_g_ungroups_and_each_is_one_undo_step() {
        let (g, [_, exp, con, _, _]) = chain_graph();
        let original = g.clone();
        let mut h = Harness::new(g);
        select_two(&mut h, exp, con);
        let steps = h.undo_steps();
        h.key_with(Key::G, Modifiers::COMMAND);
        let grouped = h.sel();
        assert_eq!(grouped.len(), 1);
        let group = grouped[0];
        assert_eq!(h.s.project.graph.node(group).unwrap().kind, NodeKind::Group);
        assert_eq!(h.undo_steps(), steps + 1, "grouping is one step");
        assert_eq!(h.s.project.graph.children(None).len(), 4);
        // Undo and redo cover it as one step each.
        let back = h.hist.undo().unwrap();
        assert_eq!(back, original);
        let again = h.hist.redo().unwrap();
        assert_eq!(again.node(group).map(|n| n.kind), Some(NodeKind::Group));
        // Ungroup with the group selected.
        let steps = h.undo_steps();
        h.key_with(Key::G, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(h.s.project.graph.node(group).is_none());
        assert_eq!(h.s.project.graph.edges(), original.edges());
        assert_eq!(h.sel(), vec![exp, con], "the freed nodes are selected");
        assert_eq!(h.undo_steps(), steps + 1);
    }

    #[test]
    fn enter_and_a_double_click_open_a_group_escape_and_the_breadcrumb_go_back() {
        let (g, [_, exp, con, _, _]) = chain_graph();
        let mut h = Harness::new(g);
        select_two(&mut h, exp, con);
        h.key_with(Key::G, Modifiers::COMMAND);
        let group = h.sel()[0];
        assert!(h.ed.groups.path.is_empty());
        h.key(Key::Enter);
        h.settle();
        assert_eq!(h.ed.groups.path, vec![group]);
        assert!(h.sel().is_empty(), "nothing is selected after opening");
        // Inside, the inner nodes are what can be clicked.
        h.click(h.node_title_pos(exp));
        assert_eq!(h.sel(), vec![exp]);
        // Select-all inside selects the inner nodes only.
        h.key_with(Key::A, Modifiers::COMMAND);
        let mut all = h.sel();
        all.sort();
        assert_eq!(all, vec![exp, con]);
        h.key(Key::Escape);
        h.settle();
        assert!(h.ed.groups.path.is_empty());
        assert_eq!(h.sel(), vec![group], "the group just left is selected");
        // Double-click on the closed box opens it again.
        h.move_to(h.node_title_pos(group));
        for _ in 0..2 {
            h.button(true);
            h.button(false);
        }
        h.settle();
        assert_eq!(h.ed.groups.path, vec![group]);
        // The breadcrumb bar goes back with a click on "Graph".
        h.click(Pos2::new(24.0, 13.0));
        assert!(h.ed.groups.path.is_empty());
    }

    #[test]
    fn nested_groups_open_level_by_level_and_a_deleted_level_closes() {
        let (g, [_, exp, con, sat, _]) = chain_graph();
        let mut h = Harness::new(g);
        select_two(&mut h, exp, con);
        h.key_with(Key::G, Modifiers::COMMAND);
        let inner = h.sel()[0];
        h.click(h.node_title_pos(inner));
        h.click_with(h.node_title_pos(sat), Modifiers::SHIFT);
        h.key_with(Key::G, Modifiers::COMMAND);
        let outer = h.sel()[0];
        assert_eq!(h.s.project.graph.parent_of(inner), Some(outer));
        h.key(Key::Enter);
        h.settle();
        h.click(h.node_title_pos(inner));
        h.key(Key::Enter);
        h.settle();
        assert_eq!(h.ed.groups.path, vec![outer, inner]);
        // Undo that removes the groups closes the levels instead of showing a stale view.
        h.s.project.graph = Graph::new();
        h.settle();
        assert!(h.ed.groups.path.is_empty());
    }

    #[test]
    fn viewing_a_closed_group_shows_the_node_behind_its_first_output() {
        let (g, [_, exp, con, _, _]) = chain_graph();
        let mut h = Harness::new(g);
        select_two(&mut h, exp, con);
        h.key_with(Key::G, Modifiers::COMMAND);
        let group = h.sel()[0];
        assert_eq!(h.s.selected_node, Some(group));
        assert_eq!(h.s.target_node(), Some(con));
        // Inside the group an inner node can be viewed and pinned like any other.
        h.key(Key::Enter);
        h.settle();
        h.click(h.node_title_pos(exp));
        assert_eq!(h.s.target_node(), Some(exp));
    }

    #[test]
    fn copy_paste_duplicate_and_delete_of_a_group_work_with_its_insides() {
        let (g, [_, exp, con, _, _]) = chain_graph();
        let mut h = Harness::new(g);
        select_two(&mut h, exp, con);
        h.key_with(Key::G, Modifiers::COMMAND);
        let group = h.sel()[0];
        h.ed.groups.path.clear();
        let nodes = h.s.project.graph.nodes().count();
        h.frame(vec![Event::Copy]);
        let text = h.ed.last_copy().expect("copied").to_owned();
        h.move_to(Pos2::new(300.0, 350.0));
        let steps = h.undo_steps();
        h.frame(vec![Event::Paste(text)]);
        h.settle();
        assert_eq!(h.undo_steps(), steps + 1);
        assert_eq!(h.s.project.graph.nodes().count(), nodes + 3, "group plus two inner nodes");
        let pasted = h.sel();
        assert_eq!(pasted.len(), 1, "only the group box is selected");
        assert_ne!(pasted[0], group);
        let copy = h.s.project.graph.node(pasted[0]).unwrap().group().unwrap();
        assert!(copy.members.iter().all(|m| *m != exp && *m != con));
        h.s.project.graph.check_group_structure().unwrap();
        // Delete removes the group and what is inside it, one undo step.
        let steps = h.undo_steps();
        let before = h.s.project.graph.clone();
        h.click(h.node_title_pos(group));
        h.key(Key::Delete);
        h.settle();
        assert!(h.s.project.graph.node(group).is_none() && h.s.project.graph.node(exp).is_none() && h.s.project.graph.node(con).is_none());
        assert_eq!(h.undo_steps(), steps + 1);
        assert_eq!(h.hist.undo().unwrap(), before);
    }

    #[test]
    fn removing_a_parameter_port_of_a_grouped_node_leaves_a_project_that_opens() {
        let (mut g, [_, exp, con, _, _]) = chain_graph();
        let group = g.group_nodes(&[exp, con], "Tone").unwrap();
        let port = g.expose_parameter(exp, "ev", PortType::Images).unwrap();
        g.expose_group_port(group, true, exp, port).unwrap();
        let alias = g.expose_output(con, 0, "Copy").unwrap();
        g.expose_group_port(group, false, con, alias).unwrap();
        let mut h = Harness::new(g);
        h.settle();
        h.ed.apply(vec![Action::RemoveInput(exp, port), Action::RemoveOutput(con, alias)], &mut h.s, &mut h.st);
        h.settle();
        let def = h.s.project.graph.node(group).unwrap().group().unwrap();
        assert!(!def.inputs.iter().any(|p| p.port == port) && !def.outputs.iter().any(|p| p.port == alias));
        // The frame check ran check_group_structure and a save/load round trip; do it once more explicitly.
        Graph::from_json_repaired(&h.s.project.graph.to_json()).unwrap();
        Graph::from_json(&h.s.project.graph.to_json()).unwrap();
    }

    #[test]
    fn pasting_a_group_too_deep_into_an_open_group_is_refused_and_changes_nothing() {
        let mut g = Graph::new();
        let leaf = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let mut path = vec![g.group_nodes(&[leaf], "G").unwrap()];
        for _ in 1..rawgraph_core::MAX_GROUP_DEPTH {
            let next = g.group_nodes(&[*path.last().unwrap()], "G").unwrap();
            path.push(next);
        }
        path.reverse(); // outermost first
        let loose = g.add_node(NodeKind::Contrast, [0.0, 300.0]);
        let other = g.group_nodes(&[loose], "Other").unwrap();
        let mut h = Harness::new(g);
        h.ed.groups.path = path;
        let text = crate::graph_clip::copy_text(&h.s.project.graph, &[other]).unwrap();
        let before = h.s.project.graph.clone();
        assert!(!h.ed.paste_text(Some(&text), None, &mut h.s, &mut h.st));
        assert_eq!(h.s.project.graph, before, "the paste was rolled back");
        assert!(h.st.current().map(|c| c.0).unwrap_or("").contains("Nothing was pasted"), "{}", h.st.current().map(|c| c.0).unwrap_or(""));
        // A plain node still fits at that depth.
        let text = crate::graph_clip::copy_text(&h.s.project.graph, &[loose]).unwrap();
        assert!(h.ed.paste_text(Some(&text), None, &mut h.s, &mut h.st));
    }

    #[test]
    fn escape_goes_up_a_level_only_when_no_window_has_its_own_use_for_it() {
        let (mut g, [_, exp, con, _, _]) = chain_graph();
        let group = g.group_nodes(&[exp, con], "Tone").unwrap();
        let mut h = Harness::new(g);
        assert!(h.ed.open_group(&h.s.project.graph, group));
        h.settle();
        // The manage window is open: Escape does not leave the group.
        h.ed.manage_open = true;
        h.key(Key::Escape);
        h.settle();
        assert_eq!(h.ed.groups.path, vec![group]);
        h.ed.manage_open = false;
        // The rename window takes Escape and closes; the group stays open.
        h.ed.rename_group_prompt(&h.s, group);
        h.settle();
        assert!(h.ed.groups.rename.is_some());
        h.key(Key::Escape);
        h.settle();
        assert!(h.ed.groups.rename.is_none(), "Escape cancels the rename window");
        assert_eq!(h.ed.groups.path, vec![group]);
        // With nothing open it still goes up one level.
        h.key(Key::Escape);
        h.settle();
        assert!(h.ed.groups.path.is_empty());
    }

    #[test]
    fn the_group_inspector_lists_published_parameters_and_edits_the_inner_node() {
        let (mut g, [_, exp, con, _, _]) = chain_graph();
        let group = g.group_nodes(&[exp, con], "Tone").unwrap();
        g.publish_param(group, exp, "ev", Some("Brightness")).unwrap();
        let mut h = Harness::new(g);
        h.click(h.node_title_pos(group));
        assert_eq!(h.s.selected_node, Some(group));
        let ctx = egui::Context::default();
        let show = |h: &mut Harness| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, 800.0))), ..Default::default() }, |ui| {
                egui::CentralPanel::default().show(ui, |ui| crate::inspector::show(ui, &mut h.s));
            });
            out.textures_delta.clear();
            out.shapes.iter().filter_map(|s| match &s.shape {
                egui::epaint::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            }).collect::<Vec<_>>().join("\n")
        };
        let text = show(&mut h);
        assert!(text.contains("Tone") && text.contains("Brightness"), "{text}");
        assert!(!text.contains("Unpublish") && !text.contains("(node"), "normal mode shows only the controls: {text}");
        // The published box row on the group shows the inner value.
        let rows = group_rows(&h.s.project.graph, h.s.project.graph.node(group).unwrap(), ImageId(0));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "Brightness");
        // The slider of the inspector writes the inner node's own value.
        h.s.project.graph.node_mut(exp).unwrap().set_param("ev", ImageId(0), 1.25);
        assert!(show(&mut h).contains("Brightness"));
        let rows = group_rows(&h.s.project.graph, h.s.project.graph.node(group).unwrap(), ImageId(0));
        assert!(rows[0].1.contains("1.25"), "{rows:?}");
    }

    #[test]
    fn dragging_a_wire_onto_a_group_port_wires_the_inner_node_and_the_open_view_shows_stubs() {
        let (mut g, [src, exp, con, _, _]) = chain_graph();
        let group = g.group_nodes(&[exp, con], "Tone").unwrap();
        let extra = g.add_node(NodeKind::Source, [0.0, 300.0]);
        let mut h = Harness::new(g);
        let from = h.out_port(extra);
        let to = h.in_port(group, 0);
        h.drag(from, to);
        assert!(h.s.project.graph.input_edges(exp, 0).any(|e| e.from == extra), "the wire reaches the inner node");
        assert_eq!(h.s.project.graph.level_edges(None).iter().filter(|e| e.to == End::Node { node: group, port: 0 }).count(), 2);
        let _ = src;
        // Opened, the wires into the group end at the Group inputs stub.
        assert!(h.ed.open_group(&h.s.project.graph, group));
        h.settle();
        let inside = h.s.project.graph.level_edges(Some(group));
        assert!(inside.iter().any(|e| matches!(e.from, End::Boundary { .. })));
        assert!(inside.iter().any(|e| matches!(e.to, End::Boundary { .. })));
    }

    #[test]
    fn nodes_added_while_a_group_is_open_belong_to_it() {
        let (mut g, [_, exp, con, _, _]) = chain_graph();
        let group = g.group_nodes(&[exp, con], "Tone").unwrap();
        let mut h = Harness::new(g);
        assert!(h.ed.open_group(&h.s.project.graph, group));
        h.settle();
        let mut graph = h.s.project.graph.clone();
        let id = graph.add_node(NodeKind::Blur, [10.0, 300.0]);
        graph.adopt(group, &[id]).unwrap();
        assert_eq!(graph.parent_of(id), Some(group));
        // Through the editor's own commands: paste goes into the open group.
        h.frame(vec![Event::Copy]);
        h.click(h.node_title_pos(exp));
        h.frame(vec![Event::Copy]);
        let text = h.ed.last_copy().unwrap().to_owned();
        h.frame(vec![Event::Paste(text)]);
        h.settle();
        let pasted = h.sel();
        assert_eq!(pasted.len(), 1);
        assert_eq!(h.s.project.graph.parent_of(pasted[0]), Some(group), "pasted into the open group");
    }
}

#[cfg(test)]
mod hdr_panorama_preset_tests {
    use super::*;

    #[test]
    fn the_preset_adds_an_hdr_merge_with_a_connected_panorama_and_leaves_the_input_open() {
        let mut g = Graph::new();
        let before = g.nodes().count();
        let (hdr, pano) = insert_hdr_panorama(&mut g, [100.0, 40.0]);
        assert_eq!(g.nodes().count(), before + 2);
        assert_eq!(g.node(hdr).unwrap().kind, NodeKind::HdrMerge);
        assert_eq!(g.node(pano).unwrap().kind, NodeKind::Panorama);
        assert_eq!(g.input_of(pano, 0), Some(hdr), "the panorama takes the HDR images");
        assert_eq!(g.input_of(hdr, 0), None, "the Source is connected by the user");
        let (a, b) = (g.node(hdr).unwrap().pos, g.node(pano).unwrap().pos);
        assert!(b[0] > a[0] && (b[1] - a[1]).abs() < 1e-3, "side by side: {a:?} {b:?}");
        // A Source connected to the HDR Merge makes the chain a valid graph.
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        g.connect(src, hdr, 0).unwrap();
        assert!(g.upstream_group_node(pano) == Some(pano) && g.upstream_group_node_above(pano) == Some(hdr));
    }
}
