//! Node graph canvas logic of the Slint frontend: layout, hit testing, wire curves, pan/zoom and
//! the pointer state machine. No Slint types in here; everything is plain data so it is unit
//! tested. Positions are `[x, y]` in logical pixels: *graph* units are the stored `Node::pos`
//! space, *screen* units are canvas-local pixels (`screen = graph * zoom + pan`).

use std::collections::HashMap;

use rawgraph_core::graph::{SPLIT_RANGES, SPLIT_UNMATCHED_PORT};
use rawgraph_core::{export_spec, Edge, End, Graph, GroupDef, ImageId, Mode, NodeId, NodeKind, ParamKind, ParamSpec, PortType, Subgraph};

use crate::graph_input::{Interaction, Selection};
use crate::graph_nav::Nav;
use crate::history::History;

pub type P = [f32; 2];

// Units and proportions of the node cards (graph units). Kept from the former egui editor, so stored positions look alike.
pub const NODE_W: f32 = 196.0;
pub const TITLE_H: f32 = 26.0;
pub const ROW_H: f32 = 21.0;
/// Gap between the title bar and the first port row.
pub const BODY_GAP: f32 = 6.0;
pub const PAD: f32 = 8.0;
/// Height of the first parameter row (the summary / folder line) under the port rows.
pub const SUMMARY_H: f32 = PARAM_H;
pub const PORT_R: f32 = 5.0;
/// Lowest zoom the wheel reaches.
pub const MIN_ZOOM: f32 = 0.4;
/// Fit-all never shrinks below this: a bigger graph is scrolled (panned) instead, labels stay readable.
pub const FIT_MIN_ZOOM: f32 = 0.65;
/// Fit-all never magnifies (#155): a small graph is shown centred at 100 % instead of blown up to fill the
/// panel. Used by every fit (opening a project or group, panel resize before the user zoomed, the Fit button).
pub const FIT_MAX_ZOOM: f32 = 1.0;
pub const MAX_ZOOM: f32 = 2.5;
/// Zoom of a fresh view (empty graph); fit-all of a small graph opens at [`FIT_MAX_ZOOM`] (100 %).
pub const DEFAULT_ZOOM: f32 = 0.85;
/// Size of a group boundary stub (an input or output of the open group).
pub const STUB_W: f32 = 110.0;
pub const STUB_H: f32 = 26.0;
/// A dragged node whose centre is this close (graph units) to a wire is inserted into it.
pub const INSERT_DIST: f32 = 18.0;
/// Dash pattern of the flowing wires (screen px): on, then off.
const DASH_ON: f32 = 9.0;
const DASH_PERIOD: f32 = 16.0;
/// Paste without a pointer position is shifted by this much per repeated paste.
pub const PASTE_STEP: f32 = 48.0;
/// Distance (screen px) within which a click selects a wire.
pub const WIRE_HIT: f32 = 6.0;
/// A node drag starts after the pointer moved this far (screen px).
pub const DRAG_SLOP: f32 = 3.0;
pub const FIT_MARGIN: f32 = 24.0;
const CURVE_STEPS: usize = 32;
/// Height of one parameter row under the port rows (graph units), as in the egui editor.
pub const PARAM_H: f32 = 16.0;
/// Most parameter rows a node box shows; more changed parameters end in a "… +n" row.
pub const MAX_BOX_ROWS: usize = 4;
/// Title bar tabs and badges (graph units): square side, inset from the box edge, gap between them.
pub const TAB_SIZE: f32 = 16.0;
pub const TAB_INSET: f32 = 6.0;
pub const TITLE_GAP: f32 = 4.0;
/// Below this zoom the mode, count and warning badges are left out (the tabs stay).
pub const BADGE_MIN_ZOOM: f32 = 0.5;
/// Below this zoom the timing pills are left out.
pub const PILL_MIN_ZOOM: f32 = 0.35;
/// Height of a timing pill and its gap under the box (graph units).
pub const PILL_H: f32 = 15.0;
pub const PILL_GAP: f32 = 4.0;
/// The channel aliases the Add Output tab offers.
pub const OUTPUT_ALIASES: [&str; 5] = ["Luma", "R", "G", "B", "A"];

fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1]]
}

fn dist(a: P, b: P) -> f32 {
    let d = sub(a, b);
    (d[0] * d[0] + d[1] * d[1]).sqrt()
}

// ------------------------------------------------------------------ view transform

/// Pan and zoom of the canvas: `screen = graph * zoom + pan`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub pan: P,
    pub zoom: f32,
}

impl Default for View {
    fn default() -> Self {
        Self { pan: [24.0, 24.0], zoom: DEFAULT_ZOOM }
    }
}

impl View {
    pub fn to_screen(self, g: P) -> P {
        [g[0] * self.zoom + self.pan[0], g[1] * self.zoom + self.pan[1]]
    }

    pub fn to_graph(self, s: P) -> P {
        [(s[0] - self.pan[0]) / self.zoom, (s[1] - self.pan[1]) / self.zoom]
    }

    pub fn pan_by(&mut self, d: P) {
        self.pan = [self.pan[0] + d[0], self.pan[1] + d[1]];
    }

    /// Multiplies the zoom by `factor` (clamped) keeping the graph point under `cursor` fixed.
    pub fn zoom_at(&mut self, cursor: P, factor: f32) {
        let before = self.to_graph(cursor);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan = [cursor[0] - before[0] * self.zoom, cursor[1] - before[1] * self.zoom];
    }

    /// A view showing `bounds` (graph min/max corners) in a canvas of `canvas` pixels: centred when
    /// it fits. Never magnifies beyond [`FIT_MAX_ZOOM`] (100 %) and never shrinks below [`FIT_MIN_ZOOM`]; a graph that is
    /// still too big starts at its top-left corner (on that axis) and is panned by the user.
    /// `None` (empty graph) gives the default view.
    pub fn fit(bounds: Option<(P, P)>, canvas: P) -> View {
        let Some((min, max)) = bounds else { return View::default() };
        let size = [(max[0] - min[0]).max(1.0), (max[1] - min[1]).max(1.0)];
        let avail = [(canvas[0] - 2.0 * FIT_MARGIN).max(1.0), (canvas[1] - 2.0 * FIT_MARGIN).max(1.0)];
        let zoom = (avail[0] / size[0]).min(avail[1] / size[1]).clamp(FIT_MIN_ZOOM, FIT_MAX_ZOOM);
        let axis = |i: usize| {
            if size[i] * zoom <= avail[i] + 0.01 {
                canvas[i] / 2.0 - (min[i] + max[i]) / 2.0 * zoom
            } else {
                FIT_MARGIN - min[i] * zoom
            }
        };
        View { pan: [axis(0), axis(1)], zoom }
    }
}

// ------------------------------------------------------------------ node layout

/// Size of a node box (graph units) with the given port counts and one summary line or none.
pub fn node_size(inputs: usize, outputs: usize, summary: bool) -> P {
    node_size_rows(inputs, outputs, usize::from(summary))
}

/// Size of a node box (graph units) with the given port counts and `rows` parameter rows.
pub fn node_size_rows(inputs: usize, outputs: usize, rows: usize) -> P {
    let ports = inputs.max(outputs).max(1);
    [NODE_W, TITLE_H + BODY_GAP + ports as f32 * ROW_H + rows as f32 * PARAM_H + PAD]
}

/// Top of the parameter rows of a plain box (the first one is the summary line), relative to the node top (graph units).
#[cfg(test)]
pub fn summary_top(inputs: usize, outputs: usize) -> f32 {
    TITLE_H + BODY_GAP + inputs.max(outputs).max(1) as f32 * ROW_H
}

fn compact(v: f32) -> String {
    if (v - v.round()).abs() < 1e-3 {
        format!("{v:.0}")
    } else {
        format!("{v:.2}")
    }
}

// ------------------------------------------------------------------ box rows, tabs and badges

/// One parameter row of a node box: label on the left, value on the right. `own`: the value is the
/// shown image's own (Individual mode), drawn in the warm colour.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoxRow {
    pub label: String,
    pub value: String,
    pub own: bool,
}

impl BoxRow {
    fn new(label: impl Into<String>, value: impl Into<String>, own: bool) -> BoxRow {
        BoxRow { label: label.into(), value: value.into(), own }
    }
}

/// The unit as a box row shows it (short forms of long unit names).
fn short_unit(unit: &str) -> &str {
    match unit {
        "\u{2030} of long edge" => "\u{2030}",
        "stops" => "EV",
        other => other,
    }
}

/// A parameter value as a box row shows it: a choice by its label, a toggle as on/off, a number with
/// the decimals of its unit (trailing zeros dropped) and a sign when the range is signed.
pub fn param_text(spec: &ParamSpec, v: f32) -> String {
    match spec.kind {
        ParamKind::Choice(opts) => opts.get(v.round().max(0.0) as usize).copied().unwrap_or("?").to_owned(),
        ParamKind::Toggle => if v >= 0.5 { "on" } else { "off" }.to_owned(),
        ParamKind::Continuous => {
            let unit = short_unit(spec.unit);
            let sign = if spec.min < 0.0 && v > 0.0 { "+" } else { "" };
            let number = crate::controls::format_value_for(v, spec.unit);
            match unit {
                "" => format!("{sign}{number}"),
                "%" | "\u{b0}" | "\u{2030}" => format!("{sign}{number}{unit}"),
                _ => format!("{sign}{number} {unit}"),
            }
        }
    }
}

fn is_changed(n: &rawgraph_core::Node, image: ImageId, spec: &ParamSpec) -> bool {
    (n.param(spec.name, image) - spec.default).abs() > 1e-4
}

/// Whether `image` has its own values on node `n` (the row values are then drawn in the warm colour).
fn own_values(n: &rawgraph_core::Node, image: ImageId) -> bool {
    n.mode == Mode::Individual && n.has_individual(image)
}

/// At most [`MAX_BOX_ROWS`] rows: `fixed` rows first (exposed inputs, always shown), then `other`; when
/// rows are left out the last row reads "… +n".
fn limit_rows(mut fixed: Vec<BoxRow>, other: Vec<BoxRow>) -> Vec<BoxRow> {
    let room = MAX_BOX_ROWS.saturating_sub(fixed.len());
    if other.len() <= room {
        fixed.extend(other);
        return fixed;
    }
    let keep = room.saturating_sub(1);
    let hidden = other.len() - keep;
    fixed.extend(other.into_iter().take(keep));
    fixed.push(BoxRow::new(format!("\u{2026} +{hidden}"), "", false));
    fixed
}

