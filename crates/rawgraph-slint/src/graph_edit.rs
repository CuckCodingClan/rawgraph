//! Pure graph edits of the canvas that go beyond one `Graph` call: copy/paste with remapping,
//! grouping, drop-on-wire insertion. Each returns `Err(reason)` and leaves the graph unchanged.

use std::collections::{BTreeMap, HashMap};

use rawgraph_core::{Edge, End, Graph, NodeId, NodeKind, Subgraph};

use crate::graph_view::{blank_drop_pos, box_size, compatible_port, output_port_at, splice_drop_pos, splice_ports, Conn, P, PASTE_STEP};

/// Horizontal gap kept between an inserted node and the nodes it feeds (and the node feeding it).
pub const ROOM_GAP: f32 = 40.0;
/// Gap kept to a moved node by an unrelated node pushed out of its way.
pub const ROOM_CLEARANCE: f32 = 16.0;

/// Where a paste lands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Anchor {
    /// Top-left corner of the pasted boxes at this graph position (the pointer).
    At(P),
    /// Shifted from the originals; `n` counts earlier pastes of the same clipboard.
    Offset(u32),
}

/// Copies `ids` (groups come with their inside) and the wires between them.
pub fn copy(graph: &Graph, ids: &[NodeId]) -> Option<Subgraph> {
    let sub = graph.extract_subgraph(ids);
    (!sub.is_empty()).then_some(sub)
}

/// Pastes `sub` as new, unconnected-to-the-rest nodes (internal wires are remapped to the new ids)
/// into the level `level` (`None` = top). Returns the ids of the pasted boxes of that level.
pub fn paste(graph: &mut Graph, sub: &Subgraph, anchor: Anchor, level: Option<NodeId>) -> Result<Vec<NodeId>, String> {
    let backup = graph.clone();
    let offset = match anchor {
        Anchor::Offset(n) => {
            let d = PASTE_STEP * (n + 1) as f32;
            [d, d]
        }
        Anchor::At(_) => [0.0, 0.0],
    };
    let ids = graph.insert_subgraph(sub, offset);
    let top = graph.top_level_of(&ids);
    if let Anchor::At(p) = anchor {
        let mut min = [f32::INFINITY, f32::INFINITY];
        for id in &top {
            if let Some(n) = graph.node(*id) {
                min = [min[0].min(n.pos[0]), min[1].min(n.pos[1])];
            }
        }
        if min[0].is_finite() && min[1].is_finite() {
            let (dx, dy) = (p[0] - min[0], p[1] - min[1]);
            for id in &ids {
                if let Some(n) = graph.node_mut(*id) {
                    n.pos = [n.pos[0] + dx, n.pos[1] + dy];
                }
            }
        }
    }
    if let Some(open) = level {
        if let Err(e) = graph.adopt(open, &top) {
            *graph = backup;
            return Err(format!("Nothing was pasted: {e}"));
        }
    }
    Ok(top)
}

/// Pastes `sub` like [`paste`], then wires the pasted boxes to the add-node context: spliced into `splice`
/// (one box fitting into the wire), or `conn` connected to the first free, compatible port of the pasted boxes
/// (an input for a wire dragged from an output, an output for one dragged from an input). Returns the boxes and
/// whether a wire was made (`true` too when there was nothing to wire); on `false` the nodes stay unconnected.
pub fn paste_linked(graph: &mut Graph, sub: &Subgraph, at: P, level: Option<NodeId>, conn: Option<Conn>, splice: Option<Edge>) -> Result<(Vec<NodeId>, bool), String> {
    let ids = paste(graph, sub, Anchor::At(at), level)?;
    Ok((ids.clone(), link_pasted(graph, &ids, conn, splice)))
}

fn link_pasted(graph: &mut Graph, ids: &[NodeId], conn: Option<Conn>, splice: Option<Edge>) -> bool {
    if conn.is_none() && splice.is_none() {
        return true;
    }
    if splice.is_some() {
        return ids.iter().any(|id| link_group(graph, *id, None, splice));
    }
    let Some(c) = conn else { return true };
    for id in ids {
        let Some(node) = graph.node(*id) else { continue };
        let count = match c {
            Conn::FromOutput { .. } => node.input_len(),
            Conn::FromInput { .. } => node.output_len(),
        };
        for port in 0..count {
            let free = match c {
                Conn::FromOutput { .. } => graph.input_edges(*id, port).next().is_none(),
                Conn::FromInput { .. } => {
                    let (inner, inner_port) = graph.resolve_output(*id, port);
                    !graph.edges().iter().any(|e| e.from == inner && e.from_port == inner_port)
                }
            };
            if !free {
                continue;
            }
            let backup = graph.clone();
            let result = match c {
                Conn::FromOutput { node, port: from } => graph.connect_ports(node, from, *id, port),
                Conn::FromInput { node, port: to } => graph.connect_ports(*id, port, node, to),
            };
            if result.is_ok() {
                return true;
            }
            *graph = backup;
        }
    }
    false
}

/// Groups the boxes `ids` of one level into a new group placed at their top-left corner.
pub fn group(graph: &mut Graph, ids: &[NodeId]) -> Result<NodeId, String> {
    if ids.is_empty() {
        return Err("Select the nodes to group first".to_owned());
    }
    let backup = graph.clone();
    match graph.group_nodes(ids, "Group") {
        Ok(id) => Ok(id),
        Err(e) => {
            *graph = backup;
            Err(e.to_string())
        }
    }
}

/// Dissolves a group; returns its former members.
pub fn ungroup(graph: &mut Graph, id: NodeId) -> Result<Vec<NodeId>, String> {
    graph.ungroup(id).map_err(|e| e.to_string())
}

/// Puts `node` (first input, first output) into `edge`.
pub fn insert_on_wire(graph: &mut Graph, edge: Edge, node: NodeId) -> Result<(), String> {
    graph.splice_edge(edge, node, 0, 0).map_err(|e| format!("Cannot insert: {e}"))
}

/// A box as a rectangle (graph units), min and max corners.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    min: P,
    max: P,
}

impl Rect {
    fn of(graph: &Graph, id: NodeId) -> Option<Rect> {
        let pos = graph.node(id)?.pos;
        let s = box_size(graph, id);
        Some(Rect { min: pos, max: [pos[0] + s[0], pos[1] + s[1]] })
    }

    fn overlaps(&self, o: &Rect) -> bool {
        self.min[0] < o.max[0] && o.min[0] < self.max[0] && self.min[1] < o.max[1] && o.min[1] < self.max[1]
    }

