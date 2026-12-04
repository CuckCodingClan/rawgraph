//! Tests of the canvas logic: view/fit, geometry, hit testing, selection and pointer gestures.

use rawgraph_core::{Graph, NodeId, NodeKind};

use crate::graph_input::{Action, Button, Drag, Interaction, Mods, Selection};
use crate::graph_view::*;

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

fn flat(view: View) -> Interaction {
    Interaction::with_view(view)
}

const ID: View = View { pan: [0.0, 0.0], zoom: 1.0 };

#[test]
fn fit_centres_small_graphs_and_never_magnifies() {
    let canvas = [800.0, 300.0];
    let small = View::fit(Some(([0.0, 0.0], [100.0, 50.0])), canvas);
    assert!(near(small.zoom, 1.0));
    let (a, b) = (small.to_screen([0.0, 0.0]), small.to_screen([100.0, 50.0]));
    assert!(near((a[0] + b[0]) / 2.0, 400.0) && near((a[1] + b[1]) / 2.0, 150.0));
    assert_eq!(View::fit(None, canvas), View::default());
}

#[test]
fn fit_shrinks_to_the_panel_but_never_below_the_readable_zoom() {
    let canvas = [800.0, 300.0];
    // Fits at 0.8: shrunk, centred, inside the canvas.
    let v = View::fit(Some(([0.0, 0.0], [900.0, 100.0])), canvas);
    assert!(v.zoom < 1.0 && v.zoom >= FIT_MIN_ZOOM);
    let (a, b) = (v.to_screen([0.0, 0.0]), v.to_screen([900.0, 100.0]));
    assert!(a[0] >= 0.0 && b[0] <= canvas[0] && a[1] >= 0.0 && b[1] <= canvas[1]);
    // Far too big: stays at 0.7, starts at the top-left margin so the user pans.
    let big = View::fit(Some(([100.0, 50.0], [5000.0, 3000.0])), canvas);
    assert!(near(big.zoom, FIT_MIN_ZOOM));
    assert!(near2(big.to_screen([100.0, 50.0]), [FIT_MARGIN, FIT_MARGIN]));
}

#[test]
fn zoom_keeps_the_cursor_point_and_clamps() {
    let mut v = View { pan: [10.0, -5.0], zoom: 0.8 };
    let g = [123.0, 45.0];
    assert!(near2(v.to_graph(v.to_screen(g)), g));
    let cursor = [200.0, 150.0];
    let under = v.to_graph(cursor);
    v.zoom_at(cursor, 1.5);
    assert!(near(v.zoom, 1.2) && near2(v.to_graph(cursor), under));
    v.zoom_at(cursor, 100.0);
    assert!(near(v.zoom, MAX_ZOOM));
    v.zoom_at(cursor, 0.0001);
    assert!(near(v.zoom, MIN_ZOOM));
}

#[test]
fn geometry_has_boxes_wires_accents_and_bounds() {
    let (g, a, b) = chain();
    let geo = Geometry::from_graph(&g, None, &[a]);
    assert_eq!(geo.nodes.len(), 2);
    assert_eq!(geo.nodes.last().unwrap().id, a, "selected box is drawn on top");
    assert_eq!(geo.wires.len(), 1);
    assert_eq!((geo.wires[0].from, geo.wires[0].to), (Ep::Node(a, 0), Ep::Node(b, 0)));
    assert!(geo.wires[0].direct);
    assert_eq!(geo.node(a).unwrap().accent, [52, 104, 70], "Source colour of the egui editor");
    assert_eq!(geo.node(b).unwrap().accent, [52, 82, 130], "Tone category colour");
    assert_eq!(geo.node(b).unwrap().icon, 'E');
    let (min, max) = geo.bounds().unwrap();
    assert!(near2(min, [0.0, 0.0]) && near(max[0], 300.0 + NODE_W));
}

#[test]
fn an_open_group_shows_its_members_and_boundary_stubs() {
    let mut g = Graph::new();
    let s = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let e = g.add_node(NodeKind::Exposure, [200.0, 0.0]);
    let c = g.add_node(NodeKind::Contrast, [400.0, 0.0]);
    let o = g.add_node(NodeKind::Export, [600.0, 0.0]);
    g.connect(s, e, 0).unwrap();
    g.connect(e, c, 0).unwrap();
    g.connect(c, o, 0).unwrap();
    let grp = g.group_nodes(&[e, c], "Mid").unwrap();
    let top = Geometry::from_graph(&g, None, &[]);
    assert_eq!(top.nodes.len(), 3);
    assert_eq!(top.node(grp).unwrap().role, Role::Group);
    assert!(top.wires.iter().all(|w| !w.direct), "wires to a closed group are not drop targets");
    let inside = Geometry::from_graph(&g, Some(grp), &[]);
    assert_eq!(inside.nodes.len(), 2);
    assert_eq!(inside.stubs.len(), 2, "one input and one output stub");
    assert_eq!(inside.wires.len(), 3, "in-stub -> Exposure, Exposure -> Contrast, Contrast -> out-stub");
    assert!((0..3).all(|i| inside.wire_curve(i).is_some()));
    assert_eq!(inside.wires.iter().filter(|w| w.direct).count(), 1);
    let (min, max) = inside.bounds().unwrap();
    assert!(min[0] < 200.0 && max[0] > 400.0 + NODE_W, "stubs are part of the bounds");
}