/// Rows of a Metadata Filter: the key, then one line per range (what it tests, by the key's kind).
fn metadata_rows(n: &rawgraph_core::Node, image: ImageId) -> Vec<BoxRow> {
    use crate::source_controls::ranges_logic::{datetime_range_text, hue_range_text, time_range_text};
    use rawgraph_core::{KeyKind, Measure};
    let own = own_values(n, image);
    let measure = Measure::from_index(n.choice("measure", image)).unwrap_or(Measure::Iso);
    let ranges: &[rawgraph_core::NamedRange] = match n.data(image) {
        Some(rawgraph_core::NodeData::Ranges(r)) => r,
        _ => &[],
    };
    let mut head = vec![BoxRow::new("Key", measure.label(), own)];
    if rawgraph_core::edited_content::node_uses_edited(n, image) {
        head.push(BoxRow::new("Measured on", "edited picture", own));
        // The values of the edited pictures arrive in the background (slow): say how far it is.
        if let Some((done, total)) = crate::edited_measure::progress(n.id) {
            if done < total {
                head.push(BoxRow::new("Measuring", crate::edited_measure::progress_text(done, total), false));
            }
        }
    }
    let text_op = if n.choice("keyword_op", image) == 1 { "not " } else { "" };
    let lines = ranges
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let title = if r.name.is_empty() || measure.kind() == KeyKind::Text { format!("Range {}", i + 1) } else { r.name.clone() };
            let value = match measure.kind() {
                KeyKind::Number => format!("{} \u{2026} {}", compact(r.min), compact(r.max)),
                KeyKind::Text => format!("{text_op}\"{}\"", r.name),
                KeyKind::Choice(options) => r.choices.iter().filter_map(|c| options.get(usize::from(*c)).copied()).collect::<Vec<_>>().join(", "),
                KeyKind::DateTime => datetime_range_text(r),
                KeyKind::TimeOfDay => time_range_text(r),
                KeyKind::Hue => hue_range_text(r),
            };
            BoxRow::new(title, value, own)
        })
        .collect();
    limit_rows(head, lines)
}

/// Rows of Lift / Gamma / Gain: one per group that is not neutral ("m+0.20 r+0.10").
fn wheels_rows(n: &rawgraph_core::Node, image: ImageId) -> Vec<BoxRow> {
    let own = own_values(n, image);
    [("Lift", "lift"), ("Gamma", "gamma"), ("Gain", "gain")]
        .iter()
        .filter_map(|(title, prefix)| {
            let mut parts = Vec::new();
            let master = n.param(prefix, image);
            if master.abs() > 1e-4 {
                parts.push(format!("m{master:+.2}"));
            }
            for c in ["r", "g", "b"] {
                let v = n.param(&format!("{prefix}_{c}"), image);
                if v.abs() > 1e-4 {
                    parts.push(format!("{c}{v:+.2}"));
                }
            }
            (!parts.is_empty()).then(|| BoxRow::new(*title, parts.join(" "), own))
        })
        .collect()
}

/// Rows of a plain node for `image`: its exposed inputs first (always, in port order, also at the
/// default value), then the settings that differ from their defaults, at most [`MAX_BOX_ROWS`] in all.
pub fn param_rows(n: &rawgraph_core::Node, image: ImageId) -> Vec<BoxRow> {
    match n.kind {
        NodeKind::MetadataSplit => return metadata_rows(n, image),
        NodeKind::ColorWheels => return limit_rows(Vec::new(), wheels_rows(n, image)),
        _ => {}
    }
    let own = own_values(n, image);
    let exposed: Vec<&str> = n.exposed_inputs().iter().flatten().map(|p| p.parameter.as_str()).collect();
    let fixed: Vec<BoxRow> = exposed
        .iter()
        .map(|name| match n.kind.param_spec(name) {
            Some(spec) => BoxRow::new(spec.label, param_text(spec, n.param(spec.name, image)), own),
            // Vector inputs (Filter direction) have no slider: the port's own label and "image".
            None => BoxRow::new(Graph::parameter_input_label(n.kind, name).unwrap_or(*name), "image", own),
        })
        .collect();
    let other = n
        .kind
        .params()
        .iter()
        .filter(|s| is_changed(n, image, s) && !exposed.contains(&s.name))
        .map(|s| BoxRow::new(s.label, param_text(s, n.param(s.name, image)), own))
        .collect();
    limit_rows(fixed, other)
}

/// Rows of a group box: each published parameter (label, value read back through its map) and, for a
/// published whole node, that node's changed settings; at most [`MAX_BOX_ROWS`].
pub fn group_rows(graph: &Graph, def: &GroupDef, image: ImageId) -> Vec<BoxRow> {
    let mut rows = Vec::new();
    for p in &def.published {
        let Some(inner) = graph.node(p.node) else { continue };
        let own = own_values(inner, image);
        match &p.param {
            Some(param) => {
                let Some(spec) = inner.param_spec(param) else { continue };
                let v = graph.published_value(p, image).unwrap_or_else(|| inner.param(spec.name, image));
                rows.push(BoxRow::new(p.label.clone(), param_text(spec, v), own));
            }
            None => rows.extend(inner.kind.params().iter().filter(|s| is_changed(inner, image, s)).map(|s| BoxRow::new(s.label, param_text(s, inner.param(s.name, image)), own))),
        }
    }
    limit_rows(Vec::new(), rows)
}

/// The rows of a box: a Source its folder or file list, an Export node its folder, a group its
/// published parameters, any other node its exposed inputs and changed settings.
pub fn box_rows(graph: &Graph, n: &rawgraph_core::Node, image: ImageId) -> Vec<BoxRow> {
    if let Some(def) = n.group() {
        return group_rows(graph, def, image);
    }
    if n.kind.is_source() {
        let s = crate::source_controls::source_summary(n.data(image));
        return if s.is_empty() { Vec::new() } else { vec![BoxRow::new("", s, false)] };
    }
    if n.kind == NodeKind::Export {
        let text = match node_folder(n) {
            Some(f) => format!("\u{2192} {}", crate::source_controls::folder_name(&f)),
            None => "No folder".to_owned(),
        };
        return vec![BoxRow::new("", text, false)];
    }
    if n.kind == NodeKind::Metadata {
        return vec![BoxRow::new("", crate::meta_node::summary_text(&crate::meta_node::edits_of(n, image)), false)];
    }
    param_rows(n, image)
}

/// Parameters of `node` that the Add Input tab can still expose, as (parameter, label).
pub fn addable_inputs(node: &rawgraph_core::Node) -> Vec<(&'static str, &'static str)> {
    if node.group().is_some() {
        return Vec::new();
    }
    Graph::supported_parameter_inputs(node.kind)
        .iter()
        .filter(|p| !node.exposed_inputs().iter().flatten().any(|e| e.parameter == **p))
        .filter_map(|p| Graph::parameter_input_label(node.kind, p).map(|l| (*p, l)))
        .collect()
}

/// Whether a box of this kind has the Add Input tab (some parameter can become an intensity-map input).
pub fn has_input_tab(kind: NodeKind) -> bool {
    kind != NodeKind::Group && !Graph::supported_parameter_inputs(kind).is_empty()
}

/// The built-in Images output channel aliases are routed to, when the kind has one (Add Output tab).
pub fn alias_source(kind: NodeKind) -> Option<usize> {
    kind.outputs().iter().position(|p| p.ty == PortType::Images)
}

/// Channel aliases the Add Output tab can still add.
pub fn addable_outputs(node: &rawgraph_core::Node) -> Vec<&'static str> {
    if node.group().is_some() || alias_source(node.kind).is_none() {
        return Vec::new();
    }
    OUTPUT_ALIASES.iter().copied().filter(|l| !node.exposed_outputs().iter().flatten().any(|e| e.label == *l)).collect()
}

/// Validation issues of the graph by the box that shows them at `level`: an issue inside a closed group
/// is shown on the group box ("Inside the group, Export: …"); issues outside the open level are left out.
/// Several issues of one box are joined with line breaks.
pub fn issue_map(graph: &Graph, level: Option<NodeId>) -> HashMap<NodeId, String> {
    let mut m: HashMap<NodeId, String> = HashMap::new();
    for issue in graph.validate() {
        let Some(shown) = graph.visible_at(level, issue.node) else { continue };
        let message = if shown == issue.node {
            issue.message
        } else {
            let inner = graph.node(issue.node).map_or("node", |n| n.kind.label());
            format!("Inside the group, {inner}: {}", issue.message)
        };
        m.entry(shown)
            .and_modify(|t| {
                t.push('\n');
                t.push_str(&message);
            })
            .or_insert(message);
    }
    m
}

/// Where the tabs and badges of a title bar sit (graph units, x from the box's left edge; every item is
/// [`TAB_SIZE`] high and centred in the title bar). Badges are left out below [`BADGE_MIN_ZOOM`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TitleLayout {
    pub input: Option<f32>,
    pub output: Option<f32>,
    pub mode: Option<f32>,
    /// Left edge and width of the own-values count badge.
    pub count: Option<(f32, f32)>,
    pub warning: Option<f32>,
    /// Left and right edge of the title text.
    pub text: (f32, f32),
}

/// Width of the own-values count badge for `n` images (graph units).
pub fn count_width(n: usize) -> f32 {
    10.0 + 6.5 * n.to_string().len() as f32
}

/// The title bar of `n` at `zoom`: input tab at the left, then from the right the output tab, the mode
/// badge, the own-values count and the warning (as in the egui editor).
pub fn title_layout(n: &NodeGeom, zoom: f32) -> TitleLayout {
    let left = TAB_INSET;
    let mut right = NODE_W - TAB_INSET;
    let mut reserve = |w: f32| {
        let x = right - w;
        right = x - TITLE_GAP;
        x
    };
    let input = n.input_tab.then_some(left);
    let output = n.output_tab.then(|| reserve(TAB_SIZE));
    let badges = zoom >= BADGE_MIN_ZOOM;
    let mode = n.mode.filter(|_| badges).map(|_| reserve(TAB_SIZE));
    let count = (badges && n.mode == Some(Mode::Individual)).then(|| {
        let w = count_width(n.own_count);
        (reserve(w), w)
    });
    let warning = (badges && !n.warning.is_empty()).then(|| reserve(TAB_SIZE));
    let text_left = input.map_or(10.0, |x| x + TAB_SIZE + TITLE_GAP);
    TitleLayout { input, output, mode, count, warning, text: (text_left, right.max(text_left)) }
}

/// Hover text of the mode badge.
pub fn mode_tip(mode: Mode) -> &'static str {
    match mode {
        Mode::All => "Mode All: the same values for every image",
        Mode::Individual => "Mode Individual: values per image",
    }
}