    fn moved(&self, d: P) -> Rect {
        Rect { min: [self.min[0] + d[0], self.min[1] + d[1]], max: [self.max[0] + d[0], self.max[1] + d[1]] }
    }
}

fn shift(graph: &mut Graph, id: NodeId, d: P) {
    if let Some(n) = graph.node_mut(id) {
        n.pos = [(n.pos[0] + d[0]).round(), (n.pos[1] + d[1]).round()];
    }
}

/// Wires between two boxes of `level` as (from box, to box).
fn level_wires(graph: &Graph, level: Option<NodeId>) -> Vec<(NodeId, NodeId)> {
    graph
        .level_edges(level)
        .iter()
        .filter_map(|le| match (le.from, le.to) {
            (End::Node { node: a, .. }, End::Node { node: b, .. }) if a != b => Some((a, b)),
            _ => None,
        })
        .collect()
}

/// Every box reachable from `starts` along `wires` (downstream with `forward`, else upstream), the starts included.
fn reach(wires: &[(NodeId, NodeId)], starts: &[NodeId], forward: bool) -> Vec<NodeId> {
    let mut seen: Vec<NodeId> = Vec::new();
    let mut stack = starts.to_vec();
    while let Some(id) = stack.pop() {
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        stack.extend(wires.iter().filter(|w| if forward { w.0 == id } else { w.1 == id }).map(|w| if forward { w.1 } else { w.0 }));
    }
    seen
}

/// Makes room for the freshly inserted (already placed and wired) box `inserted` of group level `level`
/// (`None`: top level), so it overlaps nothing:
/// 1. the inserted box moves right until it clears the boxes that feed it (by [`ROOM_GAP`]) when it
///    sits on top of one of them (spliced into a short wire);
/// 2. the boxes it feeds must start [`ROOM_GAP`] right of it: if not, they and everything downstream of
///    them move right by the same amount (each box once, so the chain keeps its spacing); upstream
///    boxes never move;
/// 3. any other box the inserted box or a moved box now overlaps is pushed right or down, whichever is
///    the shorter way out (plus [`ROOM_CLEARANCE`]), and may push further boxes the same way.
///
/// Nothing moves when everything fits. Returns whether a box moved. Call it inside the same graph edit
/// as the insert, so both are one undo step.
pub fn make_room(graph: &mut Graph, level: Option<NodeId>, inserted: NodeId) -> bool {
    let Some(mut ins) = Rect::of(graph, inserted) else { return false };
    let wires = level_wires(graph, level);
    let upstream = reach(&wires, &[inserted], false);
    let mut moved_any = false;
    // 1. Clear the feeders it overlaps.
    let feeders: Vec<Rect> = wires.iter().filter(|w| w.1 == inserted).filter_map(|w| Rect::of(graph, w.0)).collect();
    if let Some(right) = feeders.iter().filter(|f| f.overlaps(&ins)).map(|f| f.max[0]).reduce(f32::max) {
        let dx = right + ROOM_GAP - ins.min[0];
        if dx > 0.0 {
            shift(graph, inserted, [dx, 0.0]);
            ins = ins.moved([dx, 0.0]);
            moved_any = true;
        }
    }
    // 2. The downstream chain.
    let seeds: Vec<NodeId> = wires.iter().filter(|w| w.0 == inserted && !upstream.contains(&w.1)).map(|w| w.1).collect();
    let mut fixed: Vec<NodeId> = upstream.clone();
    // (old place or None for the inserted box, new place) of every box that moved or is new.
    let mut moved: Vec<(Option<Rect>, Rect)> = vec![(None, ins)];
    let left = seeds.iter().filter_map(|id| graph.node(*id)).map(|n| n.pos[0]).reduce(f32::min);
    let chain: Vec<NodeId> = reach(&wires, &seeds, true).into_iter().filter(|id| !upstream.contains(id)).collect();
    if let Some(left) = left {
        let dx = (ins.max[0] + ROOM_GAP - left).round();
        if dx > 0.0 {
            for id in &chain {
                let Some(old) = Rect::of(graph, *id) else { continue };
                shift(graph, *id, [dx, 0.0]);
                moved.push((Some(old), old.moved([dx, 0.0])));
                moved_any = true;
            }
        }
    }
    fixed.extend(chain.iter().copied());
    // 3. Unrelated boxes out of the way, one at a time (each moves once).
    let mut others: Vec<(NodeId, Rect)> = graph.children(level).into_iter().filter(|id| !fixed.contains(id)).filter_map(|id| Some((id, Rect::of(graph, id)?))).collect();
    for _ in 0..others.len() {
        let hit = others.iter().enumerate().find_map(|(i, (_, r))| moved.iter().find(|(old, new)| r.overlaps(new) && !old.is_some_and(|o| r.overlaps(&o))).map(|(_, new)| (i, *new)));
        let Some((i, by)) = hit else { break };
        let (id, r) = others.swap_remove(i);
        let right = by.max[0] + ROOM_CLEARANCE - r.min[0];
        let down = by.max[1] + ROOM_CLEARANCE - r.min[1];
        let d = if right <= down { [right.round(), 0.0] } else { [0.0, down.round()] };
        shift(graph, id, d);
        moved.push((Some(r), r.moved(d)));
        moved_any = true;
    }
    moved_any
}

/// The output Ctrl+Space continues from on `node`: `last` (the output the user last dragged a wire
/// from) when it belongs to `node`, else the first image output, else output 0. `None`: no output.
pub fn append_port(graph: &Graph, node: NodeId, last: Option<(NodeId, usize)>) -> Option<usize> {
    let n = graph.node(node)?;
    let count = n.output_len();
    if count == 0 {
        return None;
    }
    if let Some((_, port)) = last.filter(|(id, port)| *id == node && *port < count) {
        return Some(port);
    }
    Some((0..count).find(|&p| n.output_type(p) == Some(rawgraph_core::PortType::Images)).unwrap_or(0))
}

/// Where a box appended after output `port` of `node` goes (top-left, graph units): right of `node`
/// with its first input on the height of that output.
pub fn append_pos(graph: &Graph, node: NodeId, port: usize) -> Option<P> {
    let n = graph.node(node)?;
    let w = box_size(graph, node)[0];
    let y = output_port_at(graph, node, port).map_or(n.pos[1], |p| p[1]);
    Some(blank_drop_pos([n.pos[0] + w + ROOM_GAP, y], true).map(f32::round))
}

