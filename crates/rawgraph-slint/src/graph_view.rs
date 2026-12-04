//! Node graph canvas logic of the Slint frontend: layout, hit testing, wire curves, pan/zoom and
//! the pointer state machine. No Slint types in here; everything is plain data so it is unit
//! tested. Positions are `[x, y]` in logical pixels: *graph* units are the stored `Node::pos`
//! space, *screen* units are canvas-local pixels (`screen = graph * zoom + pan`).

use rawgraph_core::{Edge, End, Graph, NodeId, NodeKind};

pub type P = [f32; 2];

pub const NODE_W: f32 = 132.0;
pub const TITLE_H: f32 = 22.0;
pub const ROW_H: f32 = 16.0;
pub const PAD: f32 = 6.0;
pub const PORT_R: f32 = 4.5;
pub const MIN_ZOOM: f32 = 0.2;
pub const MAX_ZOOM: f32 = 2.5;
/// Distance (screen px) within which a click selects a wire.
pub const WIRE_HIT: f32 = 6.0;
/// A node drag starts after the pointer moved this far (screen px).
pub const DRAG_SLOP: f32 = 3.0;
pub const FIT_MARGIN: f32 = 32.0;
const CURVE_STEPS: usize = 32;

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
        Self { pan: [24.0, 24.0], zoom: 1.0 }
    }
}

impl View {
    pub fn to_screen(&self, g: P) -> P {
        [g[0] * self.zoom + self.pan[0], g[1] * self.zoom + self.pan[1]]
    }

    pub fn to_graph(&self, s: P) -> P {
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

    /// A view showing `bounds` (graph min/max corners) centred in a canvas of `canvas` pixels.
    /// Never magnifies beyond 1:1; `None` (empty graph) gives the default view.
    pub fn fit(bounds: Option<(P, P)>, canvas: P) -> View {
        let Some((min, max)) = bounds else { return View::default() };
        let size = [(max[0] - min[0]).max(1.0), (max[1] - min[1]).max(1.0)];
        let avail = [(canvas[0] - 2.0 * FIT_MARGIN).max(1.0), (canvas[1] - 2.0 * FIT_MARGIN).max(1.0)];
        let zoom = (avail[0] / size[0]).min(avail[1] / size[1]).clamp(MIN_ZOOM, 1.0);
        let centre = [(min[0] + max[0]) / 2.0, (min[1] + max[1]) / 2.0];
        View { pan: [canvas[0] / 2.0 - centre[0] * zoom, canvas[1] / 2.0 - centre[1] * zoom], zoom }
    }
}

// ------------------------------------------------------------------ node layout

/// Size of a node box (graph units) with the given port counts.
pub fn node_size(inputs: usize, outputs: usize) -> P {
    let rows = inputs.max(outputs).max(1);
    [NODE_W, TITLE_H + rows as f32 * ROW_H + PAD]
}

/// Centre of port `index` of a node at `pos` (graph units). Inputs sit on the left edge, outputs
/// on the right edge.
pub fn port_pos(pos: P, output: bool, index: usize) -> P {
    [pos[0] + if output { NODE_W } else { 0.0 }, pos[1] + TITLE_H + (index as f32 + 0.5) * ROW_H]
}

/// How a node is tinted: Source-like inputs and Output-like sinks stand out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Normal,
    Source,
    Sink,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeGeom {
    pub id: NodeId,
    pub pos: P,
    pub inputs: usize,
    pub outputs: usize,
    pub label: String,
    pub bypassed: bool,
    pub role: Role,
}

impl NodeGeom {
    pub fn size(&self) -> P {
        node_size(self.inputs, self.outputs)
    }

    pub fn port(&self, output: bool, index: usize) -> P {
        port_pos(self.pos, output, index)
    }

    pub fn contains(&self, g: P) -> bool {
        let s = self.size();
        g[0] >= self.pos[0] && g[0] <= self.pos[0] + s[0] && g[1] >= self.pos[1] && g[1] <= self.pos[1] + s[1]
    }
}

/// A wire between two visible boxes of the top level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WireGeom {
    /// The stored wire (between real nodes, also when the box is a group).
    pub edge: Edge,
    pub from: (NodeId, usize),
    pub to: (NodeId, usize),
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
    /// Back to front; the selected node is last (drawn and hit first).
    pub nodes: Vec<NodeGeom>,
    pub wires: Vec<WireGeom>,
}