/// Hover text of the own-values count badge.
pub fn count_tip(n: usize) -> String {
    format!("{n} image(s) have their own values on this node")
}

// ------------------------------------------------------------------ per-node timing

/// Per-node CPU timing of the last profiled preview (the canvas context menu turns it on).
#[derive(Clone, Debug, Default)]
pub struct NodeTimings {
    pub rows: HashMap<NodeId, rawgraph_engine::NodeTiming>,
    pub total: std::time::Duration,
    /// The tail ran on the GPU, so those nodes have no CPU time.
    pub gpu_tail: bool,
}

/// What a timing pill shows. `level`: 0 cached / not computed (dim), 1 normal, 2 at least a fifth of
/// the preview (amber), 3 at least half (red).
#[derive(Clone, Debug, PartialEq)]
pub struct Pill {
    pub text: String,
    pub level: i32,
    pub tip: String,
}

impl NodeTimings {
    pub fn new(rows: &[rawgraph_engine::NodeTiming], gpu_tail: bool) -> Self {
        Self { total: rows.iter().map(|r| r.cpu).sum(), rows: rows.iter().map(|r| (r.node, r.clone())).collect(), gpu_tail }
    }

    /// The pill of a box made of `ids` (a node, or the members of a group: their times add up);
    /// `None` when none of them was evaluated.
    pub fn pill(&self, ids: &[NodeId]) -> Option<Pill> {
        let rows: Vec<&rawgraph_engine::NodeTiming> = ids.iter().filter_map(|id| self.rows.get(id)).collect();
        if rows.is_empty() {
            return None;
        }
        let cpu: std::time::Duration = rows.iter().map(|r| r.cpu).sum();
        let computed: u64 = rows.iter().map(|r| r.computed).sum();
        let hits: u64 = rows.iter().map(|r| r.cache_hits).sum();
        let ms = cpu.as_secs_f64() * 1000.0;
        let share = if self.total.is_zero() { 0.0 } else { cpu.as_secs_f64() / self.total.as_secs_f64() };
        let text = if computed == 0 && hits > 0 {
            "cached".to_owned()
        } else if ms < 10.0 {
            format!("{ms:.1} ms")
        } else {
            format!("{ms:.0} ms")
        };
        let level = if computed == 0 {
            0
        } else if share >= 0.5 {
            3
        } else if share >= 0.2 {
            2
        } else {
            1
        };
        let mut tip = format!("{ms:.3} ms exclusive CPU time ({:.0} % of this preview), {computed} computed, {hits} cache hits", share * 100.0);
        if self.gpu_tail {
            tip.push_str("\nThe tail (pointwise and neighbourhood operations) ran on the GPU; those nodes have no CPU time here.");
        }
        Some(Pill { text, level, tip })
    }
}

/// Width of a timing pill with `text` (graph units; monospace-ish estimate, the pill is right-aligned).
pub fn pill_width(text: &str) -> f32 {
    10.0 + 6.6 * text.chars().count() as f32
}

/// The folder a Source reads or an Export node writes to (its summary line opens it); `None` when
/// the node has no such folder or it is not set.
pub fn node_folder(n: &rawgraph_core::Node) -> Option<String> {
    if n.group().is_some() {
        return None;
    }
    if n.kind.is_source() {
        return crate::source_controls::folder_of(n).0;
    }
    if n.kind == NodeKind::Export {
        let dir = export_spec(n, ImageId(0)).text.out_dir;
        return (!dir.trim().is_empty()).then_some(dir);
    }
    None
}

/// Centre of port `index` of a node at `pos` (graph units) with the plain layout: all inputs on the
/// left edge, all outputs on the right edge, one row each. Exposed inputs of a node box sit on their
/// parameter rows instead (see [`NodeGeom::port`]).
pub fn port_pos(pos: P, output: bool, index: usize) -> P {
    [pos[0] + if output { NODE_W } else { 0.0 }, pos[1] + port_row_y(index)]
}

/// Centre of port row `row`, relative to the node top.
fn port_row_y(row: usize) -> f32 {
    TITLE_H + BODY_GAP + (row as f32 + 0.5) * ROW_H
}

/// Port labels of a box, inputs then outputs (empty string for a removed exposed port or for an
/// exposed input, whose parameter row names it).
fn port_labels(n: &rawgraph_core::Node) -> (Vec<String>, Vec<String>) {
    if let Some(g) = n.group() {
        return (g.inputs.iter().map(|p| p.label.clone()).collect(), g.outputs.iter().map(|p| p.label.clone()).collect());
    }
    let mut ins: Vec<String> = (0..n.builtin_input_len()).map(|i| n.builtin_input_label(i).unwrap_or_default()).collect();
    ins.extend(n.exposed_inputs().iter().map(|_| String::new()));
    let mut outs: Vec<String> = n.kind.outputs().iter().map(|s| s.label.to_owned()).collect();
    outs.extend(n.exposed_outputs().iter().map(|e| e.as_ref().map_or_else(String::new, |o| o.label.clone())));
    (ins, outs)
}

/// Port centres relative to the node top (`None`: a removed exposed port, not drawn and not hit) and
/// the number of port rows. Built-in inputs take the port rows from the top; exposed inputs sit on the
/// parameter rows (they are the first rows, see [`param_rows`]); outputs, built-in then aliases, take
/// the port rows (a removed alias leaves no gap).
///
/// `ranges` is the number of range outputs a Metadata Filter shows (`None`: every built-in output is shown):
/// the range ports past it are hidden and Unmatched moves up under the last shown range.
fn port_layout(n: &rawgraph_core::Node, ranges: Option<usize>) -> (Vec<Option<f32>>, Vec<Option<f32>>, usize) {
    if let Some(g) = n.group() {
        let rows = g.inputs.len().max(g.outputs.len()).max(1);
        return ((0..g.inputs.len()).map(|i| Some(port_row_y(i))).collect(), (0..g.outputs.len()).map(|i| Some(port_row_y(i))).collect(), rows);
    }
    let builtin_in = n.builtin_input_len();
    let mut outs: Vec<Option<f32>> = (0..n.kind.outputs().len()).map(|i| Some(port_row_y(i))).collect();
    let mut row = outs.len();
    if let Some(k) = ranges.filter(|k| *k < SPLIT_RANGES) {
        for (i, y) in outs.iter_mut().enumerate() {
            *y = match i {
                i if i < k => Some(port_row_y(i)),
                SPLIT_UNMATCHED_PORT => Some(port_row_y(k)),
                _ => None,
            };
        }
        row = k + 1;
    }
    for e in n.exposed_outputs() {
        outs.push(e.as_ref().map(|_| {
            row += 1;
            port_row_y(row - 1)
        }));
    }
    let rows = builtin_in.max(row).max(1);
    let top = TITLE_H + BODY_GAP + rows as f32 * ROW_H;
    let mut ins: Vec<Option<f32>> = (0..builtin_in).map(|i| Some(port_row_y(i))).collect();
    let mut k = 0;
    for e in n.exposed_inputs() {
        ins.push(e.as_ref().map(|_| {
            k += 1;
            top + (k as f32 - 0.5) * PARAM_H
        }));
    }
    (ins, outs, rows)
}

/// Stored wires that carry data to `viewed` (it and everything upstream of it): the active path. A
/// viewed group stands for the node behind its first output.
pub fn active_edges(graph: &Graph, viewed: Option<NodeId>) -> Vec<Edge> {
    let Some(v) = viewed.and_then(|v| graph.view_target(v)).map(|(n, _)| n) else { return Vec::new() };
    let mut seen = vec![v];
    let mut out: Vec<Edge> = Vec::new();
    let mut i = 0;
    while i < seen.len() {
        let n = seen[i];
        i += 1;
        for e in graph.edges().iter().filter(|e| e.to == n) {
            if !out.contains(e) {
                out.push(*e);
            }
            if !seen.contains(&e.from) {
                seen.push(e.from);
            }
        }
    }
    out
}

/// The wires on the path into `viewed` that carry `image` there, following the routing the renderer
/// uses: of the wires into one image input the first whose source holds the image; a Metadata Filter
/// sends it through one output only; a Merge takes it from the input that supplies it; a Layer takes
/// each layer's own picture from its input; a bypassed node only from its pass-through input; a mask
/// or intensity-map input carries the same image or the one picture its source makes. `None` when the
/// viewed node does not show `image` (the caller then marches every wire of the path, as without an image).
pub fn image_path_edges(graph: &Graph, viewed: NodeId, image: ImageId, catalog: &rawgraph_core::Catalog) -> Option<Vec<Edge>> {
    let (target, port) = graph.view_target(viewed)?;
    let shown = if port == 0 { graph.contains_in(target, image, catalog) } else { graph.contains_output_in(target, port, image, catalog) };
    if !shown {
        return None;
    }
    let mut out: Vec<Edge> = Vec::new();
    let mut seen: Vec<(NodeId, ImageId)> = Vec::new();
    let mut stack = vec![(target, image)];
    while let Some((node, img)) = stack.pop() {
        if seen.contains(&(node, img)) || seen.len() > 4096 {
            continue;
        }
        seen.push((node, img));
        for (edge, carried) in carrying_inputs(graph, node, img, catalog) {
            if !out.contains(&edge) {
                out.push(edge);
            }
            stack.push((edge.from, carried));
        }
    }
    Some(out)
}

/// The wires into `node` that bring it what it needs for `image`, each with the image it carries.
fn carrying_inputs(graph: &Graph, node: NodeId, image: ImageId, catalog: &rawgraph_core::Catalog) -> Vec<(Edge, ImageId)> {
    let Some(n) = graph.node(node) else { return Vec::new() };
    let holds = |e: &Edge, img: ImageId| graph.contains_output_in(e.from, e.from_port, img, catalog);
    let first = |port: usize, img: ImageId| graph.input_edges(node, port).find(|e| holds(e, img)).map(|e| (*e, img));
    if graph.is_bypassed(node) {
        return graph.bypass_input(node).and_then(|p| first(p, image)).into_iter().collect();
    }
    let builtin = n.builtin_input_len();
    let mut out: Vec<(Edge, ImageId)> = Vec::new();
    match n.kind {
        NodeKind::Merge => out.extend(graph.merge_source_in(node, image, catalog).and_then(|p| first(p, image))),
        NodeKind::Layer => match graph.layer_sources(node, image, catalog) {
            Some(layers) => {
                for (port, shown) in layers.iter().enumerate() {
                    if let Some(img) = shown {
                        out.extend(first(port, *img));
                    }
                }
            }
            None => out.extend((0..builtin).filter_map(|port| first(port, image))),
        },
        _ => out.extend((0..builtin).filter_map(|port| first(port, image))),
    }
    // Masks and intensity maps: the same image, else the one picture a single-image source makes.
    for port in builtin..n.input_len() {
        let Some(e) = graph.input_edges(node, port).next().copied() else { continue };
        if holds(&e, image) {
            out.push((e, image));
        } else if let [only] = graph.members(e.from, e.from_port, catalog).as_slice() {
            out.push((e, *only));
        }
    }
    out
}