/// Ctrl+Space: adds a node of `kind` after output `port` of `node` (inside group `level`): wired from that
/// output to the new node's first compatible input; the wires that left that output now leave the new
/// node's matching output instead (insert after), when it has one. Placed right of `node`, then
/// [`make_room`]. Rolls back on any error. Returns the new node.
pub fn append_after(graph: &mut Graph, kind: NodeKind, node: NodeId, port: usize, level: Option<NodeId>) -> Result<NodeId, String> {
    let backup = graph.clone();
    let result = append_after_inner(graph, kind, node, port, level);
    if result.is_err() {
        *graph = backup;
    }
    result
}

fn append_after_inner(graph: &mut Graph, kind: NodeKind, node: NodeId, port: usize, level: Option<NodeId>) -> Result<NodeId, String> {
    let conn = Conn::FromOutput { node, port };
    let input = compatible_port(graph, conn, kind).ok_or("This node has no input for that output")?;
    let pos = append_pos(graph, node, port).ok_or("Node not found")?;
    let id = graph.add_node(kind, pos);
    if let Some(open) = level {
        graph.adopt(open, &[id]).map_err(|e| e.to_string())?;
    }
    graph.connect_ports(node, port, id, input).map_err(|e| format!("Cannot connect: {e}"))?;
    take_over_consumers(graph, node, port, id)?;
    make_room(graph, level, id);
    Ok(id)
}

/// After box `id` was wired to output `port` of `node`: every other wire leaving that output now leaves
/// `id`'s first output of the same type instead (the new box sits between `node` and its consumers).
/// Nothing changes when `id` has no such output (a sink hangs off the output next to the others).
pub fn take_over_consumers(graph: &mut Graph, node: NodeId, port: usize, id: NodeId) -> Result<(), String> {
    let Some(ty) = graph.node(node).and_then(|n| n.output_type(port)) else { return Ok(()) };
    let Some(out) = graph.node(id).and_then(|n| (0..n.output_len()).find(|&p| n.output_type(p) == Some(ty))) else { return Ok(()) };
    let mut inside = graph.descendants(id);
    inside.push(id);
    let (inner, inner_port) = graph.resolve_output(node, port);
    let consumers: Vec<Edge> = graph.edges().iter().filter(|e| e.from == inner && e.from_port == inner_port && !inside.contains(&e.to)).copied().collect();
    for e in consumers {
        graph.disconnect_edge(e);
        graph.connect_ports(id, out, e.to, e.to_port).map_err(|e| format!("Cannot connect: {e}"))?;
    }
    Ok(())
}

/// Where the add-node prompt puts the chosen node and how it is wired.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    /// Unconnected, top-left corner at this graph point.
    At(P),
    /// A wire dragged from a port and released at `at` on blank canvas: the new node's matching port sits there.
    Wire { at: P, conn: Conn },
    /// Spliced into `edge`, centred on the wire point `mid`; then [`make_room`].
    Splice { mid: P, edge: Edge },
    /// Ctrl+Space: after output `port` of `node` (see [`append_after`]).
    After { node: NodeId, port: usize },
}

impl Place {
    /// The connection the new node must accept (the add-node list only offers kinds that fit).
    pub fn conn(self) -> Option<Conn> {
        match self {
            Place::Wire { conn, .. } => Some(conn),
            Place::After { node, port } => Some(Conn::FromOutput { node, port }),
            _ => None,
        }
    }

    pub fn splice(self) -> Option<Edge> {
        match self {
            Place::Splice { edge, .. } => Some(edge),
            _ => None,
        }
    }

    /// Top-left corner of a new box (graph units, rounded).
    pub fn pos(self, graph: &Graph) -> P {
        let p = match self {
            Place::At(p) => p,
            Place::Wire { at, conn } => blank_drop_pos(at, matches!(conn, Conn::FromOutput { .. })),
            Place::Splice { mid, .. } => splice_drop_pos(mid),
            Place::After { node, port } => append_pos(graph, node, port).unwrap_or([0.0, 0.0]),
        };
        [p[0].round(), p[1].round()]
    }

    /// After a group or custom node `id` was added at [`Place::pos`] and linked with [`Place::conn`] /
    /// [`Place::splice`]: the consumers of an appended-to output move behind it, and room is made.
    pub fn finish(self, graph: &mut Graph, level: Option<NodeId>, id: NodeId) -> Result<(), String> {
        if let Place::After { node, port } = self {
            take_over_consumers(graph, node, port, id)?;
        }
        if matches!(self, Place::Splice { .. } | Place::After { .. }) {
            make_room(graph, level, id);
        }
        Ok(())
    }
}

/// Adds a node of `kind` (inside group `level`) placed and wired as `place` says, making room for it.
/// Rolls the graph back on any error. The add-node prompt and its ghost preview both use this.
pub fn insert_kind(graph: &mut Graph, kind: NodeKind, place: Place, level: Option<NodeId>) -> Result<NodeId, String> {
    if let Place::After { node, port } = place {
        return append_after(graph, kind, node, port, level);
    }
    let pos = place.pos(graph);
    let id = add_linked(graph, kind, pos, level, place.conn(), place.splice())?;
    place.finish(graph, level, id)?;
    Ok(id)
}

/// How [`arrange`] lines up the selected boxes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrange {
    /// One row: every box on the horizontal centre line of the primary box.
    AlignH,
    /// One column: every box at the x of the primary box.
    AlignV,
    /// Equal gaps between the box centres from left to right (the outer two stay).
    DistributeH,
    /// Equal gaps between the box centres from top to bottom (the outer two stay).
    DistributeV,
}

impl Arrange {
    /// Boxes the arrangement needs.
    pub fn min_boxes(self) -> usize {
        match self {
            Arrange::AlignH | Arrange::AlignV => 2,
            Arrange::DistributeH | Arrange::DistributeV => 3,
        }
    }
}

