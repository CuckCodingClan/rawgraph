//! Folder drop from the OS onto the node graph (port of the egui `folder_target` / ghost): where a
//! dropped Source would connect, the ghost card under the cursor and the preview wire. The logic
//! is plain data (unit tested); only `push` / `show` / `clear` touch Slint. The ghost only READS
//! the graph and never touches the project.

use std::cell::RefCell;
use std::rc::Weak;

use rawgraph_core::{Graph, NodeId, NodeKind, PortType};
use slint::ComponentHandle;

use crate::graph_view::{curve, node_size, port_pos, svg, View, LABEL_FONT, MIN_FONT, P, TITLE_H};
use crate::{Ctx, GraphState, MainWindow};

/// Reach of the drop autoconnect in graph units (about 0.6 of a card width), measured from the
/// ghost's output port. Graph units scale with the zoom like the cards do, so the reach is the same
/// fraction of a card at every zoom.
pub const DROP_SNAP_UNITS: f32 = 120.0;

fn dist(a: P, b: P) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// The free (or multi-wire) Images input of a box of group level `level` nearest to the output of a
/// Source card whose top-left corner is `ghost_pos` (graph units), within the reach at `zoom`.
pub fn drop_target(graph: &Graph, level: Option<NodeId>, ghost_pos: P, zoom: f32) -> Option<(NodeId, usize)> {
    let zoom = if !zoom.is_finite() || zoom <= 0.0 { 1.0 } else { zoom };
    let source = port_pos(ghost_pos, true, 0);
    let reach = DROP_SNAP_UNITS * zoom;
    graph
        .children(level)
        .into_iter()
        .filter_map(|id| graph.node(id))
        .flat_map(|node| {
            (0..node.input_len())
                .filter(move |&port| {
                    node.input_type(port) == Some(PortType::Images) && (graph.input_edge(node.id, port).is_none() || graph.input_accepts_multiple(node.id, port))
                })
                .map(move |port| ((node.id, port), dist(source, port_pos(node.pos, false, port)) * zoom))
        })
        .filter(|(_, d)| *d <= reach)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(target, _)| target)
}

/// Connects output 0 of the new Source `source` to the input `drop_target` finds at its position.
/// Returns the input it was wired to; `Ok(None)` (graph untouched) when nothing is in reach.
pub fn autoconnect_dropped(graph: &mut Graph, level: Option<NodeId>, source: NodeId) -> Result<Option<(NodeId, usize)>, String> {
    let pos = graph.node(source).ok_or("Unknown node")?.pos;
    let Some((node, port)) = drop_target(graph, level, pos, 1.0) else { return Ok(None) };
    graph.connect_ports(source, 0, node, port).map_err(|e| format!("Cannot connect: {e}"))?;
    Ok(Some((node, port)))
}

/// The ghost as the canvas draws it (canvas-local px, already scaled by the zoom).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ghost {
    pub visible: bool,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub title_h: f32,
    pub font: f32,
    /// SVG path of the preview wire to the input it would connect to; empty: no target.
    pub wire: String,
}

/// The ghost for a cursor at canvas-local `cursor` (`None`: hidden). Reads the graph only.
pub fn ghost(graph: &Graph, level: Option<NodeId>, view: &View, cursor: Option<P>) -> Ghost {
    let Some(cursor) = cursor else { return Ghost::default() };
    let z = view.zoom;
    let at = view.to_graph(cursor);
    let size = node_size(NodeKind::Source.inputs().len(), NodeKind::Source.outputs().len(), true);
    let mut out = Ghost {
        visible: true,
        x: cursor[0],
        y: cursor[1],
        w: size[0] * z,
        h: size[1] * z,
        title_h: TITLE_H * z,
        font: (LABEL_FONT * z).max(MIN_FONT),
        wire: String::new(),
    };
    let target = drop_target(graph, level, at, z).and_then(|(id, port)| graph.node(id).map(|n| (n.pos, port)));
    if let Some((pos, port)) = target {
        let c = curve(port_pos(at, true, 0), port_pos(pos, false, port));
        out.wire = svg(&c.map(|q| view.to_screen(q)));
    }
    out
}