/// How a node is tinted: Source-like inputs and Output-like sinks stand out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Normal,
    Source,
    Sink,
    Group,
}

/// Colour of a node kind's title bar: one colour per category.
pub fn kind_accent(kind: NodeKind) -> [u8; 3] {
    match kind {
        NodeKind::Source | NodeKind::LiveCapture => return [52, 104, 70],
        NodeKind::Output => return [130, 56, 56],
        NodeKind::Export => return [120, 62, 96],
        NodeKind::Layer => return [36, 112, 126],
        _ => {}
    }
    match kind.category() {
        "Develop" => [146, 88, 40],
        "Tone" => [52, 82, 130],
        "Colour" => [120, 64, 118],
        "Detail" => [98, 66, 128],
        "Geometry" => [56, 108, 92],
        "Effects" => [100, 84, 56],
        "Collection" => [40, 110, 104],
        "Generators" => [128, 90, 34],
        "Structure" => GROUP_COLOR,
        _ => [70, 76, 90],
    }
}

/// Default colour of a group box.
pub const GROUP_COLOR: [u8; 3] = [88, 92, 132];

#[derive(Clone, Debug, PartialEq)]
pub struct NodeGeom {
    pub id: NodeId,
    pub pos: P,
    pub inputs: usize,
    pub outputs: usize,
    pub label: String,
    pub bypassed: bool,
    pub role: Role,
    pub accent: [u8; 3],
    /// Input port labels (one per input) and output port labels.
    pub in_labels: Vec<String>,
    pub out_labels: Vec<String>,
    /// Port centres relative to the node top (`None`: a removed exposed port) and the port row count.
    pub in_y: Vec<Option<f32>>,
    pub out_y: Vec<Option<f32>>,
    pub port_rows: usize,
    /// Parameter rows under the port rows (exposed inputs first, then changed settings; a Source or
    /// Export its folder; a group its published parameters).
    pub rows: Vec<BoxRow>,
    /// The first row names a folder (Source / Export) and opens it when clicked on a selected box.
    pub link: bool,
    /// The title bar has the Add Input / Add Output tab.
    pub input_tab: bool,
    pub output_tab: bool,
    /// Mode of the box's own values when the badge is shown (a top-level node with parameters).
    pub mode: Option<Mode>,
    /// Images with their own values on this node (the count badge in Individual mode).
    pub own_count: usize,
    /// Validation problems shown on this box (empty: no warning badge); one per line.
    pub warning: String,
    /// The node and, for a group, every node inside it (its timing pill adds them up).
    pub members: Vec<NodeId>,
}

impl NodeGeom {
    /// Whether graph point `g` is on the first parameter row (the folder line) of this box.
    pub fn on_summary(&self, g: P) -> bool {
        let top = self.pos[1] + TITLE_H + BODY_GAP + self.port_rows as f32 * ROW_H;
        g[0] >= self.pos[0] && g[0] <= self.pos[0] + NODE_W && g[1] >= top && g[1] <= top + SUMMARY_H
    }

    pub fn size(&self) -> P {
        [NODE_W, TITLE_H + BODY_GAP + self.port_rows as f32 * ROW_H + self.rows.len() as f32 * PARAM_H + PAD]
    }

    /// Centre of a port (graph units); `None` for a removed exposed port.
    pub fn port_opt(&self, output: bool, index: usize) -> Option<P> {
        let ys = if output { &self.out_y } else { &self.in_y };
        let y = (*ys.get(index)?)?;
        Some([self.pos[0] + if output { NODE_W } else { 0.0 }, self.pos[1] + y])
    }

    pub fn port(&self, output: bool, index: usize) -> P {
        self.port_opt(output, index).unwrap_or_else(|| port_pos(self.pos, output, index))
    }

    pub fn contains(&self, g: P) -> bool {
        let s = self.size();
        g[0] >= self.pos[0] && g[0] <= self.pos[0] + s[0] && g[1] >= self.pos[1] && g[1] <= self.pos[1] + s[1]
    }

    /// The title bar tab under graph point `g`: `Some(false)` Add Input, `Some(true)` Add Output.
    pub fn tab_at(&self, g: P, zoom: f32) -> Option<bool> {
        let t = title_layout(self, zoom);
        let cy = self.pos[1] + TITLE_H / 2.0;
        if (g[1] - cy).abs() > TAB_SIZE / 2.0 + 1.0 {
            return None;
        }
        let on = |x: Option<f32>| x.is_some_and(|x| g[0] >= self.pos[0] + x - 1.0 && g[0] <= self.pos[0] + x + TAB_SIZE + 1.0);
        if on(t.input) {
            Some(false)
        } else if on(t.output) {
            Some(true)
        } else {
            None
        }
    }

    /// Hover text of the badge or tab under graph point `g` (empty: none).
    pub fn tip_at(&self, g: P, zoom: f32) -> String {
        let t = title_layout(self, zoom);
        let cy = self.pos[1] + TITLE_H / 2.0;
        if (g[1] - cy).abs() > TAB_SIZE / 2.0 {
            return String::new();
        }
        let x = g[0] - self.pos[0];
        let on = |left: Option<f32>, w: f32| left.is_some_and(|l| x >= l && x <= l + w);
        if on(t.warning, TAB_SIZE) {
            self.warning.clone()
        } else if t.count.is_some_and(|(l, w)| x >= l && x <= l + w) {
            count_tip(self.own_count)
        } else if on(t.mode, TAB_SIZE) {
            self.mode.map(mode_tip).unwrap_or_default().to_owned()
        } else if on(t.input, TAB_SIZE) {
            "Add Input: drive a parameter per pixel from an image".to_owned()
        } else if on(t.output, TAB_SIZE) {
            "Add Output: a channel of the picture as an extra output".to_owned()
        } else {
            String::new()
        }
    }
}

/// A port of the open group, drawn as a small box beside its inside: an input stub feeds the inner
/// nodes (it has an output port on its right edge), an output stub receives (input port on the left).
#[derive(Clone, Debug, PartialEq)]
pub struct StubGeom {
    pub index: usize,
    /// True for the group's output stub.
    pub output: bool,
    pub pos: P,
    pub label: String,
}

impl StubGeom {
    pub fn port(&self) -> P {
        [self.pos[0] + if self.output { 0.0 } else { STUB_W }, self.pos[1] + STUB_H / 2.0]
    }
}

/// One end of a wire as the canvas draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ep {
    Node(NodeId, usize),
    /// Input stub `index` of the open group (wire source).
    In(usize),
    /// Output stub `index` of the open group (wire target).
    Out(usize),
}

/// A wire between two visible boxes of the level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WireGeom {
    /// The stored wire (between real nodes, also when the box is a group).
    pub edge: Edge,
    pub from: Ep,
    pub to: Ep,
    /// Both ends are the real nodes of the stored wire (no group or stub in between): the wire a
    /// node can be dropped on.
    pub direct: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Port { node: NodeId, port: usize, output: bool },
    Node(NodeId),
    /// Index into `Geometry::wires`.
    Wire(usize),
    Empty,
}

/// Everything the canvas draws and hit-tests, rebuilt from the graph after every change.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Geometry {
    /// Back to front; selected nodes are last (drawn and hit first).
    pub nodes: Vec<NodeGeom>,
    pub stubs: Vec<StubGeom>,
    pub wires: Vec<WireGeom>,
}

/// Range outputs a Metadata Filter shows: its ranges (at least one) and every range port that has a wire.
fn shown_ranges(graph: &Graph, id: NodeId, n: &rawgraph_core::Node, image: ImageId) -> usize {
    let defined = match n.data(image) {
        Some(rawgraph_core::NodeData::Ranges(r)) => r.len(),
        _ => 0,
    };
    let wired = graph.edges().iter().filter(|e| e.from == id && e.from_port < SPLIT_RANGES).map(|e| e.from_port + 1).max().unwrap_or(0);
    defined.max(wired).clamp(1, SPLIT_RANGES)
}

fn node_geom(graph: &Graph, id: NodeId, image: ImageId, issues: &HashMap<NodeId, String>) -> Option<NodeGeom> {
    let n = graph.node(id)?;
    let role = match n.kind {
        NodeKind::Source | NodeKind::LiveCapture => Role::Source,
        NodeKind::Output | NodeKind::Export | NodeKind::VirtualWebcam => Role::Sink,
        NodeKind::Group => Role::Group,
        _ => Role::Normal,
    };
    let accent = n.group().and_then(|d| d.color).unwrap_or_else(|| kind_accent(n.kind));
    let (in_labels, mut out_labels) = port_labels(n);
    let ranges = (n.kind == NodeKind::MetadataSplit).then(|| shown_ranges(graph, id, n, image));
    if ranges.is_some() {
        // A range output carries the name of its range.
        for (port, label) in out_labels.iter_mut().enumerate().take(SPLIT_UNMATCHED_PORT) {
            *label = graph.output_label(id, port, image);
        }
    }
    let (in_y, out_y, port_rows) = port_layout(n, ranges);
    let plain = n.group().is_none();
    // Inside a group the inner node's mode is edited through the group: no badge (as in egui).
    let mode = (plain && graph.parent_of(id).is_none() && !n.kind.params().is_empty()).then_some(n.mode);
    let mut members = vec![id];
    if !plain {
        members.extend(graph.descendants(id));
    }
    Some(NodeGeom {
        id,
        pos: n.pos,
        inputs: n.input_len(),
        outputs: n.output_len(),
        label: n.display_name().to_owned(),
        bypassed: graph.is_bypassed(id),
        role,
        accent,
        in_labels,
        out_labels,
        in_y,
        out_y,
        port_rows,
        rows: box_rows(graph, n, image),
        link: node_folder(n).is_some(),
        input_tab: plain && has_input_tab(n.kind),
        output_tab: plain && alias_source(n.kind).is_some(),
        mode,
        own_count: if plain { n.individual_count() } else { 0 },
        warning: issues.get(&id).cloned().unwrap_or_default(),
        members,
    })
}