/// Lines up the boxes `ids` (`primary`: the box the others align to, else the first): see [`Arrange`].
/// Returns how many boxes moved; `Err` (graph unchanged) with too few boxes.
pub fn arrange(graph: &mut Graph, ids: &[NodeId], primary: Option<NodeId>, how: Arrange) -> Result<usize, String> {
    let boxes: Vec<(NodeId, P, P)> = ids.iter().filter_map(|id| Some((*id, graph.node(*id)?.pos, box_size(graph, *id)))).collect();
    if boxes.len() < how.min_boxes() {
        return Err(format!("Select at least {} nodes", how.min_boxes()));
    }
    let anchor = primary.and_then(|p| boxes.iter().find(|b| b.0 == p)).unwrap_or(&boxes[0]);
    let mut targets: Vec<(NodeId, P)> = Vec::new();
    match how {
        Arrange::AlignH => {
            let centre = anchor.1[1] + anchor.2[1] / 2.0;
            targets.extend(boxes.iter().map(|(id, pos, size)| (*id, [pos[0], (centre - size[1] / 2.0).round()])));
        }
        Arrange::AlignV => {
            let centre = anchor.1[0] + anchor.2[0] / 2.0;
            targets.extend(boxes.iter().map(|(id, pos, size)| (*id, [(centre - size[0] / 2.0).round(), pos[1]])));
        }
        Arrange::DistributeH | Arrange::DistributeV => {
            let axis = usize::from(how == Arrange::DistributeV);
            let centre = |b: &(NodeId, P, P)| b.1[axis] + b.2[axis] / 2.0;
            let mut sorted = boxes.clone();
            sorted.sort_by(|a, b| centre(a).total_cmp(&centre(b)));
            let (first, last) = (centre(&sorted[0]), centre(&sorted[sorted.len() - 1]));
            let step = (last - first) / (sorted.len() - 1) as f32;
            for (i, b) in sorted.iter().enumerate() {
                let mut pos = b.1;
                pos[axis] = (first + step * i as f32 - b.2[axis] / 2.0).round();
                targets.push((b.0, pos));
            }
        }
    }
    let mut moved = 0;
    for (id, pos) in targets {
        if graph.node(id).is_some_and(|n| n.pos != pos) {
            if let Some(n) = graph.node_mut(id) {
                n.pos = pos;
                moved += 1;
            }
        }
    }
    Ok(moved)
}

/// The wire into the first connected image input of `id` (for a Merge or Layer the first connected
/// one; exposed control inputs such as masks never count).
fn main_input(graph: &Graph, id: NodeId) -> Option<Edge> {
    let n = graph.node(id)?;
    let count = if n.group().is_some() { n.input_len() } else { n.builtin_input_len() };
    (0..count).find_map(|port| graph.input_edges(id, port).next().copied())
}

fn find_root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Lifts `ids` out of their chains. For each connected run of the given boxes the wire into the run's
/// main (first connected image) input is joined to every wire that leaves the run's last box(es)
/// from their first output; all other wires between the run and the rest of the graph (masks,
/// control inputs, extra outputs) are just removed. Wires inside a run stay. Returns the number of
/// bridges made; a bridge the graph refuses is skipped. On `Err` the graph is unchanged.
pub fn extract(graph: &mut Graph, ids: &[NodeId]) -> Result<usize, String> {
    let backup = graph.clone();
    let result = extract_inner(graph, ids);
    if result.is_err() {
        *graph = backup;
    }
    result
}

fn extract_inner(graph: &mut Graph, ids: &[NodeId]) -> Result<usize, String> {
    let mut sel: Vec<NodeId> = Vec::new();
    for id in ids {
        if graph.node(*id).is_some() && !sel.contains(id) {
            sel.push(*id);
        }
    }
    if sel.is_empty() {
        return Err("Select the nodes to take out first".to_owned());
    }
    // Wires are stored between real nodes: a group stands for everything inside it.
    let mut owner: HashMap<NodeId, NodeId> = HashMap::new();
    for id in &sel {
        for d in graph.descendants(*id) {
            owner.insert(d, *id);
        }
    }
    for id in &sel {
        owner.insert(*id, *id);
    }
    let mut parent: Vec<usize> = (0..sel.len()).collect();
    for e in graph.edges().to_vec() {
        if let (Some(a), Some(b)) = (owner.get(&e.from), owner.get(&e.to)) {
            let a = sel.iter().position(|s| s == a).unwrap_or(0);
            let b = sel.iter().position(|s| s == b).unwrap_or(0);
            let (ra, rb) = (find_root(&mut parent, a), find_root(&mut parent, b));
            parent[ra] = rb;
        }
    }
    let mut runs: BTreeMap<usize, Vec<NodeId>> = BTreeMap::new();
    for (i, id) in sel.iter().enumerate() {
        let r = find_root(&mut parent, i);
        runs.entry(r).or_default().push(*id);
    }
    let mut bridges = 0;
    for run in runs.values() {
        let in_run = |n: NodeId| owner.get(&n).is_some_and(|o| run.contains(o));
        let upstream = run.iter().filter_map(|id| main_input(graph, *id)).find(|e| !in_run(e.from)).map(|e| (e.from, e.from_port));
        let edges = graph.edges().to_vec();
        // The last boxes of the run: no wire leaves them into another box of the run.
        let tails: Vec<NodeId> = run
            .iter()
            .copied()
            .filter(|m| !edges.iter().any(|e| owner.get(&e.from) == Some(m) && in_run(e.to) && owner.get(&e.to) != Some(m)))
            .collect();
        let mains: Vec<(NodeId, usize)> = tails.iter().map(|t| graph.resolve_output(*t, 0)).collect();
        let consumers: Vec<Edge> = edges.iter().filter(|e| in_run(e.from) && !in_run(e.to) && mains.contains(&(e.from, e.from_port))).copied().collect();
        for e in edges.iter().filter(|e| in_run(e.from) != in_run(e.to)) {
            graph.disconnect_edge(*e);
        }
        if let Some((from, from_port)) = upstream {
            for e in consumers {
                if graph.connect_ports(from, from_port, e.to, e.to_port).is_ok() {
                    bridges += 1;
                }
            }
        }
    }
    Ok(bridges)
}

/// Deletes `ids` and closes the chain behind each run of them (see [`extract`]). On `Err` the graph
/// is unchanged.
pub fn delete_keep_chain(graph: &mut Graph, ids: &[NodeId]) -> Result<(), String> {
    let backup = graph.clone();
    let result = extract(graph, ids).map(|_| {
        for id in ids {
            if graph.node(*id).is_some() {
                graph.remove_node(*id);
            }
        }
    });
    if result.is_err() {
        *graph = backup;
    }
    result
}

/// Adds a node of `kind` at `pos` (inside group `level`) and wires it: spliced into `splice`, or
/// connected to the dragged `conn` through the first port of the matching type. Rolls the graph
/// back on any error.
pub fn add_linked(graph: &mut Graph, kind: NodeKind, pos: P, level: Option<NodeId>, conn: Option<Conn>, splice: Option<Edge>) -> Result<NodeId, String> {
    let backup = graph.clone();
    let result = add_linked_inner(graph, kind, pos, level, conn, splice);
    if result.is_err() {
        *graph = backup;
    }
    result
}