/// Copies `g` into the canvas properties (`GraphState.ghost-*`).
pub fn push(ui: &MainWindow, g: &Ghost) {
    let gs = ui.global::<GraphState>();
    gs.set_ghost_visible(g.visible);
    gs.set_ghost_x(g.x);
    gs.set_ghost_y(g.y);
    gs.set_ghost_w(g.w);
    gs.set_ghost_h(g.h);
    gs.set_ghost_title_h(g.title_h);
    gs.set_ghost_font(g.font);
    gs.set_ghost_wire(g.wire.as_str().into());
}

/// Shows the ghost for the canvas-local `cursor` (`None`, or no project: hides it). Read-only for
/// the app: no dirty flag, no undo entry. Skipped when the context is busy (the next tick retries).
pub fn show(ui: &MainWindow, ctx: &Weak<RefCell<Ctx>>, cursor: Option<P>) {
    let Some(rc) = ctx.upgrade() else { return };
    let Ok(c) = rc.try_borrow() else { return };
    let g = c.app.graph().map(|g| ghost(g, c.graph.nav.level(), &c.graph.inter.view, cursor)).unwrap_or_default();
    drop(c);
    push(ui, &g);
}

/// Hides the ghost and its wire.
pub fn clear(ui: &MainWindow) {
    push(ui, &Ghost::default());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph_view::{BODY_GAP, NODE_W, ROW_H};
    use crate::history::History;

    const ONE: f32 = 1.0;

    /// Ghost position whose output port is `gap` graph units left of the first input port of a box at `box_pos`.
    fn ghost_left_of(box_pos: P, gap: f32) -> P {
        [box_pos[0] - NODE_W - gap, box_pos[1]]
    }

    #[test]
    fn a_free_input_in_reach_is_the_target() {
        let mut g = Graph::new();
        let e = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        assert_eq!(drop_target(&g, None, ghost_left_of([300.0, 0.0], 20.0), ONE), Some((e, 0)));
        assert_eq!(drop_target(&g, None, ghost_left_of([300.0, 0.0], 110.0), ONE), Some((e, 0)));
    }

    #[test]
    fn out_of_reach_is_none() {
        let mut g = Graph::new();
        g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        assert_eq!(drop_target(&g, None, ghost_left_of([300.0, 0.0], 200.0), ONE), None);
        assert_eq!(drop_target(&Graph::new(), None, [0.0, 0.0], ONE), None);
    }

    #[test]
    fn reach_is_the_same_in_graph_units_at_every_zoom() {
        let mut g = Graph::new();
        let e = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        for zoom in [0.4, 0.85, 1.0, 2.5] {
            assert_eq!(drop_target(&g, None, ghost_left_of([300.0, 0.0], 110.0), zoom), Some((e, 0)), "zoom {zoom}");
            assert_eq!(drop_target(&g, None, ghost_left_of([300.0, 0.0], 130.0), zoom), None, "zoom {zoom}");
        }
    }

    #[test]
    fn an_occupied_single_input_is_skipped() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let m = g.add_node(NodeKind::Merge, [300.0, 0.0]);
        g.connect(a, m, 0).unwrap();
        assert!(!g.input_accepts_multiple(m, 0), "Merge inputs hold one wire");
        // Aligned with input A (occupied): the free input B right below it wins.
        assert_eq!(drop_target(&g, None, ghost_left_of([300.0, 0.0], 10.0), ONE), Some((m, 1)));
        // Only occupied inputs left: nothing.
        let b = g.add_node(NodeKind::Source, [0.0, 400.0]);
        for port in 1..4 {
            g.connect(b, m, port).unwrap();
        }
        assert_eq!(drop_target(&g, None, ghost_left_of([300.0, 0.0], 10.0), ONE), None);
    }

    #[test]
    fn an_input_that_takes_several_wires_stays_a_target() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let e = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        g.connect(a, e, 0).unwrap();
        assert!(g.input_accepts_multiple(e, 0));
        assert_eq!(drop_target(&g, None, ghost_left_of([300.0, 0.0], 10.0), ONE), Some((e, 0)));
    }

    #[test]
    fn the_nearest_input_wins() {
        let mut g = Graph::new();
        let far = g.add_node(NodeKind::Exposure, [300.0, 60.0]);
        let near = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        assert_eq!(drop_target(&g, None, ghost_left_of([300.0, 0.0], 10.0), ONE), Some((near, 0)));
        assert_eq!(drop_target(&g, None, ghost_left_of([300.0, 60.0], 10.0), ONE), Some((far, 0)));
    }

    #[test]
    fn only_boxes_of_the_current_level_count() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [200.0, 0.0]);
        let c = g.add_node(NodeKind::Contrast, [400.0, 0.0]);
        g.connect(a, b, 0).unwrap();
        g.connect(b, c, 0).unwrap();
        let grp = crate::graph_edit::group(&mut g, &[a, b]).unwrap();
        let near_c = ghost_left_of([400.0, 0.0], 10.0);
        assert_eq!(drop_target(&g, None, near_c, ONE), Some((c, 0)), "top level sees c");
        assert_eq!(drop_target(&g, Some(grp), near_c, ONE), None, "inside the group c is not a candidate");
    }

    #[test]
    fn the_ghost_follows_the_cursor_scaled_by_the_zoom_with_a_wire_to_the_target() {
        let mut g = Graph::new();
        g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        let before = g.clone();
        let view = View { pan: [10.0, 20.0], zoom: 2.0 };
        let cursor = view.to_screen(ghost_left_of([300.0, 0.0], 20.0));
        let gh = ghost(&g, None, &view, Some(cursor));
        assert!(gh.visible && gh.x == cursor[0] && gh.y == cursor[1]);
        let size = node_size(0, 1, true);
        assert_eq!((gh.w, gh.h), (size[0] * 2.0, size[1] * 2.0));
        assert!(gh.wire.starts_with('M'), "wire to the target: {:?}", gh.wire);
        assert!(g == before, "the ghost never edits the graph");
        let away = ghost(&g, None, &view, Some(view.to_screen([-5000.0, -5000.0])));
        assert!(away.visible && away.wire.is_empty(), "no target, no wire");
    }

    #[test]
    fn no_cursor_clears_the_ghost() {
        let g = Graph::new();
        assert_eq!(ghost(&g, None, &View::default(), None), Ghost::default());
        assert!(!Ghost::default().visible && Ghost::default().wire.is_empty());
    }

    #[test]
    fn showing_the_ghost_records_no_undo_step() {
        let mut g = Graph::new();
        g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        let mut h = History::new(&g);
        let view = View::default();
        for x in [0.0, 50.0, 100.0] {
            ghost(&g, None, &view, Some([x, 30.0]));
        }
        assert!(!h.commit(&g));
        assert_eq!(h.undo_len(), 0);
    }

    #[test]
    fn the_new_source_connects_to_the_target_in_one_undo_step() {
        let mut g = Graph::new();
        let e = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        let mut h = History::new(&g);
        let s = g.add_node(NodeKind::Source, ghost_left_of([300.0, 0.0], 20.0));
        assert_eq!(autoconnect_dropped(&mut g, None, s), Ok(Some((e, 0))));
        assert_eq!(g.edges().len(), 1);
        assert!(g.edges()[0].from == s && g.edges()[0].to == e);
        assert!(h.commit(&g));
        assert_eq!(h.undo_len(), 1, "node and wire are one step");
        let back = h.undo().unwrap();
        assert_eq!(back.nodes().count(), 1);
        assert!(back.edges().is_empty());
    }

    #[test]
    fn without_a_target_no_wire_is_made() {
        let mut g = Graph::new();
        g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        let s = g.add_node(NodeKind::Source, [-2000.0, 0.0]);
        let before = g.clone();
        assert_eq!(autoconnect_dropped(&mut g, None, s), Ok(None));
        assert!(g.edges().is_empty() && g == before);
    }

    #[test]
    fn connecting_twice_never_duplicates_a_wire() {
        let mut g = Graph::new();
        g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        let s = g.add_node(NodeKind::Source, ghost_left_of([300.0, 0.0], 20.0));
        autoconnect_dropped(&mut g, None, s).unwrap();
        autoconnect_dropped(&mut g, None, s).unwrap();
        assert_eq!(g.edges().len(), 1);
    }

    #[test]
    fn port_rows_match_the_card_layout() {
        // The first input port row of a box is where drop_target measures to.
        let p = port_pos([0.0, 0.0], false, 0);
        assert_eq!(p[1], TITLE_H + BODY_GAP + ROW_H / 2.0);
    }
}