impl Geometry {
    /// Top-level boxes of `graph` (a group is one box, its inside is not shown) and their wires.
    pub fn from_graph(graph: &Graph, selected: Option<NodeId>) -> Geometry {
        let mut nodes: Vec<NodeGeom> = graph
            .children(None)
            .into_iter()
            .filter_map(|id| {
                let n = graph.node(id)?;
                let role = match n.kind {
                    NodeKind::Source | NodeKind::LiveCapture => Role::Source,
                    NodeKind::Output | NodeKind::Export => Role::Sink,
                    _ => Role::Normal,
                };
                Some(NodeGeom {
                    id,
                    pos: n.pos,
                    inputs: n.input_len(),
                    outputs: n.output_len(),
                    label: n.group().map_or_else(|| n.kind.label().to_owned(), |d| d.label.clone()),
                    bypassed: graph.is_bypassed(id),
                    role,
                })
            })
            .collect();
        if let Some(i) = selected.and_then(|s| nodes.iter().position(|n| n.id == s)) {
            let top = nodes.remove(i);
            nodes.push(top);
        }
        let wires = graph
            .level_edges(None)
            .into_iter()
            .filter_map(|le| match (le.from, le.to) {
                (End::Node { node: a, port: ap }, End::Node { node: b, port: bp }) => Some(WireGeom { edge: le.edge, from: (a, ap), to: (b, bp) }),
                _ => None,
            })
            .collect();
        Geometry { nodes, wires }
    }

    pub fn node(&self, id: NodeId) -> Option<&NodeGeom> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// Wire `i` as a bezier in graph units.
    pub fn wire_curve(&self, i: usize) -> Option<[P; 4]> {
        let w = self.wires.get(i)?;
        let a = self.node(w.from.0)?.port(true, w.from.1);
        let b = self.node(w.to.0)?.port(false, w.to.1);
        Some(curve(a, b))
    }

    /// Union of all boxes (graph min/max corners); `None` when there are no nodes.
    pub fn bounds(&self) -> Option<(P, P)> {
        let mut it = self.nodes.iter();
        let first = it.next()?;
        let s = first.size();
        let (mut min, mut max) = (first.pos, [first.pos[0] + s[0], first.pos[1] + s[1]]);
        for n in it {
            let s = n.size();
            min = [min[0].min(n.pos[0]), min[1].min(n.pos[1])];
            max = [max[0].max(n.pos[0] + s[0]), max[1].max(n.pos[1] + s[1])];
        }
        Some((min, max))
    }