/// Size of box `id` (graph units) as the canvas draws it (image 0's rows); a plain card size when the
/// node is unknown.
pub fn box_size(graph: &Graph, id: NodeId) -> P {
    node_geom(graph, id, ImageId(0), &HashMap::new()).map_or_else(|| node_size(1, 1, false), |n| n.size())
}

/// Graph position of output `port` of box `id` as the canvas draws it.
pub fn output_port_at(graph: &Graph, id: NodeId, port: usize) -> Option<P> {
    node_geom(graph, id, ImageId(0), &HashMap::new())?.port_opt(true, port)
}

impl Geometry {
    /// [`Geometry::from_graph_at`] for image 0 (the All values).
    #[cfg(test)]
    pub fn from_graph(graph: &Graph, level: Option<NodeId>, selected: &[NodeId]) -> Geometry {
        Self::from_graph_at(graph, level, selected, ImageId(0))
    }

    /// The boxes of graph level `level` (`None` = top level; a closed group is one box, an open
    /// group shows its members) with their wires and, inside an open group, its port stubs.
    /// `selected` nodes are drawn last; the parameter rows show the values of `image`.
    pub fn from_graph_at(graph: &Graph, level: Option<NodeId>, selected: &[NodeId], image: ImageId) -> Geometry {
        let issues = issue_map(graph, level);
        let mut nodes: Vec<NodeGeom> = graph.children(level).into_iter().filter_map(|id| node_geom(graph, id, image, &issues)).collect();
        nodes.sort_by_key(|n| selected.contains(&n.id));
        let mut geo = Geometry { nodes, stubs: Vec::new(), wires: Vec::new() };
        if let Some(def) = level.and_then(|l| graph.node(l)).and_then(|n| n.group()) {
            let (min, max) = geo.bounds().unwrap_or(([0.0, 0.0], [0.0, 0.0]));
            for (output, ports, x) in [(false, &def.inputs, min[0] - STUB_W - 70.0), (true, &def.outputs, max[0] + 70.0)] {
                for (i, p) in ports.iter().enumerate() {
                    geo.stubs.push(StubGeom { index: i, output, pos: [x, min[1] + i as f32 * (STUB_H + 10.0)], label: p.label.clone() });
                }
            }
        }
        geo.wires = graph
            .level_edges(level)
            .into_iter()
            .filter_map(|le| {
                let ep = |e: End, target: bool| match e {
                    End::Node { node, port } => Ep::Node(node, port),
                    End::Boundary { port } if target => Ep::Out(port),
                    End::Boundary { port } => Ep::In(port),
                };
                let (from, to) = (ep(le.from, false), ep(le.to, true));
                let direct = matches!((from, to), (Ep::Node(a, _), Ep::Node(b, _)) if a == le.edge.from && b == le.edge.to);
                geo.end_pos(from, true).and(geo.end_pos(to, false)).map(|_| WireGeom { edge: le.edge, from, to, direct })
            })
            .collect();
        geo
    }

    /// Index (into `nodes`) of the front-most box under screen point `p` when `p` is on its
    /// clickable folder summary line.
    pub fn link_at(&self, view: &View, p: P) -> Option<usize> {
        let g = view.to_graph(p);
        let i = self.nodes.iter().rposition(|n| n.contains(g))?;
        (self.nodes[i].link && self.nodes[i].on_summary(g)).then_some(i)
    }

    /// The Add Input (`false`) / Add Output (`true`) tab of the front-most box under screen point `p`.
    pub fn tab_at(&self, view: &View, p: P) -> Option<(NodeId, bool)> {
        let g = view.to_graph(p);
        let n = self.nodes.iter().rev().find(|n| n.contains(g))?;
        n.tab_at(g, view.zoom).map(|output| (n.id, output))
    }

    /// Hover text of the title bar badge or tab under screen point `p` (empty: none).
    pub fn tip_at(&self, view: &View, p: P) -> String {
        let g = view.to_graph(p);
        self.nodes.iter().rev().find(|n| n.contains(g)).map_or_else(String::new, |n| n.tip_at(g, view.zoom))
    }

    pub fn node(&self, id: NodeId) -> Option<&NodeGeom> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// Graph position of a wire end; `source` is true for the output end of a wire.
    pub fn end_pos(&self, e: Ep, source: bool) -> Option<P> {
        match e {
            Ep::Node(id, port) => Some(self.node(id)?.port(source, port)),
            Ep::In(i) => self.stubs.iter().find(|s| !s.output && s.index == i).map(StubGeom::port),
            Ep::Out(i) => self.stubs.iter().find(|s| s.output && s.index == i).map(StubGeom::port),
        }
    }

    /// Wire `i` as a bezier in graph units.
    pub fn wire_curve(&self, i: usize) -> Option<[P; 4]> {
        let w = self.wires.get(i)?;
        Some(curve(self.end_pos(w.from, true)?, self.end_pos(w.to, false)?))
    }

    /// Union of all boxes and stubs (graph min/max corners); `None` when there is nothing.
    pub fn bounds(&self) -> Option<(P, P)> {
        let boxes = self.nodes.iter().map(|n| (n.pos, n.size())).chain(self.stubs.iter().map(|s| (s.pos, [STUB_W, STUB_H])));
        boxes.fold(None, |acc: Option<(P, P)>, (p, s)| {
            let (lo, hi) = (p, [p[0] + s[0], p[1] + s[1]]);
            Some(match acc {
                None => (lo, hi),
                Some((min, max)) => ([min[0].min(lo[0]), min[1].min(lo[1])], [max[0].max(hi[0]), max[1].max(hi[1])]),
            })
        })
    }

    /// Boxes that overlap the graph-space rectangle `min`..`max`.
    pub fn in_rect(&self, min: P, max: P) -> Vec<NodeId> {
        self.nodes
            .iter()
            .filter(|n| {
                let s = n.size();
                n.pos[0] <= max[0] && n.pos[0] + s[0] >= min[0] && n.pos[1] <= max[1] && n.pos[1] + s[1] >= min[1]
            })
            .map(|n| n.id)
            .collect()
    }

    /// The wire (index into `wires`) a free node would be inserted into when dropped where it is:
    /// the node must have an input, an output and no wire; the wire must run between two real
    /// nodes (not through a group or stub) and pass within [`INSERT_DIST`] of the node's centre.
    pub fn insert_target(&self, id: NodeId) -> Option<usize> {
        let n = self.node(id)?;
        if n.inputs == 0 || n.outputs == 0 {
            return None;
        }
        let touches = |e: &Ep| matches!(e, Ep::Node(x, _) if *x == id);
        if self.wires.iter().any(|w| touches(&w.from) || touches(&w.to)) {
            return None;
        }
        let s = n.size();
        let centre = [n.pos[0] + s[0] / 2.0, n.pos[1] + s[1] / 2.0];
        let mut best: Option<(usize, f32)> = None;
        for (i, w) in self.wires.iter().enumerate() {
            if !w.direct {
                continue;
            }
            let Some(c) = self.wire_curve(i) else { continue };
            let d = distance_to_curve(&c, centre);
            if d <= INSERT_DIST && best.is_none_or(|(_, b)| d < b) {
                best = Some((i, d));
            }
        }
        best.map(|(i, _)| i)
    }

    /// What is under screen point `p`: ports first, then node bodies (front to back), then wires.
    pub fn hit(&self, view: &View, p: P) -> Hit {
        let radius = (PORT_R * 1.6 * view.zoom).max(7.0);
        for n in self.nodes.iter().rev() {
            for (output, count) in [(true, n.outputs), (false, n.inputs)] {
                for i in 0..count {
                    let Some(q) = n.port_opt(output, i) else { continue };
                    if dist(view.to_screen(q), p) <= radius {
                        return Hit::Port { node: n.id, port: i, output };
                    }
                }
            }
        }
        let g = view.to_graph(p);
        if let Some(n) = self.nodes.iter().rev().find(|n| n.contains(g)) {
            return Hit::Node(n.id);
        }
        let mut best: Option<(usize, f32)> = None;
        for i in 0..self.wires.len() {
            let Some(c) = self.wire_curve(i) else { continue };
            let d = distance_to_curve(&c.map(|q| view.to_screen(q)), p);
            if d <= WIRE_HIT && best.is_none_or(|(_, b)| d < b) {
                best = Some((i, d));
            }
        }
        best.map_or(Hit::Empty, |(i, _)| Hit::Wire(i))
    }
}

// ------------------------------------------------------------------ wires

/// Cubic bezier from an output port `a` to an input port `b`, leaving and entering horizontally.
pub fn curve(a: P, b: P) -> [P; 4] {
    let dx = ((b[0] - a[0]).abs() * 0.5).max(40.0);
    [a, [a[0] + dx, a[1]], [b[0] - dx, b[1]], b]
}

pub fn bezier_at(c: &[P; 4], t: f32) -> P {
    let u = 1.0 - t;
    let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
    [
        w[0] * c[0][0] + w[1] * c[1][0] + w[2] * c[2][0] + w[3] * c[3][0],
        w[0] * c[0][1] + w[1] * c[1][1] + w[2] * c[2][1] + w[3] * c[3][1],
    ]
}

fn distance_to_segment(p: P, a: P, b: P) -> f32 {
    let ab = sub(b, a);
    let len2 = ab[0] * ab[0] + ab[1] * ab[1];
    if len2 <= f32::EPSILON {
        return dist(p, a);
    }
    let ap = sub(p, a);
    let t = ((ap[0] * ab[0] + ap[1] * ab[1]) / len2).clamp(0.0, 1.0);
    dist(p, [a[0] + ab[0] * t, a[1] + ab[1] * t])
}

/// Distance from `p` to the curve, measured on a polyline of `CURVE_STEPS` segments.
pub fn distance_to_curve(c: &[P; 4], p: P) -> f32 {
    let mut prev = c[0];
    let mut best = f32::MAX;
    for i in 1..=CURVE_STEPS {
        let next = bezier_at(c, i as f32 / CURVE_STEPS as f32);
        best = best.min(distance_to_segment(p, prev, next));
        prev = next;
    }
    best
}

/// SVG path data of the curve (Slint `Path.commands`).
pub fn svg(c: &[P; 4]) -> String {
    format!("M {:.1} {:.1} C {:.1} {:.1} {:.1} {:.1} {:.1} {:.1}", c[0][0], c[0][1], c[1][0], c[1][1], c[2][0], c[2][1], c[3][0], c[3][1])
}