#[test]
fn hit_testing_prefers_ports_then_nodes_then_wires() {
    let (g, a, b) = chain();
    let geo = Geometry::from_graph(&g, None, &[]);
    assert_eq!(geo.hit(&ID, port_pos([0.0, 0.0], true, 0)), Hit::Port { node: a, port: 0, output: true });
    assert_eq!(geo.hit(&ID, port_pos([300.0, 0.0], false, 0)), Hit::Port { node: b, port: 0, output: false });
    assert_eq!(geo.hit(&ID, [60.0, 15.0]), Hit::Node(a));
    let mid = bezier_at(&geo.wire_curve(0).unwrap(), 0.5);
    assert_eq!(geo.hit(&ID, mid), Hit::Wire(0));
    assert_eq!(geo.hit(&ID, [mid[0], mid[1] + 60.0]), Hit::Empty);
}

#[test]
fn dash_path_marches_with_the_phase() {
    let c = curve([0.0, 0.0], [200.0, 0.0]);
    let (p0, p1) = (dash_path(&c, 0.0), dash_path(&c, 5.0));
    assert!(p0.starts_with("M ") && p0.matches('M').count() > 5);
    assert_ne!(p0, p1);
    assert_eq!(dash_path(&c, 0.0), dash_path(&c, 16.0), "periodic");
}

#[test]
fn drop_target_needs_a_free_node_with_both_ports_near_a_direct_wire() {
    let mut g = Graph::new();
    let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let b = g.add_node(NodeKind::Exposure, [600.0, 0.0]);
    g.connect(a, b, 0).unwrap();
    let wire_mid = bezier_at(&curve(port_pos([0.0, 0.0], true, 0), port_pos([600.0, 0.0], false, 0)), 0.5);
    let n = g.add_node(NodeKind::Saturation, [0.0, 0.0]);
    let place = |g: &mut Graph, id: NodeId, centre: P| {
        let s = node_size(1, 1);
        g.node_mut(id).unwrap().pos = [centre[0] - s[0] / 2.0, centre[1] - s[1] / 2.0];
    };
    place(&mut g, n, wire_mid);
    assert_eq!(Geometry::from_graph(&g, None, &[]).insert_target(n), Some(0));
    place(&mut g, n, [wire_mid[0], wire_mid[1] + 200.0]);
    assert_eq!(Geometry::from_graph(&g, None, &[]).insert_target(n), None, "too far");
    place(&mut g, n, wire_mid);
    assert_eq!(Geometry::from_graph(&g, None, &[]).insert_target(a), None, "a wired node never is a target");
}

#[test]
fn selection_toggles_replaces_and_dedupes() {
    let mut s = Selection::default();
    s.replace(NodeId(1));
    s.toggle(NodeId(2));
    s.toggle(NodeId(3));
    assert_eq!((s.ids(), s.primary()), (&[NodeId(1), NodeId(2), NodeId(3)][..], Some(NodeId(3))));
    s.toggle(NodeId(2));
    assert_eq!(s.len(), 2);
    s.set(vec![NodeId(5), NodeId(5), NodeId(6)]);
    assert_eq!(s.ids(), &[NodeId(5), NodeId(6)]);
    s.retain(|i| i == NodeId(6));
    assert_eq!(s.primary(), Some(NodeId(6)));
    s.clear();
    assert!(s.is_empty() && s.primary().is_none());
}

#[test]
fn clicking_selects_ctrl_click_toggles_and_double_click_opens() {
    let (g, a, b) = chain();
    let geo = Geometry::from_graph(&g, None, &[]);
    let mut i = flat(ID);
    let none = Selection::default();
    let on_a = [60.0, 15.0];
    assert_eq!(i.press(&geo, &none, on_a, Button::Left, Mods::default(), 0), Action::Select(a));
    i.release(&geo, on_a);
    let sel = {
        let mut s = Selection::default();
        s.replace(a);
        s
    };
    assert_eq!(i.press(&geo, &sel, [360.0, 15.0], Button::Left, Mods { shift: true, ctrl: false }, 100), Action::Toggle(b));
    assert_eq!(i.press(&geo, &sel, [360.0, 15.0], Button::Left, Mods { shift: false, ctrl: true }, 120), Action::Toggle(b));
    // Double click on the same box within the time; a slow second click is just a click.
    i.press(&geo, &none, on_a, Button::Left, Mods::default(), 1000);
    i.release(&geo, on_a);
    assert_eq!(i.press(&geo, &none, on_a, Button::Left, Mods::default(), 1200), Action::Open(a));
    i.press(&geo, &none, on_a, Button::Left, Mods::default(), 5000);
    i.release(&geo, on_a);
    assert_eq!(i.press(&geo, &none, on_a, Button::Left, Mods::default(), 6000), Action::Select(a));
}

