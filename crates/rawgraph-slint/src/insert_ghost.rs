//! The ghost of the add-node prompt: while the prompt is open, a translucent box with a dashed outline
//! shows where the highlighted entry would be placed, ghost wires show what it would be connected to,
//! and dashed outlines show where the nodes it pushes aside would move. Worked out by running the real
//! insert (`graph_edit::insert_kind` and friends) on a copy of the graph, so the preview and the result
//! cannot disagree. Pure: the project's graph is never changed. Graph units; `graph_view` converts.

use rawgraph_core::{Graph, NodeId};

use crate::graph_edit::{self, Place};
use crate::graph_view::{box_size, node_size, Choice, Ep, Geometry, P, Preset};

/// What the canvas draws for the open add-node prompt (graph units).
#[derive(Clone, Debug, PartialEq)]
pub struct InsertGhost {
    /// Top-left corner and size of the ghost box.
    pub pos: P,
    pub size: P,
    /// The highlighted entry's name.
    pub label: String,
    /// Bezier curves of the wires the new node would get.
    pub wires: Vec<[P; 4]>,
    /// (new top-left corner, size) of every node that would move to make room.
    pub moved: Vec<(P, P)>,
}

/// Builds the ghost of `choice` for `place` (inside group `level`); `None` when it cannot be inserted
/// there. Custom nodes and recipes (files on disk) show a plain card at the place without wires.
pub fn insert_ghost(graph: &Graph, level: Option<NodeId>, place: Place, choice: &Choice) -> Option<InsertGhost> {
    let mut trial = graph.clone();
    let id = match choice {
        Choice::Kind(kind) => graph_edit::insert_kind(&mut trial, *kind, place, level).ok(),
        Choice::DevelopGroup => insert_group(&mut trial, place, level, graph_edit::add_develop_group),
        Choice::Preset(Preset::Grain) => insert_group(&mut trial, place, level, graph_edit::add_grain_group),
        Choice::Preset(Preset::Vignette) => insert_group(&mut trial, place, level, graph_edit::add_vignette_group),
        Choice::Preset(Preset::Liquify) => insert_group(&mut trial, place, level, graph_edit::add_liquify_group),
        Choice::Custom { .. } | Choice::Recipe { .. } => None,
    };
    let label = choice.label();
    let Some(id) = id else {
        return match choice {
            Choice::Custom { .. } | Choice::Recipe { .. } => Some(InsertGhost { pos: place.pos(graph), size: node_size(1, 1, false), label, wires: Vec::new(), moved: Vec::new() }),
            _ => None,
        };
    };
    let pos = trial.node(id)?.pos;
    let geo = Geometry::from_graph_at(&trial, level, &[], rawgraph_core::ImageId(0));
    let touches = |e: &Ep| matches!(e, Ep::Node(n, _) if *n == id);
    let wires = (0..geo.wires.len()).filter(|i| touches(&geo.wires[*i].from) || touches(&geo.wires[*i].to)).filter_map(|i| geo.wire_curve(i)).collect();
    let moved = graph
        .children(level)
        .into_iter()
        .filter_map(|n| {
            let (before, after) = (graph.node(n)?.pos, trial.node(n)?.pos);
            (before != after).then(|| (after, box_size(&trial, n)))
        })
        .collect();
    Some(InsertGhost { pos, size: box_size(&trial, id), label, wires, moved })
}

/// Adds a built-in group to a graph at a position and level (`graph_edit::add_develop_group` and friends).
type AddGroup = fn(&mut Graph, P, Option<NodeId>) -> Result<NodeId, String>;

fn insert_group(graph: &mut Graph, place: Place, level: Option<NodeId>, add: AddGroup) -> Option<NodeId> {
    let pos = place.pos(graph);
    let id = add(graph, pos, level).ok()?;
    if graph_edit::link_group(graph, id, place.conn(), place.splice()) {
        place.finish(graph, level, id).ok()?;
    }
    Some(id)
}