/// Dashes along the bezier `c` (screen units) as SVG path data: dashes of `DASH_ON` px every
/// `DASH_PERIOD` px, shifted forward by `phase` px so they march from the output to the input.
pub fn dash_path(c: &[P; 4], phase: f32) -> String {
    let pts: Vec<P> = (0..=CURVE_STEPS).map(|i| bezier_at(c, i as f32 / CURVE_STEPS as f32)).collect();
    let mut cum = vec![0.0f32];
    for w in pts.windows(2) {
        cum.push(cum[cum.len() - 1] + dist(w[0], w[1]));
    }
    let total = cum[cum.len() - 1];
    let at = |s: f32| -> P {
        let i = cum.partition_point(|l| *l < s).clamp(1, pts.len() - 1);
        let (l0, l1) = (cum[i - 1], cum[i]);
        let t = if l1 > l0 { ((s - l0) / (l1 - l0)).clamp(0.0, 1.0) } else { 0.0 };
        [pts[i - 1][0] + (pts[i][0] - pts[i - 1][0]) * t, pts[i - 1][1] + (pts[i][1] - pts[i - 1][1]) * t]
    };
    let mut out = String::new();
    let mut start = phase.rem_euclid(DASH_PERIOD) - DASH_PERIOD;
    while start < total {
        let (a, b) = (start.max(0.0), (start + DASH_ON).min(total));
        if b > a {
            let p = at(a);
            out.push_str(&format!("M {:.1} {:.1} ", p[0], p[1]));
            for i in 0..pts.len() {
                if cum[i] > a && cum[i] < b {
                    out.push_str(&format!("L {:.1} {:.1} ", pts[i][0], pts[i][1]));
                }
            }
            let q = at(b);
            out.push_str(&format!("L {:.1} {:.1} ", q[0], q[1]));
        }
        start += DASH_PERIOD;
    }
    out.trim_end().to_owned()
}

// ------------------------------------------------------------------ add-node search

/// Other words the add-node search finds a kind by (what other editors call the tool, or what it is
/// used for): "split" finds the Metadata Filter, "crop" the Crop / Rotate node. Lower case.
pub fn kind_aliases(kind: NodeKind) -> &'static [&'static str] {
    match kind {
        NodeKind::Source => &["folder", "import", "files", "input"],
        NodeKind::Exposure => &["brightness", "ev", "stops", "lighten", "darken"],
        NodeKind::Blur => &["blur", "gaussian", "soften", "smooth"],
        NodeKind::Contrast => &["punch"],
        NodeKind::NoiseReduction => &["denoise", "grain removal"],
        NodeKind::Merge => &["combine", "union", "join"],
        NodeKind::Develop => &["temperature", "tint", "wb", "kelvin"],
        NodeKind::DevelopTone => &["highlights", "shadows", "whites", "blacks"],
        NodeKind::HueSaturation => &["saturation", "vibrance", "hue", "color"],
        NodeKind::Sharpen => &["unsharp mask", "crisp"],
        NodeKind::BlackWhite => &["monochrome", "greyscale", "grayscale", "b&w", "bw"],
        NodeKind::LensManual => &["distortion", "vignetting", "chromatic aberration", "lens profile"],
        NodeKind::Transform => &["crop", "rotate", "straighten", "flip", "level", "orientation"],
        NodeKind::PointCurve => &["curve", "rgb curve"],
        NodeKind::Draw => &["brush", "paint", "colour paint", "color paint", "liquify field"],
        NodeKind::MetadataSplit => &["split", "filter", "range", "sort out", "sort", "route", "iso", "rating"],
        NodeKind::ColorWheels => &["colour wheels", "color wheels", "grade", "grading"],
        NodeKind::Clarity => &["texture", "local contrast", "structure"],
        NodeKind::Layer => &["blend", "composite", "overlay", "mask"],
        NodeKind::Export => &["save", "write", "render", "jpeg", "tiff"],
        NodeKind::PixelSort => &["glitch"],
        NodeKind::NormalMap => &["normals", "relief"],
        NodeKind::DepthMap => &["depth"],
        NodeKind::Generator => &["gradient", "solid colour", "solid color", "pattern"],
        NodeKind::Lut => &["cube", "look"],
        NodeKind::HdrMerge => &["bracket", "hdr"],
        NodeKind::Panorama => &["stitch", "pano"],
        NodeKind::ColourRange => &["color range", "select colour", "select color", "key"],
        NodeKind::LiveCapture => &["webcam", "camera", "tether", "monitor"],
        NodeKind::VirtualWebcam => &["obs", "stream"],
        NodeKind::Dehaze => &["haze", "fog"],
        NodeKind::Stabilize => &["stabilise", "deshake", "align"],
        NodeKind::Timelapse => &["deflicker", "holy grail", "ramp"],
        NodeKind::Metadata => &["exif", "iptc", "xmp", "keywords", "time offset", "camera sync"],
        NodeKind::Defringe => &["fringe", "purple fringe"],
        NodeKind::AiMask => &["subject", "sky", "person", "segmentation"],
        NodeKind::SpotRemoval => &["heal", "clone", "dust"],
        NodeKind::Displace => &["warp", "distort", "offset", "displacement map", "displace"],
        NodeKind::Output | NodeKind::Group => &[],
    }
}

/// Whether an alias of `kind` matches the lower-cased trimmed query `q` (one letter only as a word
/// start, so a single typed letter does not pull in every alias that contains it).
fn alias_matches(kind: NodeKind, q: &str) -> bool {
    !q.is_empty() && kind_aliases(kind).iter().any(|a| if q.chars().count() < 2 { a.starts_with(q) } else { a.contains(q) })
}

/// Kinds the add-node list offers: every kind except Output (Export is the sink).
pub fn filter_kinds(query: &str) -> Vec<NodeKind> {
    let q = query.trim().to_lowercase();
    let mut ranked: Vec<(u8, NodeKind)> = NodeKind::ALL
        .iter()
        .copied()
        .filter(|k| *k != NodeKind::Output)
        .filter_map(|k| {
            let label = k.label().to_lowercase();
            let rank = if q.is_empty() || label.starts_with(&q) {
                0
            } else if label.contains(&q) {
                1
            } else if alias_matches(k, &q) || k.category().to_lowercase().contains(&q) {
                2
            } else {
                return None;
            };
            Some((rank, k))
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, k)| k).collect()
}

/// A connection dragged out of a port and released on blank canvas: the new node must offer a port
/// of the matching type on the opposite side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conn {
    /// Dragged from an output port: the new node's input receives it.
    FromOutput { node: NodeId, port: usize },
    /// Dragged from an input port: the new node's output feeds it.
    FromInput { node: NodeId, port: usize },
}

/// The port of `kind` a new node of that kind would connect with (first of the matching type).
pub fn compatible_port(graph: &Graph, conn: Conn, kind: NodeKind) -> Option<usize> {
    match conn {
        Conn::FromOutput { node, port } => {
            let ty = graph.node(node)?.output_type(port)?;
            kind.inputs().iter().position(|p| p.ty == ty)
        }
        Conn::FromInput { node, port } => {
            let ty = graph.node(node)?.input_type(port)?;
            kind.outputs().iter().position(|p| p.ty == ty)
        }
    }
}

/// The (input, output) ports with which a new node of `kind` can be spliced into `edge` (inside
/// group `level`), tried on a copy of the graph.
pub fn splice_ports(graph: &Graph, edge: Edge, kind: NodeKind, level: Option<NodeId>) -> Option<(usize, usize)> {
    for input in 0..kind.inputs().len() {
        for output in 0..kind.outputs().len() {
            let mut trial = graph.clone();
            let id = trial.add_node(kind, [0.0, 0.0]);
            if let Some(group) = level {
                if trial.adopt(group, &[id]).is_err() {
                    continue;
                }
            }
            if trial.splice_edge(edge, id, input, output).is_ok() {
                return Some((input, output));
            }
        }
    }
    None
}

/// The add-node list for `query`: every matching kind; with a dragged connection only kinds with a
/// compatible port, with a wire to splice into only kinds that fit into it.
pub fn search_kinds(graph: &Graph, query: &str, conn: Option<Conn>, splice: Option<Edge>, level: Option<NodeId>) -> Vec<NodeKind> {
    filter_kinds(query)
        .into_iter()
        .filter(|k| conn.is_none_or(|c| compatible_port(graph, c, *k).is_some()) && splice.is_none_or(|e| splice_ports(graph, e, *k, level).is_some()))
        .collect()
}

/// One entry of the add-node list: a node kind, the built-in Develop group, or a saved custom node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Kind(NodeKind),
    DevelopGroup,
    /// A built-in Effects group (Grain, Vignette).
    Preset(Preset),
    /// A saved custom node (`stem` is the file stem, `name` what the list shows).
    Custom { stem: String, name: String },
    /// A saved recipe (several nodes inserted as loose nodes); `stem` is the file stem and the label.
    Recipe { stem: String },
}

/// The built-in effect groups that replaced the Grain and Vignette node kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Grain,
    Vignette,
    /// Draw (Displacement) -> Displace (#163).
    Liquify,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Grain, Preset::Vignette, Preset::Liquify];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Grain => "Grain (group)",
            Preset::Vignette => "Vignette (group)",
            Preset::Liquify => "Liquify (group)",
        }
    }

    fn keywords(self) -> &'static [&'static str] {
        match self {
            Preset::Grain => &["grain", "film", "noise"],
            Preset::Vignette => &["vignette", "vignetting", "darken", "edges"],
            Preset::Liquify => &["liquify", "push", "warp", "bloat", "pucker", "twirl"],
        }
    }
}

/// Category of the built-in effect groups (the Effects menu of the canvas).
pub const PRESET_CATEGORY: &str = "Effects";

/// Category of saved recipes (sorting and matching; the list shows [`Choice::tag`]).
pub const RECIPE_CATEGORY: &str = "Recipes";
/// Extra words that find recipes.
const RECIPE_KEYWORDS: [&str; 1] = ["recipe"];

/// Label of the Develop group entry.
pub const DEVELOP_GROUP_LABEL: &str = "Develop (group)";
/// Category shown for the Develop group (filed under Develop in the add menu).
pub const DEVELOP_GROUP_CATEGORY: &str = "Develop";
/// Category shown for saved custom nodes.
pub const CUSTOM_CATEGORY: &str = "Custom nodes";
/// Extra words that find the Develop group.
const DEVELOP_GROUP_KEYWORDS: [&str; 3] = ["develop", "raw", "basic"];

impl Choice {
    pub fn label(&self) -> String {
        match self {
            Choice::Kind(k) => k.label().to_owned(),
            Choice::DevelopGroup => DEVELOP_GROUP_LABEL.to_owned(),
            Choice::Preset(p) => p.label().to_owned(),
            Choice::Custom { name, .. } => name.clone(),
            Choice::Recipe { stem } => stem.clone(),
        }
    }