#[test]
fn dragging_a_selected_box_moves_the_whole_selection_in_one_gesture() {
    let (g, a, b) = chain();
    let geo = Geometry::from_graph(&g, None, &[a, b]);
    let mut sel = Selection::default();
    sel.set(vec![a, b]);
    let mut i = flat(ID);
    assert_eq!(i.press(&geo, &sel, [60.0, 15.0], Button::Left, Mods::default(), 0), Action::None, "keeps the selection");
    assert_eq!(i.moved(&geo, [61.0, 15.0]), Action::None, "below the slop");
    assert_eq!(i.moved(&geo, [90.0, 45.0]), Action::Move(vec![(a, [30.0, 30.0]), (b, [330.0, 30.0])]));
    assert_eq!(i.release(&geo, [90.0, 45.0]), Action::MoveDone(vec![a, b]));
    // A click without movement on a selected box narrows the selection to it.
    i.press(&geo, &sel, [60.0, 15.0], Button::Left, Mods::default(), 9000);
    assert_eq!(i.release(&geo, [60.0, 15.0]), Action::Select(a));
}

#[test]
fn dragging_on_empty_canvas_box_selects_and_pan_is_middle_or_space() {
    let (g, a, b) = chain();
    let geo = Geometry::from_graph(&g, None, &[]);
    let none = Selection::default();
    let mut i = flat(ID);
    assert_eq!(i.press(&geo, &none, [-20.0, 100.0], Button::Left, Mods::default(), 0), Action::ClearSelection);
    assert_eq!(i.moved(&geo, [200.0, 30.0]), Action::SetSelection(vec![a]), "rubber band over the first box only");
    assert!(i.band().is_some());
    assert_eq!(i.moved(&geo, [600.0, 40.0]), Action::SetSelection(vec![a, b]));
    i.release(&geo, [600.0, 40.0]);
    assert!(i.band().is_none() && !i.is_dragging());
    // Shift extends an existing selection.
    let mut sel = Selection::default();
    sel.replace(b);
    i.press(&geo, &sel, [-20.0, 100.0], Button::Left, Mods { shift: true, ctrl: false }, 0);
    assert_eq!(i.moved(&geo, [200.0, 30.0]), Action::SetSelection(vec![b, a]));
    i.release(&geo, [200.0, 30.0]);
    // Middle drag pans; so does the left button while Space is held.
    assert_eq!(i.press(&geo, &none, [60.0, 35.0], Button::Middle, Mods::default(), 0), Action::None);
    i.moved(&geo, [70.0, 35.0]);
    assert!(near2(i.view.pan, [10.0, 0.0]));
    i.release(&geo, [70.0, 35.0]);
    i.pan_key = true;
    i.press(&geo, &none, [60.0, 15.0], Button::Left, Mods::default(), 0);
    assert!(matches!(i.drag, Drag::Pan { .. }), "Space + left pans even over a box");
}

#[test]
fn dragging_between_ports_connects_in_either_direction_and_right_click_opens_menus() {
    let (g, a, b) = chain();
    let geo = Geometry::from_graph(&g, None, &[]);
    let none = Selection::default();
    let mut i = flat(ID);
    let (out_a, in_b) = (port_pos([0.0, 0.0], true, 0), port_pos([300.0, 0.0], false, 0));
    i.press(&geo, &none, out_a, Button::Left, Mods::default(), 0);
    i.moved(&geo, [200.0, 100.0]);
    assert!(i.preview(&geo).is_some());
    assert_eq!(i.release(&geo, in_b), Action::Connect { from: a, from_port: 0, to: b, to_port: 0 });
    i.press(&geo, &none, in_b, Button::Left, Mods::default(), 0);
    assert_eq!(i.release(&geo, out_a), Action::Connect { from: a, from_port: 0, to: b, to_port: 0 });
    assert_eq!(i.press(&geo, &none, [700.0, 500.0], Button::Right, Mods::default(), 0), Action::Menu([700.0, 500.0]));
    assert_eq!(i.press(&geo, &none, [60.0, 15.0], Button::Right, Mods::default(), 0), Action::NodeMenu(a, [60.0, 15.0]));
}