fn add_linked_inner(graph: &mut Graph, kind: NodeKind, pos: P, level: Option<NodeId>, conn: Option<Conn>, splice: Option<Edge>) -> Result<NodeId, String> {
    let splice_at = match splice {
        Some(e) => Some((e, splice_ports(graph, e, kind, level).ok_or("This node does not fit into the wire")?)),
        None => None,
    };
    let conn_at = match (splice_at, conn) {
        (None, Some(c)) => Some((c, compatible_port(graph, c, kind).ok_or("No compatible port on this node")?)),
        _ => None,
    };
    let id = graph.add_node(kind, pos);
    if let Some(open) = level {
        graph.adopt(open, &[id]).map_err(|e| e.to_string())?;
    }
    if let Some((edge, (input, output))) = splice_at {
        graph.splice_edge(edge, id, input, output).map_err(|e| format!("Cannot insert: {e}"))?;
    } else if let Some((c, port)) = conn_at {
        let done = match c {
            Conn::FromOutput { node, port: from_port } => graph.connect_ports(node, from_port, id, port),
            Conn::FromInput { node, port: to_port } => graph.connect_ports(id, port, node, to_port),
        };
        done.map_err(|e| format!("Cannot connect: {e}"))?;
    }
    Ok(id)
}

/// Connect an inserted group using its actual exposed ports. On failure keep it unconnected.
pub fn link_group(graph: &mut Graph, id: NodeId, conn: Option<Conn>, splice: Option<Edge>) -> bool {
    if conn.is_none() && splice.is_none() { return true; }
    let Some(node) = graph.node(id) else { return false };
    let (inputs, outputs) = (node.input_len(), node.output_len());
    let backup = graph.clone();
    if let Some(edge) = splice {
        for input in 0..inputs {
            for output in 0..outputs {
                if graph.splice_edge(edge, id, input, output).is_ok() { return true; }
                *graph = backup.clone();
            }
        }
    } else if let Some(c) = conn {
        let count = match c { Conn::FromOutput { .. } => inputs, Conn::FromInput { .. } => outputs };
        for port in 0..count {
            let result = match c {
                Conn::FromOutput { node, port: from } => graph.connect_ports(node, from, id, port),
                Conn::FromInput { node, port: to } => graph.connect_ports(id, port, node, to),
            };
            if result.is_ok() { return true; }
            *graph = backup.clone();
        }
    }
    false
}

/// Inserts the built-in Develop group at `pos` (adopted into group `level`); rolls the graph back
/// on any error.
pub fn add_develop_group(graph: &mut Graph, pos: P, level: Option<NodeId>) -> Result<NodeId, String> {
    add_preset_group(graph, rawgraph_core::graph::develop_preset(), pos, level)
}

/// Inserts the built-in Grain group (see `grain_preset`) like [`add_develop_group`].
pub fn add_grain_group(graph: &mut Graph, pos: P, level: Option<NodeId>) -> Result<NodeId, String> {
    add_preset_group(graph, rawgraph_core::graph::grain_preset(), pos, level)
}

/// Inserts the built-in Vignette group (see `vignette_preset`) like [`add_develop_group`].
pub fn add_vignette_group(graph: &mut Graph, pos: P, level: Option<NodeId>) -> Result<NodeId, String> {
    add_preset_group(graph, rawgraph_core::graph::vignette_preset(), pos, level)
}

/// Inserts the built-in Liquify group (see `liquify_preset`) like [`add_develop_group`].
pub fn add_liquify_group(graph: &mut Graph, pos: P, level: Option<NodeId>) -> Result<NodeId, String> {
    add_preset_group(graph, rawgraph_core::graph::liquify_preset(), pos, level)
}

fn add_preset_group<E: std::fmt::Display>(graph: &mut Graph, preset: Result<rawgraph_core::graph::MacroFile, E>, pos: P, level: Option<NodeId>) -> Result<NodeId, String> {
    let backup = graph.clone();
    let result = preset.map_err(|e| e.to_string()).and_then(|preset| {
        let id = graph.insert_macro(&preset, pos).map_err(|e| e.to_string())?;
        if let Some(open) = level {
            graph.adopt(open, &[id]).map_err(|e| e.to_string())?;
        }
        Ok(id)
    });
    if result.is_err() {
        *graph = backup;
    }
    result
}

/// Add Input: exposes `parameter` of `id` as an intensity-map input (an Images port on its parameter
/// row). Returns the new port. Only the parameters of `Graph::supported_parameter_inputs` qualify.
pub fn expose_input(graph: &mut Graph, id: NodeId, parameter: &str) -> Result<usize, String> {
    graph.expose_parameter(id, parameter, rawgraph_core::PortType::Images).map_err(|e| format!("Cannot add input: {e}"))
}