    pub fn category(&self) -> &str {
        match self {
            Choice::Kind(k) => k.category(),
            Choice::DevelopGroup => DEVELOP_GROUP_CATEGORY,
            Choice::Preset(_) => PRESET_CATEGORY,
            Choice::Custom { .. } => CUSTOM_CATEGORY,
            Choice::Recipe { .. } => RECIPE_CATEGORY,
        }
    }

    /// The dim text the add-node list shows next to the row: the category, but "Custom node" and "Recipe" for
    /// saved items so the two read differently (a recipe's node count would need parsing the file: omitted).
    pub fn tag(&self) -> &str {
        match self {
            Choice::Custom { .. } => "Custom node",
            Choice::Recipe { .. } => "Recipe",
            other => other.category(),
        }
    }
}

/// Rank of a group entry for the query (0 label prefix / empty, 1 label contains, 2 category or keyword).
fn group_rank(q: &str, label: &str, category: &str, keywords: &[&str]) -> Option<u8> {
    let label = label.to_lowercase();
    if q.is_empty() || label.starts_with(q) {
        Some(0)
    } else if label.contains(q) {
        Some(1)
    } else if category.to_lowercase().contains(q) || keywords.iter().any(|w| w.contains(q) || q.contains(w)) {
        Some(2)
    } else {
        None
    }
}

/// The add-node list includes groups even when their ports are not known until insertion (tests: no recipes).
#[cfg(test)]
pub fn search_choices(graph: &Graph, query: &str, conn: Option<Conn>, splice: Option<Edge>, level: Option<NodeId>, custom: &[(String, String)]) -> Vec<Choice> {
    search_choices_with(graph, query, conn, splice, level, custom, &[])
}

/// [`search_choices`] plus the saved recipes (stems); like custom nodes they are offered with or without a pending
/// connection (the insert wires the first compatible free port, or stays unconnected).
pub fn search_choices_with(graph: &Graph, query: &str, conn: Option<Conn>, splice: Option<Edge>, level: Option<NodeId>, custom: &[(String, String)], recipes: &[String]) -> Vec<Choice> {
    let q = query.trim().to_lowercase();
    let mut ranked: Vec<(u8, Choice)> = search_kinds(graph, query, conn, splice, level).into_iter().map(|k| (kind_rank(&q, k), Choice::Kind(k))).collect();
    if let Some(r) = group_rank(&q, DEVELOP_GROUP_LABEL, DEVELOP_GROUP_CATEGORY, &DEVELOP_GROUP_KEYWORDS) {
        ranked.push((r, Choice::DevelopGroup));
    }
    for p in Preset::ALL {
        if let Some(r) = group_rank(&q, p.label(), PRESET_CATEGORY, p.keywords()) {
            ranked.push((r, Choice::Preset(p)));
        }
    }
    for (stem, name) in custom {
        if let Some(r) = group_rank(&q, name, CUSTOM_CATEGORY, &[]) {
            ranked.push((r, Choice::Custom { stem: stem.clone(), name: name.clone() }));
        }
    }
    for stem in recipes {
        if let Some(r) = group_rank(&q, stem, RECIPE_CATEGORY, &RECIPE_KEYWORDS) {
            ranked.push((r, Choice::Recipe { stem: stem.clone() }));
        }
    }
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, c)| c).collect()
}

/// The rank `filter_kinds` gave `kind` for the lower-cased trimmed query `q`.
fn kind_rank(q: &str, kind: NodeKind) -> u8 {
    let label = kind.label().to_lowercase();
    if q.is_empty() || label.starts_with(q) {
        0
    } else if label.contains(q) {
        1
    } else {
        2
    }
}

/// Vertical offset from a node's top to the centre of its first port row.
fn first_port_dy() -> f32 {
    TITLE_H + BODY_GAP + ROW_H / 2.0
}

/// Top-left of a new node whose first port sits on `at` (graph units): its input port when the
/// connection was dragged from an output, else its output port.
pub fn blank_drop_pos(at: P, from_output: bool) -> P {
    [if from_output { at[0] } else { at[0] - NODE_W }, at[1] - first_port_dy()]
}

/// Top-left of a node spliced into a wire, centred horizontally on `mid` with its port row on it.
pub fn splice_drop_pos(mid: P) -> P {
    [mid[0] - NODE_W / 2.0, mid[1] - first_port_dy()]
}

// ------------------------------------------------------------------ canvas state and visuals

/// Canvas state kept next to the project (UI thread only).
#[derive(Default)]
pub struct GraphUi {
    pub inter: Interaction,
    pub geo: Geometry,
    /// Selected boxes of the open level (the primary one is the app's selected node).
    pub sel: Selection,
    /// The wire a click selected (Delete removes it).
    pub wire: Option<Edge>,
    /// The open group path (breadcrumb).
    pub nav: Nav,
    /// Views of the levels above the open one, restored when going back up.
    pub saved_views: Vec<View>,
    pub history: History,
    /// Copied nodes (internal clipboard).
    pub clip: Option<Subgraph>,
    /// Repeated pastes shift by this many steps.
    pub paste_count: u32,
    /// Wire a dragged node would be inserted into when released.
    pub drop_target: Option<Edge>,
    /// Canvas size in px; zero until the window reports it.
    pub canvas: P,
    /// Fit all as soon as the canvas size is known (set when a project opens).
    pub fit_pending: bool,
    /// The user zoomed or panned: a resize no longer re-fits.
    pub view_touched: bool,
    /// Where the open add-node prompt puts the chosen node and how it wires it (`None`: no prompt open).
    pub search: Option<crate::graph_edit::Place>,
    /// Current add-node search result.
    pub choices: Vec<Choice>,
    /// The output a wire was last dragged from (Ctrl+Space appends after it when its node is selected).
    pub last_port: Option<(NodeId, usize)>,
    /// Ghost of the highlighted add-node entry while the prompt is open.
    pub insert_ghost: Option<crate::insert_ghost::InsertGhost>,
    /// Last pointer position over the canvas (screen), for paste.
    pub mouse: Option<P>,
    /// What the open right-click menu (or the group rename prompt) belongs to.
    pub menu_target: MenuTarget,
    /// Marching-dash phase in screen px.
    pub phase: f32,
    /// The node the viewer shows (set from the app before `rebuild`).
    pub viewed: Option<NodeId>,
    /// Stored wires on the path into the viewed node: they march, the rest are dim and solid.
    pub active: Vec<Edge>,
    /// The wires of `active` that carry the viewed image (see [`image_path_edges`]); `None` without a
    /// viewed image (or when the viewed node does not show it): every active wire marches. Active
    /// wires not in it are drawn muted and do not march.
    pub carrying: Option<Vec<Edge>>,
    /// (edit token, image, node) `carrying` was worked out for.
    pub carrying_key: Option<(u64, Option<ImageId>, Option<NodeId>)>,
    /// Box whose folder summary line was pressed while it was already selected (a click on it opens the folder).
    pub link_press: Option<NodeId>,
    /// The image whose values the parameter rows show (set from the app before `rebuild`; `None`: image 0).
    pub image: Option<ImageId>,
    /// Canvas context menu > Per-node CPU timing: profile previews and show timing pills.
    pub timing_on: bool,
    /// The last profiled preview (`None`: none yet or timing off).
    pub timings: Option<NodeTimings>,
    /// Text copied by Ctrl+C, so a paste from the system clipboard of our own copy is recognised
    /// (and the internal clip is used when the system clipboard cannot be read).
    pub last_copy: Option<String>,
}

impl GraphUi {
    /// A left press (no modifiers): remember the selected box whose folder summary it hit. Call BEFORE
    /// the press is handled, which selects an unselected box.
    pub fn link_press(&mut self, p: P, plain_left: bool) {
        self.link_press = None;
        if plain_left && !self.inter.pan_key {
            self.link_press = self.geo.link_at(&self.inter.view, p).map(|i| self.geo.nodes[i].id).filter(|id| self.sel.contains(*id));
        }
    }

    /// The release of the left button: the box to open when it ends a click (no drag) on the same
    /// summary line that was pressed. Call BEFORE the release is handled.
    pub fn link_release(&mut self, p: P, left: bool) -> Option<NodeId> {
        let pressed = self.link_press.take()?;
        let click = matches!(self.inter.drag, crate::graph_input::Drag::Nodes { moved: false, .. });
        let still = self.geo.link_at(&self.inter.view, p).map(|i| self.geo.nodes[i].id) == Some(pressed);
        (left && click && still).then_some(pressed)
    }

    /// Model index of the selected box whose folder summary is under `p` (-1: none; also while dragging).
    pub fn link_hover(&self, p: P) -> i32 {
        if !matches!(self.inter.drag, crate::graph_input::Drag::Idle) {
            return -1;
        }
        self.geo.link_at(&self.inter.view, p).filter(|&i| self.sel.contains(self.geo.nodes[i].id)).map_or(-1, |i| i as i32)
    }
}

/// What the open right-click menu belongs to (the add-node prompt does not use it).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum MenuTarget {
    #[default]
    None,
    /// Empty canvas, opened at this graph point.
    Canvas(P),
    /// A node or group box.
    Node(NodeId),
    /// A port of a box (`Geometry::hit` finds it: `Hit::Port`).
    Port { node: NodeId, port: usize, output: bool },
    /// The rename prompt of this group.
    Rename(NodeId),
}

/// Title font at zoom 1 (readable) and the smallest font drawn.
pub const LABEL_FONT: f32 = 14.0;
/// Port label font at zoom 1.
pub const PORT_FONT: f32 = 12.0;
pub const MIN_FONT: f32 = 8.0;
/// Parameter row font at zoom 1.
pub const SUMMARY_FONT: f32 = 11.0;
/// Badge and pill font at zoom 1.
pub const BADGE_FONT: f32 = 10.5;