/// Dashed outline of the rectangle `x, y, w, h` (screen px) as SVG path data: dashes of `on` px every `period` px.
pub fn dashed_rect(x: f32, y: f32, w: f32, h: f32, on: f32, period: f32) -> String {
    let mut out = String::new();
    if w <= 0.0 || h <= 0.0 || on <= 0.0 || period <= on {
        return out;
    }
    let sides = [([x, y], [1.0, 0.0], w), ([x + w, y], [0.0, 1.0], h), ([x + w, y + h], [-1.0, 0.0], w), ([x, y + h], [0.0, -1.0], h)];
    for (start, dir, len) in sides {
        let mut s = 0.0;
        while s < len {
            let e = (s + on).min(len);
            out.push_str(&format!("M {:.1} {:.1} L {:.1} {:.1} ", start[0] + dir[0] * s, start[1] + dir[1] * s, start[0] + dir[0] * e, start[1] + dir[1] * e));
            s += period;
        }
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph_view::{splice_drop_pos, NODE_W};
    use rawgraph_core::NodeKind;

    /// Source (0,0) -> Exposure (250,0) -> Export (500,0).
    fn chain() -> (Graph, [NodeId; 3]) {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [250.0, 0.0]);
        let c = g.add_node(NodeKind::Export, [500.0, 0.0]);
        g.connect(a, b, 0).unwrap();
        g.connect(b, c, 0).unwrap();
        (g, [a, b, c])
    }

    #[test]
    fn the_ghost_of_an_append_sits_where_the_node_will_go_and_shows_the_pushed_nodes() {
        let (g, [_, b, c]) = chain();
        let before = g.clone();
        let place = Place::After { node: b, port: 0 };
        let ghost = insert_ghost(&g, None, place, &Choice::Kind(NodeKind::Contrast)).unwrap();
        assert!(g == before, "the ghost never edits the graph");
        let mut real = g.clone();
        let id = graph_edit::insert_kind(&mut real, NodeKind::Contrast, place, None).unwrap();
        assert_eq!(ghost.pos, real.node(id).unwrap().pos, "the ghost is where the node lands");
        assert_eq!(ghost.label, "Contrast");
        assert_eq!(ghost.wires.len(), 2, "from the selected node and on to its old consumer");
        assert_eq!(ghost.moved, vec![(real.node(c).unwrap().pos, box_size(&real, c))], "the Export moves aside");
    }

    #[test]
    fn a_plain_add_has_no_wires_and_moves_nothing() {
        let (g, _) = chain();
        let ghost = insert_ghost(&g, None, Place::At([100.0, 400.0]), &Choice::Kind(NodeKind::Blur)).unwrap();
        assert_eq!(ghost.pos, [100.0, 400.0]);
        assert!(ghost.wires.is_empty() && ghost.moved.is_empty());
        assert_eq!(ghost.size[0], NODE_W);
    }

    #[test]
    fn a_splice_ghost_shows_both_wires() {
        let (g, [a, b, _]) = chain();
        let edge = *g.edges().iter().find(|e| e.from == a && e.to == b).unwrap();
        let mid = [223.0, 37.0];
        let ghost = insert_ghost(&g, None, Place::Splice { mid, edge }, &Choice::Kind(NodeKind::HueSaturation)).unwrap();
        assert_eq!(ghost.wires.len(), 2);
        assert!(ghost.pos[0] >= splice_drop_pos(mid)[0].round(), "made room: never left of where it was asked");
        assert!(!ghost.moved.is_empty(), "the tight chain is pushed right");
        // A kind that does not fit into the wire has no ghost.
        assert!(insert_ghost(&g, None, Place::Splice { mid, edge }, &Choice::Kind(NodeKind::Source)).is_none());
    }

    #[test]
    fn group_and_saved_entries_get_a_ghost_too() {
        let (g, [_, b, _]) = chain();
        let develop = insert_ghost(&g, None, Place::After { node: b, port: 0 }, &Choice::DevelopGroup).unwrap();
        assert!(!develop.wires.is_empty());
        let recipe = insert_ghost(&g, None, Place::At([10.0, 20.0]), &Choice::Recipe { stem: "Film".into() }).unwrap();
        assert_eq!((recipe.pos, recipe.label.as_str()), ([10.0, 20.0], "Film"));
    }

    #[test]
    fn dashed_rect_outlines_every_side() {
        let d = dashed_rect(0.0, 0.0, 32.0, 16.0, 4.0, 8.0);
        assert_eq!(d.matches('M').count(), 4 + 2 + 4 + 2);
        assert!(d.starts_with("M 0.0 0.0 L 4.0 0.0"));
        assert!(dashed_rect(0.0, 0.0, 0.0, 10.0, 4.0, 8.0).is_empty());
    }
}