/// Add Output: a channel alias (`Luma`, `R`, `G`, `B`, `A`) of the node's Images output. Returns the new port.
pub fn expose_channel(graph: &mut Graph, id: NodeId, label: &str) -> Result<usize, String> {
    let node = graph.node(id).ok_or("Node not found")?;
    if !crate::graph_view::OUTPUT_ALIASES.contains(&label) {
        return Err(format!("Cannot add output: unknown channel {label}"));
    }
    if node.exposed_outputs().iter().flatten().any(|o| o.label == label) {
        return Err(format!("Cannot add output: {label} is already there"));
    }
    let source = crate::graph_view::alias_source(node.kind).ok_or("Cannot add output: this node has no image output")?;
    graph.expose_output(id, source, label).map_err(|e| format!("Cannot add output: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::NodeKind;

    /// Source -> Exposure -> Contrast, wires a->b, b->c.
    fn chain() -> (Graph, [NodeId; 3]) {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [200.0, 0.0]);
        let c = g.add_node(NodeKind::Contrast, [400.0, 0.0]);
        g.connect(a, b, 0).unwrap();
        g.connect(b, c, 0).unwrap();
        (g, [a, b, c])
    }

    #[test]
    fn paste_remaps_internal_wires_and_drops_outer_ones() {
        let (mut g, [_, b, c]) = chain();
        let sub = copy(&g, &[b, c]).unwrap();
        let ids = paste(&mut g, &sub, Anchor::Offset(0), None).unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.iter().all(|i| ![b, c].contains(i)), "fresh ids");
        // Original 2 wires + one internal wire between the copies; none from the Source.
        assert_eq!(g.edges().len(), 3);
        let new_edge = g.edges().iter().find(|e| ids.contains(&e.from)).unwrap();
        assert!(ids.contains(&new_edge.to));
        assert_eq!(g.node(ids[0]).unwrap().pos, [200.0 + PASTE_STEP, PASTE_STEP]);
        assert_eq!(g.node(ids[0]).unwrap().kind, NodeKind::Exposure);
    }

    #[test]
    fn paste_at_a_point_puts_the_top_left_corner_there() {
        let (mut g, [_, b, c]) = chain();
        let sub = copy(&g, &[b, c]).unwrap();
        let ids = paste(&mut g, &sub, Anchor::At([1000.0, 500.0]), None).unwrap();
        let xs: Vec<f32> = ids.iter().map(|i| g.node(*i).unwrap().pos[0]).collect();
        let ys: Vec<f32> = ids.iter().map(|i| g.node(*i).unwrap().pos[1]).collect();
        assert_eq!(xs.iter().cloned().fold(f32::INFINITY, f32::min), 1000.0);
        assert_eq!(ys.iter().cloned().fold(f32::INFINITY, f32::min), 500.0);
        assert_eq!(xs.iter().cloned().fold(f32::MIN, f32::max), 1200.0, "relative layout kept");
    }

    #[test]
    fn copy_of_nothing_is_none() {
        let (g, _) = chain();
        assert!(copy(&g, &[]).is_none());
        assert!(copy(&g, &[NodeId(999)]).is_none());
    }

    #[test]
    fn paste_into_an_open_group_adopts_the_new_boxes() {
        let (mut g, [a, b, c]) = chain();
        let sub = copy(&g, &[c]).unwrap();
        let grp = group(&mut g, &[a, b]).unwrap();
        let ids = paste(&mut g, &sub, Anchor::Offset(0), Some(grp)).unwrap();
        assert_eq!(g.parent_of(ids[0]), Some(grp));
    }

    #[test]
    fn group_and_ungroup_round_trip_keeps_the_nodes_and_wires() {
        let (mut g, [a, b, c]) = chain();
        let before = g.edges().to_vec();
        let grp = group(&mut g, &[a, b]).unwrap();
        assert_eq!(g.children(None).len(), 2);
        assert_eq!(g.parent_of(a), Some(grp));
        let members = ungroup(&mut g, grp).unwrap();
        assert_eq!(members.len(), 2);
        assert_eq!(g.children(None).len(), 3);
        assert_eq!(g.edges(), &before[..]);
        assert!(g.node(c).is_some());
        assert!(group(&mut g, &[]).is_err());
        assert!(ungroup(&mut g, a).is_err(), "not a group");
    }

    #[test]
    fn insert_on_wire_splices_the_node_in() {
        let (mut g, [a, b, c]) = chain();
        let n = g.add_node(NodeKind::HueSaturation, [100.0, 0.0]);
        let edge = *g.edges().iter().find(|e| e.from == a && e.to == b).unwrap();
        insert_on_wire(&mut g, edge, n).unwrap();
        assert!(g.edges().iter().any(|e| e.from == a && e.to == n));
        assert!(g.edges().iter().any(|e| e.from == n && e.to == b));
        assert!(!g.edges().contains(&edge));
        assert!(g.edges().iter().any(|e| e.from == b && e.to == c));
        // Already wired: refused.
        let again = *g.edges().iter().find(|e| e.from == b && e.to == c).unwrap();
        assert!(insert_on_wire(&mut g, again, n).is_err());
    }

    fn wired(g: &Graph, from: NodeId, to: NodeId) -> bool {
        g.edges().iter().any(|e| e.from == from && e.to == to)
    }

    #[test]
    fn delete_keep_chain_bridges_the_neighbours() {
        let (mut g, [a, b, c]) = chain();
        delete_keep_chain(&mut g, &[b]).unwrap();
        assert!(g.node(b).is_none());
        assert_eq!(g.edges().len(), 1);
        assert!(wired(&g, a, c));
    }

    #[test]
    fn delete_keep_chain_of_a_run_bridges_around_the_whole_run() {
        let (mut g, [a, b, c]) = chain();
        let d = g.add_node(NodeKind::Clarity, [600.0, 0.0]);
        g.connect(c, d, 0).unwrap();
        delete_keep_chain(&mut g, &[b, c]).unwrap();
        assert_eq!(g.edges().len(), 1);
        assert!(wired(&g, a, d));
    }

    #[test]
    fn delete_keep_chain_keeps_every_consumer_of_a_fan_out() {
        let (mut g, [a, b, c]) = chain();
        let d = g.add_node(NodeKind::Clarity, [400.0, 100.0]);
        g.connect(b, d, 0).unwrap();
        delete_keep_chain(&mut g, &[b]).unwrap();
        assert_eq!(g.edges().len(), 2);
        assert!(wired(&g, a, c));
        assert!(wired(&g, a, d));
    }

    #[test]
    fn a_mask_input_is_disconnected_not_bridged() {
        let (mut g, [a, b, c]) = chain();
        let port = g.expose_parameter(b, "ev", rawgraph_core::PortType::Images).unwrap();
        let m = g.add_node(NodeKind::Generator, [0.0, 200.0]);
        g.connect(m, b, port).unwrap();
        delete_keep_chain(&mut g, &[b]).unwrap();
        assert_eq!(g.edges().len(), 1);
        assert!(wired(&g, a, c));
        assert!(!wired(&g, m, c));
    }

    #[test]
    fn deleting_a_source_leaves_its_consumer_without_input() {
        let (mut g, [a, b, c]) = chain();
        let bridges = extract(&mut g, &[a]).unwrap();
        assert_eq!(bridges, 0);
        assert!(g.input_edge(b, 0).is_none());
        assert!(wired(&g, b, c));
        delete_keep_chain(&mut g, &[a]).unwrap();
        assert!(g.node(a).is_none());
        assert!(g.input_edge(b, 0).is_none());
    }

    #[test]
    fn extract_keeps_the_node_unwired_and_closes_the_chain() {
        let (mut g, [a, b, c]) = chain();
        assert_eq!(extract(&mut g, &[b]).unwrap(), 1);
        assert!(g.node(b).is_some());
        assert!(!g.edges().iter().any(|e| e.from == b || e.to == b));
        assert!(wired(&g, a, c));
        assert!(extract(&mut g, &[]).is_err());
    }

    #[test]
    fn extract_then_insert_moves_a_node_between_chains() {
        let (mut g, [a, b, c]) = chain();
        let x = g.add_node(NodeKind::Source, [0.0, 300.0]);
        let y = g.add_node(NodeKind::Clarity, [400.0, 300.0]);
        g.connect(x, y, 0).unwrap();
        extract(&mut g, &[b]).unwrap();
        let edge = *g.edges().iter().find(|e| e.from == x && e.to == y).unwrap();
        insert_on_wire(&mut g, edge, b).unwrap();
        assert!(wired(&g, a, c));
        assert!(wired(&g, x, b));
        assert!(wired(&g, b, y));
    }

    #[test]
    fn delete_keep_chain_works_inside_a_group() {
        let (mut g, [a, b, c]) = chain();
        let d = g.add_node(NodeKind::Clarity, [600.0, 0.0]);
        g.connect(c, d, 0).unwrap();
        let grp = group(&mut g, &[b, c, d]).unwrap();
        delete_keep_chain(&mut g, &[c]).unwrap();
        assert!(g.node(c).is_none());
        assert_eq!(g.parent_of(d), Some(grp));
        assert!(wired(&g, b, d), "the chain inside the group is closed");
        assert!(wired(&g, a, b));
    }

    #[test]
    fn add_input_and_add_output_expose_ports_once() {
        let (mut g, [_, b, c]) = chain();
        let port = expose_input(&mut g, b, "ev").unwrap();
        assert_eq!(port, g.node(b).unwrap().builtin_input_len());
        assert!(expose_input(&mut g, b, "ev").is_err(), "already exposed");
        assert!(expose_input(&mut g, b, "ev_mode").is_err(), "not an intensity-map parameter");
        assert!(expose_input(&mut g, c, "amount").is_ok());
        let out = expose_channel(&mut g, b, "Luma").unwrap();
        assert_eq!(out, g.node(b).unwrap().kind.outputs().len());
        assert!(expose_channel(&mut g, b, "Luma").is_err(), "one alias per channel");
        assert!(expose_channel(&mut g, b, "Q").is_err());
        let exp = g.add_node(NodeKind::Export, [0.0, 400.0]);
        assert!(expose_channel(&mut g, exp, "R").is_err(), "no image output");
    }

    #[test]
    fn an_added_input_is_one_undo_step() {
        let (mut g, [_, b, _]) = chain();
        let mut hist = crate::history::History::new(&g);
        expose_input(&mut g, b, "ev").unwrap();
        assert!(hist.commit(&g));
        let back = hist.undo().unwrap();
        assert!(back.node(b).unwrap().exposed_inputs().iter().flatten().next().is_none());
    }

    fn x(g: &Graph, id: NodeId) -> f32 {
        g.node(id).unwrap().pos[0]
    }

    fn rect(g: &Graph, id: NodeId) -> Rect {
        Rect::of(g, id).unwrap()
    }

    /// src -> exp -> {a, b} -> c (a diamond), plus a free Colour node at (`insert_x`, 400) to insert.
    fn room_graph(insert_x: f32) -> (Graph, [NodeId; 6]) {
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
        (g, [src, exp, a, b, c, ins])
    }

    #[test]
    fn a_splice_into_a_tight_gap_shifts_the_downstream_chain_once() {
        let (mut g, [src, exp, a, b, c, ins]) = room_graph(230.0);
        let before = g.clone();
        let edge = *g.edges().iter().find(|e| e.from == src && e.to == exp).unwrap();
        insert_on_wire(&mut g, edge, ins).unwrap();
        assert!(make_room(&mut g, None, ins));
        let dx = 230.0 + crate::graph_view::NODE_W + ROOM_GAP - 300.0;
        for id in [exp, a, b, c] {
            assert_eq!(g.node(id).unwrap().pos, [before.node(id).unwrap().pos[0] + dx, before.node(id).unwrap().pos[1]], "{id:?} moved by dx once");
        }
        assert_eq!(g.node(src).unwrap().pos, [0.0, 0.0], "upstream stays");
        assert_eq!(g.node(ins).unwrap().pos, [230.0, 400.0], "the inserted node stays where it was dropped");
        assert_eq!(x(&g, c) - x(&g, exp), 600.0, "the chain keeps its spacing");
    }

    #[test]
    fn a_splice_with_enough_room_moves_nothing() {
        let (mut g, [src, exp, .., ins]) = room_graph(40.0);
        let edge = *g.edges().iter().find(|e| e.from == src && e.to == exp).unwrap();
        insert_on_wire(&mut g, edge, ins).unwrap();
        let spliced = g.clone();
        assert!(!make_room(&mut g, None, ins));
        assert!(g == spliced);
    }

    #[test]
    fn an_unrelated_node_is_pushed_only_when_a_moved_node_would_cover_it() {
        let (mut g, [src, exp, .., ins]) = room_graph(230.0);
        let far = g.add_node(NodeKind::Source, [300.0, 900.0]);
        let blocker = g.add_node(NodeKind::Source, [500.0, 0.0]);
        let edge = *g.edges().iter().find(|e| e.from == src && e.to == exp).unwrap();
        insert_on_wire(&mut g, edge, ins).unwrap();
        make_room(&mut g, None, ins);
        assert_eq!(g.node(far).unwrap().pos, [300.0, 900.0], "far away: untouched");
        assert_ne!(g.node(blocker).unwrap().pos, [500.0, 0.0], "in the way: pushed");
        assert!(!rect(&g, exp).overlaps(&rect(&g, blocker)));
        let boxes = g.children(None);
        for (i, p) in boxes.iter().enumerate() {
            for q in &boxes[i + 1..] {
                assert!(!rect(&g, *p).overlaps(&rect(&g, *q)), "{p:?} and {q:?} overlap");
            }
        }
    }

    #[test]
    fn a_node_dropped_on_its_feeder_moves_clear_of_it_and_pushes_the_rest() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [250.0, 0.0]);
        let out = g.add_node(NodeKind::Export, [500.0, 0.0]);
        g.connect(src, exp, 0).unwrap();
        g.connect(exp, out, 0).unwrap();
        let ins = g.add_node(NodeKind::Contrast, [125.0, 0.0]);
        let edge = *g.edges().iter().find(|e| e.from == src).unwrap();
        insert_on_wire(&mut g, edge, ins).unwrap();
        make_room(&mut g, None, ins);
        let w = crate::graph_view::NODE_W;
        assert!(x(&g, ins) >= w + ROOM_GAP, "clear of the Source");
        assert!(x(&g, exp) >= x(&g, ins) + w + ROOM_GAP, "room after the inserted node");
        assert_eq!(x(&g, out) - x(&g, exp), 250.0, "the chain keeps its spacing");
        assert_eq!(g.node(src).unwrap().pos, [0.0, 0.0]);
    }

    #[test]
    fn make_room_works_inside_an_open_group() {
        let (mut g, [a, b, c]) = chain();
        let grp = group(&mut g, &[a, b, c]).unwrap();
        let ins = g.add_node(NodeKind::Clarity, [250.0, 300.0]);
        g.adopt(grp, &[ins]).unwrap();
        let edge = *g.edges().iter().find(|e| e.from == b && e.to == c).unwrap();
        insert_on_wire(&mut g, edge, ins).unwrap();
        assert!(make_room(&mut g, Some(grp), ins));
        assert_eq!(x(&g, c), 250.0 + crate::graph_view::NODE_W + ROOM_GAP);
        assert_eq!(x(&g, a), 0.0);
    }

    #[test]
    fn append_after_inserts_between_the_node_and_its_consumers_and_makes_room() {
        let (mut g, [a, b, c]) = chain();
        let d = g.add_node(NodeKind::Clarity, [400.0, 200.0]);
        g.connect(b, d, 0).unwrap();
        let e = g.add_node(NodeKind::Sharpen, [600.0, 0.0]);
        g.connect(c, e, 0).unwrap();
        let mut hist = crate::history::History::new(&g);
        let n = append_after(&mut g, NodeKind::HueSaturation, b, 0, None).unwrap();
        assert!(wired(&g, b, n));
        assert!(wired(&g, n, c) && wired(&g, n, d), "every consumer of the output now hangs off the new node");
        assert!(!wired(&g, b, c) && !wired(&g, b, d));
        assert!(wired(&g, a, b));
        let w = crate::graph_view::NODE_W;
        assert_eq!(x(&g, n), 200.0 + w + ROOM_GAP, "right of the selected node");
        assert!(x(&g, c) >= x(&g, n) + w + ROOM_GAP && x(&g, d) >= x(&g, n) + w + ROOM_GAP, "consumers pushed right");
        assert_eq!(x(&g, e) - x(&g, c), 200.0, "the chain keeps its spacing");
        assert_eq!(x(&g, a), 0.0);
        assert!(hist.commit(&g));
        assert_eq!(hist.undo_len(), 1, "insert, wires and moves are one step");
        let back = hist.undo().unwrap();
        assert!(back.node(n).is_none() && back.edges().iter().any(|ed| ed.from == b && ed.to == c));
        assert_eq!(back.node(c).unwrap().pos, [400.0, 0.0]);
    }

    #[test]
    fn append_after_a_node_without_consumers_just_connects() {
        let (mut g, [_, _, c]) = chain();
        let n = append_after(&mut g, NodeKind::Export, c, 0, None).unwrap();
        assert!(wired(&g, c, n));
        assert_eq!(g.edges().len(), 3);
        // A kind without a matching input is refused and changes nothing.
        let before = g.clone();
        assert!(append_after(&mut g, NodeKind::Source, c, 0, None).is_err());
        assert!(g == before);
    }

    #[test]
    fn append_after_a_sink_keeps_the_consumers_when_the_new_node_has_no_output() {
        let (mut g, [_, b, c]) = chain();
        // Export has no output: it hangs off b next to c instead of replacing it.
        let n = append_after(&mut g, NodeKind::Export, b, 0, None).unwrap();
        assert!(wired(&g, b, n) && wired(&g, b, c));
    }

    #[test]
    fn the_append_port_is_the_last_used_output_else_the_first_image_output() {
        let mut g = Graph::new();
        let s = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let split = g.add_node(NodeKind::MetadataSplit, [300.0, 0.0]);
        let export = g.add_node(NodeKind::Export, [600.0, 0.0]);
        g.connect(s, split, 0).unwrap();
        assert_eq!(append_port(&g, split, None), Some(0));
        assert_eq!(append_port(&g, split, Some((split, 2))), Some(2));
        assert_eq!(append_port(&g, split, Some((s, 0))), Some(0), "another node's port does not count");
        assert_eq!(append_port(&g, export, None), None, "Export has no output");
    }

    fn centre(g: &Graph, id: NodeId) -> P {
        let r = rect(g, id);
        [(r.min[0] + r.max[0]) / 2.0, (r.min[1] + r.max[1]) / 2.0]
    }

    #[test]
    fn align_puts_the_boxes_on_the_centre_line_of_the_primary_box() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 10.0]);
        let b = g.add_node(NodeKind::MetadataSplit, [300.0, 200.0]);
        let c = g.add_node(NodeKind::Exposure, [600.0, -80.0]);
        let ids = [a, b, c];
        let mut h = g.clone();
        assert_eq!(arrange(&mut h, &ids, Some(c), Arrange::AlignH), Ok(2));
        for id in ids {
            assert!((centre(&h, id)[1] - centre(&g, c)[1]).abs() <= 0.5, "{id:?} on the primary's centre line");
            assert_eq!(h.node(id).unwrap().pos[0], g.node(id).unwrap().pos[0], "x stays");
        }
        let mut v = g.clone();
        arrange(&mut v, &ids, None, Arrange::AlignV).unwrap();
        for id in ids {
            assert_eq!(v.node(id).unwrap().pos, [0.0, g.node(id).unwrap().pos[1]], "the first box is the anchor without a primary");
        }
        // Again: nothing moves.
        assert_eq!(arrange(&mut v, &ids, None, Arrange::AlignV), Ok(0));
        let before = g.clone();
        assert!(arrange(&mut g, &[a], Some(a), Arrange::AlignH).is_err(), "one box is not enough");
        assert!(g == before);
    }

    #[test]
    fn distribute_spaces_the_centres_evenly_and_keeps_the_outer_boxes() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [700.0, 50.0]);
        let c = g.add_node(NodeKind::Exposure, [100.0, 100.0]);
        let d = g.add_node(NodeKind::Exposure, [900.0, 0.0]);
        let mut h = g.clone();
        arrange(&mut h, &[a, b, c, d], None, Arrange::DistributeH).unwrap();
        let xs: Vec<f32> = [a, c, b, d].iter().map(|id| x(&h, *id)).collect();
        assert_eq!(xs, vec![0.0, 300.0, 600.0, 900.0], "left-to-right order kept, outer two stay");
        assert_eq!(h.node(b).unwrap().pos[1], 50.0, "y stays");
        assert!(arrange(&mut h, &[a, b], None, Arrange::DistributeV).is_err(), "needs three");
        let mut v = g.clone();
        arrange(&mut v, &[a, b, c], None, Arrange::DistributeV).unwrap();
        assert_eq!([a, b, c].map(|id| v.node(id).unwrap().pos[1]), [0.0, 50.0, 100.0]);
    }

    #[test]
    fn an_arrangement_is_one_undo_step() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [300.0, 90.0]);
        let mut hist = crate::history::History::new(&g);
        arrange(&mut g, &[a, b], Some(a), Arrange::AlignH).unwrap();
        assert!(hist.commit(&g));
        assert_eq!(hist.undo().unwrap().node(b).unwrap().pos, [300.0, 90.0]);
    }
}