    /// What is under screen point `p`: ports first, then node bodies (front to back), then wires.
    pub fn hit(&self, view: &View, p: P) -> Hit {
        let radius = (PORT_R * 1.6 * view.zoom).max(7.0);
        for n in self.nodes.iter().rev() {
            for (output, count) in [(true, n.outputs), (false, n.inputs)] {
                for i in 0..count {
                    if dist(view.to_screen(n.port(output, i)), p) <= radius {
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

// ------------------------------------------------------------------ pointer state machine

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drag {
    Idle,
    Pan { last: P },
    Node { id: NodeId, offset: P, start: P, moved: bool },
    Wire { node: NodeId, port: usize, output: bool, cursor: P },
}

/// What the app must do after a pointer event (the state machine only touches the view).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    None,
    Select(NodeId),
    SelectWire(Edge),
    ClearWire,
    /// Node dragged to this graph position.
    Move(NodeId, P),
    /// A node drag that really moved ended.
    MoveDone(NodeId),
    Connect { from: NodeId, from_port: usize, to: NodeId, to_port: usize },
    /// Right click on empty canvas at this screen point.
    Menu(P),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Interaction {
    pub view: View,
    pub drag: Drag,
}

impl Default for Interaction {
    fn default() -> Self {
        Self { view: View::default(), drag: Drag::Idle }
    }
}

impl Interaction {
    pub fn press(&mut self, g: &Geometry, p: P, button: Button) -> Action {
        self.drag = Drag::Idle;
        let hit = g.hit(&self.view, p);
        match (button, hit) {
            (Button::Middle, _) => {
                self.drag = Drag::Pan { last: p };
                Action::None
            }
            (Button::Left, Hit::Port { node, port, output }) => {
                self.drag = Drag::Wire { node, port, output, cursor: p };
                Action::None
            }
            (Button::Left, Hit::Node(id)) => {
                let origin = g.node(id).map_or([0.0, 0.0], |n| n.pos);
                let at = self.view.to_graph(p);
                self.drag = Drag::Node { id, offset: sub(at, origin), start: p, moved: false };
                Action::Select(id)
            }
            (Button::Left, Hit::Wire(i)) => g.wires.get(i).map_or(Action::None, |w| Action::SelectWire(w.edge)),
            (Button::Left, Hit::Empty) => {
                self.drag = Drag::Pan { last: p };
                Action::ClearWire
            }
            (Button::Right, Hit::Node(id)) => Action::Select(id),
            (Button::Right, Hit::Empty) => Action::Menu(p),
            (Button::Right, _) => Action::None,
        }
    }

    pub fn moved(&mut self, _g: &Geometry, p: P) -> Action {
        match &mut self.drag {
            Drag::Idle => Action::None,
            Drag::Pan { last } => {
                let d = sub(p, *last);
                *last = p;
                self.view.pan_by(d);
                Action::None
            }
            Drag::Node { id, offset, start, moved } => {
                if !*moved && dist(*start, p) < DRAG_SLOP {
                    return Action::None;
                }
                *moved = true;
                let at = self.view.to_graph(p);
                Action::Move(*id, [(at[0] - offset[0]).round(), (at[1] - offset[1]).round()])
            }
            Drag::Wire { cursor, .. } => {
                *cursor = p;
                Action::None
            }
        }
    }

    pub fn release(&mut self, g: &Geometry, p: P) -> Action {
        let drag = std::mem::replace(&mut self.drag, Drag::Idle);
        match drag {
            Drag::Node { id, moved: true, .. } => Action::MoveDone(id),
            Drag::Wire { node, port, output, .. } => match g.hit(&self.view, p) {
                Hit::Port { node: other, port: other_port, output: other_output } if other_output != output && other != node => {
                    if output {
                        Action::Connect { from: node, from_port: port, to: other, to_port: other_port }
                    } else {
                        Action::Connect { from: other, from_port: other_port, to: node, to_port: port }
                    }
                }
                _ => Action::None,
            },
            _ => Action::None,
        }
    }

    /// Wheel: zoom around the cursor (`delta_y` > 0 zooms in).
    pub fn scroll(&mut self, p: P, delta_y: f32) {
        self.view.zoom_at(p, (1.0 + delta_y / 600.0).clamp(0.5, 2.0));
    }

    pub fn fit(&mut self, g: &Geometry, canvas: P) {
        self.view = View::fit(g.bounds(), canvas);
    }

    /// The wire being dragged out of a port, in screen units (SVG path data).
    pub fn preview(&self, g: &Geometry) -> Option<String> {
        let Drag::Wire { node, port, output, cursor } = self.drag else { return None };
        let anchor = self.view.to_screen(g.node(node)?.port(output, port));
        let c = if output { curve(anchor, cursor) } else { curve(cursor, anchor) };
        // The control offset is in screen pixels here, which is what a preview wants.
        Some(svg(&c))
    }
}

// ------------------------------------------------------------------ add-node search

/// Kinds the add-node list offers: every kind except Output (Export is the sink, as in egui).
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
            } else if k.category().to_lowercase().contains(&q) {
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

// ------------------------------------------------------------------ canvas state and visuals

/// Canvas state kept next to the project (UI thread only).
#[derive(Default)]
pub struct GraphUi {
    pub inter: Interaction,
    pub geo: Geometry,
    /// The wire a click selected (Delete removes it).
    pub wire: Option<Edge>,
    /// Canvas size in px; zero until the window reports it.
    pub canvas: P,
    /// Fit all as soon as the canvas size is known (set when a project opens).
    pub fit_pending: bool,
    /// Where the add-node list was opened, in graph units.
    pub menu_at: Option<P>,
    /// Current add-node search result.
    pub choices: Vec<NodeKind>,
}

pub const LABEL_FONT: f32 = 11.0;

#[derive(Clone, Debug, PartialEq)]
pub struct VisNode {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub title_h: f32,
    pub font: f32,
    pub label: String,
    pub selected: bool,
    pub bypassed: bool,
    /// 0 normal, 1 source, 2 sink.
    pub role: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisPort {
    pub x: f32,
    pub y: f32,
    pub r: f32,
    pub connected: bool,
    pub output: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisWire {
    pub commands: String,
    pub selected: bool,
}

/// Screen-space description of the canvas, ready to be copied into Slint models.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Visuals {
    pub nodes: Vec<VisNode>,
    pub ports: Vec<VisPort>,
    pub wires: Vec<VisWire>,
    /// Wire being dragged out of a port (empty when none).
    pub preview: String,
}

impl GraphUi {
    pub fn visuals(&self, selected: Option<NodeId>) -> Visuals {
        let view = &self.inter.view;
        let z = view.zoom;
        let mut connected = std::collections::HashSet::new();
        let mut out = Visuals::default();
        for (i, w) in self.geo.wires.iter().enumerate() {
            if let Some(c) = self.geo.wire_curve(i) {
                out.wires.push(VisWire { commands: svg(&c.map(|q| view.to_screen(q))), selected: self.wire == Some(w.edge) });
                connected.insert((w.from.0, w.from.1, true));
                connected.insert((w.to.0, w.to.1, false));
            }
        }
        for n in &self.geo.nodes {
            let s = view.to_screen(n.pos);
            let size = n.size();
            out.nodes.push(VisNode {
                x: s[0],
                y: s[1],
                w: size[0] * z,
                h: size[1] * z,
                title_h: TITLE_H * z,
                font: (LABEL_FONT * z).max(5.0),
                label: n.label.clone(),
                selected: selected == Some(n.id),
                bypassed: n.bypassed,
                role: match n.role {
                    Role::Normal => 0,
                    Role::Source => 1,
                    Role::Sink => 2,
                },
            });
            for (output, count) in [(false, n.inputs), (true, n.outputs)] {
                for i in 0..count {
                    let p = view.to_screen(n.port(output, i));
                    out.ports.push(VisPort { x: p[0], y: p[1], r: PORT_R * z.max(0.6), connected: connected.contains(&(n.id, i, output)), output });
                }
            }
        }
        out.preview = self.inter.preview(&self.geo).unwrap_or_default();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visuals_scale_with_the_view_and_mark_connected_ports_and_selection() {
        let (g, a, b) = chain();
        let mut ui = GraphUi::default();
        ui.inter.view = View { pan: [10.0, 10.0], zoom: 2.0 };
        ui.geo = Geometry::from_graph(&g, Some(b));
        ui.wire = Some(ui.geo.wires[0].edge);
        let v = ui.visuals(Some(b));
        assert_eq!(v.nodes.len(), 2);
        let na = v.nodes.iter().find(|n| n.role == 1).unwrap();
        assert!(near(na.x, 10.0) && near(na.w, NODE_W * 2.0));
        assert_eq!(v.nodes.iter().filter(|n| n.selected).count(), 1);
        assert!(v.nodes.last().unwrap().selected);
        // Source: one output; Exposure: one input and one output.
        assert_eq!(v.ports.len(), 3);
        assert_eq!(v.ports.iter().filter(|p| p.connected).count(), 2);
        assert_eq!(v.wires.len(), 1);
        assert!(v.wires[0].selected && v.wires[0].commands.starts_with("M "));
        assert!(v.preview.is_empty());
        let _ = a;
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    fn near2(a: P, b: P) -> bool {
        near(a[0], b[0]) && near(a[1], b[1])
    }

    /// Source (0,0) -> Exposure (300,0), one wire.
    fn chain() -> (Graph, NodeId, NodeId) {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        g.connect(a, b, 0).unwrap();
        (g, a, b)
    }

    #[test]
    fn port_positions_sit_on_the_box_edges() {
        assert!(near2(port_pos([0.0, 0.0], true, 0), [NODE_W, TITLE_H + ROW_H / 2.0]));
        assert!(near2(port_pos([10.0, 20.0], false, 1), [10.0, 20.0 + TITLE_H + 1.5 * ROW_H]));
        let s = node_size(3, 1);
        assert!(near(s[1], TITLE_H + 3.0 * ROW_H + PAD));
        assert!(near(node_size(0, 0)[1], TITLE_H + ROW_H + PAD), "a box has at least one row");
    }

    #[test]
    fn screen_graph_round_trip_and_zoom_keeps_the_cursor_point() {
        let mut v = View { pan: [10.0, -5.0], zoom: 0.8 };
        let g = [123.0, 45.0];
        assert!(near2(v.to_graph(v.to_screen(g)), g));
        let cursor = [200.0, 150.0];
        let under = v.to_graph(cursor);
        v.zoom_at(cursor, 1.5);
        assert!(near(v.zoom, 1.2));
        assert!(near2(v.to_graph(cursor), under));
        v.zoom_at(cursor, 100.0);
        assert!(near(v.zoom, MAX_ZOOM));
        v.zoom_at(cursor, 0.0001);
        assert!(near(v.zoom, MIN_ZOOM));
    }

    #[test]
    fn fit_all_centres_the_bounds_and_never_magnifies() {
        let canvas = [800.0, 300.0];
        let v = View::fit(Some(([0.0, 0.0], [1600.0, 100.0])), canvas);
        assert!(v.zoom < 1.0);
        let (a, b) = (v.to_screen([0.0, 0.0]), v.to_screen([1600.0, 100.0]));
        assert!(a[0] >= -0.01 && b[0] <= canvas[0] + 0.01 && a[1] >= 0.0 && b[1] <= canvas[1]);
        assert!(near((a[0] + b[0]) / 2.0, canvas[0] / 2.0));
        let small = View::fit(Some(([0.0, 0.0], [100.0, 50.0])), canvas);
        assert!(near(small.zoom, 1.0));
        assert_eq!(View::fit(None, canvas), View::default());
    }

    #[test]
    fn geometry_has_one_box_per_node_and_one_wire() {
        let (g, a, b) = chain();
        let geo = Geometry::from_graph(&g, Some(a));
        assert_eq!(geo.nodes.len(), 2);
        assert_eq!(geo.nodes.last().unwrap().id, a, "selected node is drawn on top");
        assert_eq!(geo.wires.len(), 1);
        assert_eq!((geo.wires[0].from, geo.wires[0].to), ((a, 0), (b, 0)));
        assert_eq!(geo.node(a).unwrap().role, Role::Source);
        assert_eq!((geo.node(a).unwrap().inputs, geo.node(a).unwrap().outputs), (0, 1));
        let (min, max) = geo.bounds().unwrap();
        assert!(near2(min, [0.0, 0.0]) && near(max[0], 300.0 + NODE_W));
    }

    #[test]
    fn bezier_hits_its_ends_and_measures_distance() {
        let c = curve([0.0, 0.0], [200.0, 100.0]);
        assert!(near2(bezier_at(&c, 0.0), [0.0, 0.0]));
        assert!(near2(bezier_at(&c, 1.0), [200.0, 100.0]));
        assert!(near2(bezier_at(&c, 0.5), [100.0, 50.0]), "symmetric S curve passes the centre");
        assert!(distance_to_curve(&c, [100.0, 50.0]) < 0.5);
        assert!(distance_to_curve(&c, [100.0, 150.0]) > 50.0);
        assert!(svg(&c).starts_with("M 0.0 0.0 C "));
    }

    #[test]
    fn hit_testing_prefers_ports_then_nodes_then_wires() {
        let (g, a, b) = chain();
        let geo = Geometry::from_graph(&g, None);
        let v = View { pan: [0.0, 0.0], zoom: 1.0 };
        assert_eq!(geo.hit(&v, port_pos([0.0, 0.0], true, 0)), Hit::Port { node: a, port: 0, output: true });
        assert_eq!(geo.hit(&v, port_pos([300.0, 0.0], false, 0)), Hit::Port { node: b, port: 0, output: false });
        assert_eq!(geo.hit(&v, [60.0, 15.0]), Hit::Node(a));
        let mid = bezier_at(&geo.wire_curve(0).unwrap(), 0.5);
        assert_eq!(geo.hit(&v, mid), Hit::Wire(0));
        assert_eq!(geo.hit(&v, [mid[0], mid[1] + 60.0]), Hit::Empty);
        // The same with a pan and zoom.
        let v = View { pan: [50.0, 20.0], zoom: 0.5 };
        assert_eq!(geo.hit(&v, v.to_screen([60.0, 30.0])), Hit::Node(a));
    }

    #[test]
    fn dragging_a_node_reports_moves_after_the_slop_and_a_done() {
        let (g, a, _) = chain();
        let geo = Geometry::from_graph(&g, None);
        let mut i = Interaction { view: View { pan: [0.0, 0.0], zoom: 1.0 }, drag: Drag::Idle };
        assert_eq!(i.press(&geo, [60.0, 15.0], Button::Left), Action::Select(a));
        assert_eq!(i.moved(&geo, [61.0, 15.0]), Action::None, "below the slop");
        assert_eq!(i.moved(&geo, [90.0, 45.0]), Action::Move(a, [30.0, 30.0]));
        assert_eq!(i.release(&geo, [90.0, 45.0]), Action::MoveDone(a));
        // A click without movement is not an edit.
        i.press(&geo, [60.0, 15.0], Button::Left);
        assert_eq!(i.release(&geo, [60.0, 15.0]), Action::None);
    }

    #[test]
    fn dragging_between_ports_connects_in_either_direction() {
        let (g, a, b) = chain();
        let geo = Geometry::from_graph(&g, None);
        let mut i = Interaction { view: View { pan: [0.0, 0.0], zoom: 1.0 }, drag: Drag::Idle };
        let out_a = port_pos([0.0, 0.0], true, 0);
        let in_b = port_pos([300.0, 0.0], false, 0);
        i.press(&geo, out_a, Button::Left);
        i.moved(&geo, [200.0, 100.0]);
        assert!(i.preview(&geo).is_some());
        assert_eq!(i.release(&geo, in_b), Action::Connect { from: a, from_port: 0, to: b, to_port: 0 });
        assert!(i.preview(&geo).is_none());
        i.press(&geo, in_b, Button::Left);
        assert_eq!(i.release(&geo, out_a), Action::Connect { from: a, from_port: 0, to: b, to_port: 0 });
        // Output to output, same node and empty space do nothing.
        i.press(&geo, out_a, Button::Left);
        assert_eq!(i.release(&geo, port_pos([300.0, 0.0], true, 0)), Action::None);
        i.press(&geo, out_a, Button::Left);
        assert_eq!(i.release(&geo, [500.0, 400.0]), Action::None);
    }

    #[test]
    fn empty_drag_and_middle_drag_pan_wheel_zooms_right_click_opens_the_menu() {
        let (g, a, _) = chain();
        let geo = Geometry::from_graph(&g, None);
        let mut i = Interaction { view: View { pan: [0.0, 0.0], zoom: 1.0 }, drag: Drag::Idle };
        assert_eq!(i.press(&geo, [400.0, 300.0], Button::Left), Action::ClearWire);
        i.moved(&geo, [410.0, 320.0]);
        assert!(near2(i.view.pan, [10.0, 20.0]));
        i.release(&geo, [410.0, 320.0]);
        assert_eq!(i.press(&geo, [60.0, 35.0], Button::Middle), Action::None);
        i.moved(&geo, [70.0, 35.0]);
        assert!(near2(i.view.pan, [20.0, 20.0]));
        i.release(&geo, [70.0, 35.0]);
        let before = i.view.to_graph([100.0, 100.0]);
        i.scroll([100.0, 100.0], 120.0);
        assert!(i.view.zoom > 1.0 && near2(i.view.to_graph([100.0, 100.0]), before));
        assert_eq!(i.press(&geo, [700.0, 500.0], Button::Right), Action::Menu([700.0, 500.0]));
        let on_node = i.view.to_screen([60.0, 15.0]);
        assert_eq!(i.press(&geo, on_node, Button::Right), Action::Select(a));
    }

    #[test]
    fn clicking_a_wire_selects_that_edge() {
        let (g, _, _) = chain();
        let geo = Geometry::from_graph(&g, None);
        let mut i = Interaction { view: View { pan: [0.0, 0.0], zoom: 1.0 }, drag: Drag::Idle };
        let mid = bezier_at(&geo.wire_curve(0).unwrap(), 0.5);
        assert_eq!(i.press(&geo, mid, Button::Left), Action::SelectWire(geo.wires[0].edge));
    }

    #[test]
    fn add_search_ranks_prefix_before_substring_and_skips_output() {
        let all = filter_kinds("");
        assert!(!all.contains(&NodeKind::Output) && all.contains(&NodeKind::Export));
        let hits = filter_kinds("EXPO");
        assert_eq!(hits.first(), Some(&NodeKind::Exposure));
        assert!(filter_kinds("zzzzzz").is_empty());
        let by_substring = filter_kinds("sure");
        assert!(by_substring.contains(&NodeKind::Exposure));
    }
}