/// One parameter row of a box as drawn: label left, value right (empty label: the value fills the row).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VisRow {
    pub label: String,
    pub value: String,
    pub own: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisNode {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub title_h: f32,
    pub font: f32,
    pub label: String,
    pub accent: [u8; 3],
    pub selected: bool,
    pub bypassed: bool,
    /// 0 normal, 1 source, 2 sink, 3 group.
    pub role: i32,
    /// Parameter rows; the first starts at `rows_y` inside the node (screen px), each `row_h` high.
    pub rows: Vec<VisRow>,
    pub rows_y: f32,
    pub row_h: f32,
    pub row_font: f32,
    /// The first row is a folder link (shown as one while the node is selected).
    pub link: bool,
    /// Title bar items, x inside the node (screen px), negative when absent; all `tab` square and
    /// vertically centred in the title bar. `mode`: -1 no badge, 0 All, 1 Individual.
    pub tab: f32,
    pub in_tab_x: f32,
    pub out_tab_x: f32,
    pub mode: i32,
    pub mode_x: f32,
    pub count: String,
    pub count_x: f32,
    pub count_w: f32,
    pub warn_x: f32,
    pub badge_font: f32,
    /// Title text span inside the node (screen px).
    pub text_x: f32,
    pub text_w: f32,
    /// Timing pill under the box's bottom-right corner (empty text: none); `pill_level` as [`Pill::level`].
    pub pill: String,
    pub pill_level: i32,
    pub pill_w: f32,
    pub pill_h: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisPort {
    pub x: f32,
    pub y: f32,
    pub r: f32,
    pub connected: bool,
    pub output: bool,
    pub label: String,
    /// Font and maximum text width (screen px) of the label.
    pub font: f32,
    pub label_w: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisWire {
    pub commands: String,
    pub selected: bool,
    /// The wire a dragged node would be inserted into.
    pub target: bool,
    /// Carries data to the viewed node (marching dashes, bright).
    pub active: bool,
    /// On the path into the viewed node but does not carry the viewed image (dim, no dashes).
    pub muted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisStub {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub font: f32,
    pub label: String,
    pub output: bool,
}

/// Screen-space description of the canvas, ready to be copied into Slint models.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Visuals {
    pub nodes: Vec<VisNode>,
    pub ports: Vec<VisPort>,
    pub wires: Vec<VisWire>,
    pub stubs: Vec<VisStub>,
    /// Wire being dragged out of a port (empty when none).
    pub preview: String,
    /// Rubber band `[x, y, w, h]`, zero size when none.
    pub band: [f32; 4],
    /// Ghost of the add-node prompt's highlighted entry (screen px; zero width: none).
    pub ghost: VisGhost,
}

/// The insert ghost as drawn: a translucent box with a dashed outline and the entry's name, its wires,
/// and dashed outlines where pushed nodes would go (all SVG path data in canvas px).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VisGhost {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub title_h: f32,
    pub font: f32,
    pub label: String,
    pub outline: String,
    pub wires: String,
    pub moved: String,
}

/// Dash and gap of the ghost outlines at zoom 1 (screen px).
const GHOST_DASH: f32 = 6.0;
const GHOST_PERIOD: f32 = 10.0;

impl VisGhost {
    fn of(g: &crate::insert_ghost::InsertGhost, view: &View) -> VisGhost {
        use crate::insert_ghost::dashed_rect;
        let z = view.zoom;
        let p = view.to_screen(g.pos);
        let (w, h) = (g.size[0] * z, g.size[1] * z);
        let wires = g.wires.iter().map(|c| svg(&c.map(|q| view.to_screen(q)))).collect::<Vec<_>>().join(" ");
        let moved = g
            .moved
            .iter()
            .map(|(pos, size)| {
                let s = view.to_screen(*pos);
                dashed_rect(s[0], s[1], size[0] * z, size[1] * z, GHOST_DASH, GHOST_PERIOD)
            })
            .collect::<Vec<_>>()
            .join(" ");
        VisGhost {
            x: p[0],
            y: p[1],
            w,
            h,
            title_h: TITLE_H * z,
            font: (LABEL_FONT * z).max(MIN_FONT),
            label: g.label.clone(),
            outline: dashed_rect(p[0], p[1], w, h, GHOST_DASH, GHOST_PERIOD),
            wires,
            moved,
        }
    }
}

impl GraphUi {
    pub fn visuals(&self) -> Visuals {
        let view = &self.inter.view;
        let z = view.zoom;
        let mut connected = std::collections::HashSet::new();
        let mut out = Visuals::default();
        for (i, w) in self.geo.wires.iter().enumerate() {
            if let Some(c) = self.geo.wire_curve(i) {
                out.wires.push(VisWire {
                    commands: svg(&c.map(|q| view.to_screen(q))),
                    selected: self.wire == Some(w.edge),
                    target: self.drop_target == Some(w.edge),
                    active: self.marches(&w.edge),
                    muted: self.active.contains(&w.edge) && !self.marches(&w.edge),
                });
                if let Ep::Node(id, port) = w.from {
                    connected.insert((id, port, true));
                }
                if let Ep::Node(id, port) = w.to {
                    connected.insert((id, port, false));
                }
            }
        }
        for n in &self.geo.nodes {
            let s = view.to_screen(n.pos);
            let size = n.size();
            let t = title_layout(n, z);
            let px = |x: Option<f32>| x.map_or(-1.0, |x| x * z);
            let pill = self.pill(n);
            let (pill_text, pill_level) = pill.map_or((String::new(), 0), |p| (p.text, p.level));
            out.nodes.push(VisNode {
                x: s[0],
                y: s[1],
                w: size[0] * z,
                h: size[1] * z,
                title_h: TITLE_H * z,
                font: (LABEL_FONT * z).max(MIN_FONT),
                label: n.label.clone(),
                accent: n.accent,
                selected: self.sel.contains(n.id),
                bypassed: n.bypassed,
                role: match n.role {
                    Role::Normal => 0,
                    Role::Source => 1,
                    Role::Sink => 2,
                    Role::Group => 3,
                },
                rows: n.rows.iter().map(|r| VisRow { label: r.label.clone(), value: r.value.clone(), own: r.own }).collect(),
                rows_y: (TITLE_H + BODY_GAP + n.port_rows as f32 * ROW_H) * z,
                row_h: PARAM_H * z,
                row_font: (SUMMARY_FONT * z).max(MIN_FONT),
                link: n.link,
                tab: TAB_SIZE * z,
                in_tab_x: px(t.input),
                out_tab_x: px(t.output),
                mode: match n.mode.filter(|_| t.mode.is_some()) {
                    None => -1,
                    Some(Mode::All) => 0,
                    Some(Mode::Individual) => 1,
                },
                mode_x: px(t.mode),
                count: if t.count.is_some() { n.own_count.to_string() } else { String::new() },
                count_x: px(t.count.map(|c| c.0)),
                count_w: t.count.map_or(0.0, |c| c.1 * z),
                warn_x: px(t.warning),
                badge_font: (BADGE_FONT * z).max(MIN_FONT),
                text_x: t.text.0 * z,
                text_w: (t.text.1 - t.text.0) * z,
                pill_w: pill_width(&pill_text) * z,
                pill_h: PILL_H * z,
                pill: pill_text,
                pill_level,
            });
            for (output, labels) in [(false, &n.in_labels), (true, &n.out_labels)] {
                for (i, label) in labels.iter().enumerate() {
                    let Some(q) = n.port_opt(output, i) else { continue };
                    let p = view.to_screen(q);
                    out.ports.push(VisPort {
                        x: p[0],
                        y: p[1],
                        r: PORT_R * z.max(0.7),
                        connected: connected.contains(&(n.id, i, output)),
                        output,
                        label: label.clone(),
                        font: (PORT_FONT * z).max(MIN_FONT),
                        label_w: (NODE_W / 2.0 - 14.0) * z,
                    });
                }
            }
        }
        for s in &self.geo.stubs {
            let p = view.to_screen(s.pos);
            out.stubs.push(VisStub { x: p[0], y: p[1], w: STUB_W * z, h: STUB_H * z, font: (LABEL_FONT * z).max(MIN_FONT), label: s.label.clone(), output: s.output });
            let q = view.to_screen(s.port());
            out.ports.push(VisPort { x: q[0], y: q[1], r: PORT_R * z.max(0.7), connected: true, output: !s.output, label: String::new(), font: MIN_FONT, label_w: 0.0 });
        }
        out.preview = self.inter.preview(&self.geo).unwrap_or_default();
        out.band = self.inter.band().unwrap_or([0.0; 4]);
        out.ghost = self.insert_ghost.as_ref().map(|g| VisGhost::of(g, view)).unwrap_or_default();
        out
    }

    /// Whether wire `edge` marches: it feeds the viewed node and, with a viewed image, carries that image.
    pub fn marches(&self, edge: &Edge) -> bool {
        self.active.contains(edge) && self.carrying.as_ref().is_none_or(|c| c.contains(edge))
    }

    /// Dash paths of the wires at the current phase (screen units), one string per wire.
    pub fn flow(&self) -> Vec<String> {
        let view = &self.inter.view;
        (0..self.geo.wires.len())
            .map(|i| {
                if !self.marches(&self.geo.wires[i].edge) {
                    return String::new();
                }
                self.geo.wire_curve(i).map_or_else(String::new, |c| dash_path(&c.map(|q| view.to_screen(q)), self.phase))
            })
            .collect()
    }

    /// Whether any wire marches (nothing to animate otherwise).
    pub fn has_flow(&self) -> bool {
        self.geo.wires.iter().any(|w| self.marches(&w.edge))
    }

    /// The timing pill of box `n` (timing on, zoom large enough, the box was evaluated).
    pub fn pill(&self, n: &NodeGeom) -> Option<Pill> {
        if !self.timing_on || self.inter.view.zoom < PILL_MIN_ZOOM {
            return None;
        }
        self.timings.as_ref()?.pill(&n.members)
    }

    /// Hover text under screen point `p`: a title bar badge or tab, or a timing pill (empty: none).
    pub fn tip_at(&self, p: P) -> String {
        let view = &self.inter.view;
        let tip = self.geo.tip_at(view, p);
        if !tip.is_empty() {
            return tip;
        }
        let g = view.to_graph(p);
        for n in self.geo.nodes.iter().rev() {
            let Some(pill) = self.pill(n) else { continue };
            let s = n.size();
            let (right, top) = (n.pos[0] + s[0], n.pos[1] + s[1] + PILL_GAP);
            if g[0] >= right - pill_width(&pill.text) && g[0] <= right && g[1] >= top && g[1] <= top + PILL_H {
                return pill.tip;
            }
        }
        String::new()
    }

    /// Rebuilds the geometry from `graph` for the open level and drops selection entries that
    /// are gone. Returns the nodes that were deselected.
    pub fn rebuild(&mut self, graph: &Graph) {
        self.active = active_edges(graph, self.viewed);
        self.nav.sync(graph);
        let level = self.nav.level();
        self.sel.retain(|id| graph.node(id).is_some() && graph.parent_of(id) == level);
        self.geo = Geometry::from_graph_at(graph, level, self.sel.ids(), self.image.unwrap_or(ImageId(0)));
        if self.wire.is_some_and(|e| !graph.edges().contains(&e)) {
            self.wire = None;
        }
    }
}
