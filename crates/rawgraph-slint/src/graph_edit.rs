//! Pure graph edits of the canvas that go beyond one `Graph` call: copy/paste with remapping,
//! grouping, drop-on-wire insertion. Each returns `Err(reason)` and leaves the graph unchanged.

use std::collections::{BTreeMap, HashMap};

use rawgraph_core::{Edge, Graph, NodeId, NodeKind, Subgraph};

use crate::graph_view::{compatible_port, splice_ports, Conn, P, PASTE_STEP};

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
}
