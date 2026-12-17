//! Tests of the canvas logic: view/fit, geometry, hit testing, selection and pointer gestures.

use rawgraph_core::{Graph, ImageId, NodeId, NodeKind};

use crate::graph_input::{is_double, Action, Button, Drag, Interaction, Mods, Selection};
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
fn fit_centres_small_graphs_at_the_cap_without_magnifying() {
    let canvas = [800.0, 300.0];
    let small = View::fit(Some(([0.0, 0.0], [100.0, 50.0])), canvas);
    assert!(near(small.zoom, FIT_MAX_ZOOM));
    let (a, b) = (small.to_screen([0.0, 0.0]), small.to_screen([100.0, 50.0]));
    assert!(near((a[0] + b[0]) / 2.0, 400.0) && near((a[1] + b[1]) / 2.0, 150.0));
    assert_eq!(View::fit(None, canvas), View::default());
}

#[test]
fn fit_never_magnifies_above_100_percent() {
    // #155: the initial view is static-ish: fitted, but a small graph is not blown up.
    assert!(near(FIT_MAX_ZOOM, 1.0));
    let canvases = [[400.0, 300.0], [800.0, 300.0], [1600.0, 900.0], [3840.0, 2000.0]];
    let sizes = [[1.0, 1.0], [100.0, 50.0], [196.0, 70.0], [500.0, 300.0], [1200.0, 800.0], [5000.0, 3000.0]];
    for canvas in canvases {
        for size in sizes {
            let v = View::fit(Some(([10.0, 20.0], [10.0 + size[0], 20.0 + size[1]])), canvas);
            assert!(v.zoom <= 1.0 + 1e-6, "zoom {} for {size:?} in {canvas:?}", v.zoom);
            assert!(v.zoom >= FIT_MIN_ZOOM - 1e-6, "zoom {} for {size:?} in {canvas:?}", v.zoom);
        }
    }
}

#[test]
fn a_small_graph_opens_centred_at_100_percent() {
    let canvas = [1600.0, 900.0];
    let (min, max) = ([-50.0, 40.0], [446.0, 120.0]);
    let v = View::fit(Some((min, max)), canvas);
    assert!(near(v.zoom, 1.0), "not magnified: {}", v.zoom);
    let (a, b) = (v.to_screen(min), v.to_screen(max));
    assert!(near(b[0] - a[0], max[0] - min[0]), "one graph unit is one pixel");
    assert!(near((a[0] + b[0]) / 2.0, canvas[0] / 2.0) && near((a[1] + b[1]) / 2.0, canvas[1] / 2.0), "centred");
}

#[test]
fn a_big_graph_still_stops_at_the_readable_zoom() {
    let canvas = [1200.0, 700.0];
    let v = View::fit(Some(([0.0, 0.0], [8000.0, 4000.0])), canvas);
    assert!(near(v.zoom, FIT_MIN_ZOOM));
    assert!(near2(v.to_screen([0.0, 0.0]), [FIT_MARGIN, FIT_MARGIN]), "starts at the top-left margin");
    // In between: shrunk to fit, below 100 %.
    let mid = View::fit(Some(([0.0, 0.0], [1400.0, 500.0])), canvas);
    assert!(mid.zoom < 1.0 && mid.zoom > FIT_MIN_ZOOM);
}

#[test]
fn fit_shrinks_to_the_panel_but_never_below_the_readable_zoom() {
    let canvas = [800.0, 300.0];
    // Fits below 1.0: shrunk, centred, inside the canvas.
    let v = View::fit(Some(([0.0, 0.0], [900.0, 100.0])), canvas);
    assert!(v.zoom < 1.0 && v.zoom >= FIT_MIN_ZOOM);
    let (a, b) = (v.to_screen([0.0, 0.0]), v.to_screen([900.0, 100.0]));
    assert!(a[0] >= 0.0 && b[0] <= canvas[0] && a[1] >= 0.0 && b[1] <= canvas[1]);
    // Far too big: stays at FIT_MIN_ZOOM, starts at the top-left margin so the user pans.
    let big = View::fit(Some(([100.0, 50.0], [5000.0, 3000.0])), canvas);
    assert!(near(big.zoom, FIT_MIN_ZOOM));
    assert!(near2(big.to_screen([100.0, 50.0]), [FIT_MARGIN, FIT_MARGIN]));
}

#[test]
fn ports_follow_egui_layout_inputs_left_outputs_right_one_row_each() {
    let mut g = Graph::new();
    let l = g.add_node(NodeKind::Layer, [0.0, 0.0]);
    let n = g.node(l).unwrap();
    let geo = Geometry::from_graph(&g, None, &[]);
    let nd = geo.node(l).unwrap();
    assert_eq!(nd.inputs, n.input_len());
    assert_eq!(nd.in_labels.len(), nd.inputs);
    for i in 0..nd.inputs {
        let p = nd.port(false, i);
        assert!(near(p[0], 0.0), "input {i} on the left edge");
        assert!(near(p[1], TITLE_H + BODY_GAP + (i as f32 + 0.5) * ROW_H));
        assert!(p[1] < nd.size()[1], "inside the box, not on the bottom edge");
    }
    assert!(near(nd.port(true, 0)[0], NODE_W));
    assert!(near2(node_size(1, 1, false), [NODE_W, TITLE_H + BODY_GAP + ROW_H + PAD]));
    assert!(near(node_size(1, 1, true)[1] - node_size(1, 1, false)[1], SUMMARY_H), "summary line adds its height");
    assert!(near(node_size(3, 1, false)[1] - node_size(1, 1, false)[1], 2.0 * ROW_H), "one row per extra port");
    assert!(near(summary_top(1, 1), TITLE_H + BODY_GAP + ROW_H), "summary sits right under the port rows");
    assert!(near(node_size(1, 1, true)[1], summary_top(1, 1) + SUMMARY_H + PAD), "card fits title + rows + summary");
    assert!(near(NODE_W, 196.0) && near(ROW_H, 21.0), "egui proportions");
}

#[test]
fn nodes_carry_a_one_line_summary_and_fit_uses_the_full_height() {
    let (mut g, a, b) = chain();
    g.node_mut(b).unwrap().set_param("ev", ImageId(0), 1.0);
    let geo = Geometry::from_graph(&g, None, &[]);
    assert_eq!(geo.node(a).unwrap().rows, vec![BoxRow { label: String::new(), value: "All images".into(), own: false }]);
    let rows = &geo.node(b).unwrap().rows;
    assert_eq!((rows[0].label.as_str(), rows[0].value.as_str()), ("Exposure", "+1 EV"), "got {rows:?}");
    let (min, max) = geo.bounds().unwrap();
    assert!(near(max[1] - min[1], node_size(1, 1, true)[1]), "bounds include the summary line");
    let canvas = [1600.0, 900.0];
    let v = View::fit(Some((min, max)), canvas);
    let (p, q) = (v.to_screen(min), v.to_screen(max));
    assert!(near(v.zoom, FIT_MAX_ZOOM) && (p[1] > 0.0 && q[1] < canvas[1]));
}

#[test]
fn only_wires_into_the_viewed_node_are_active() {
    let mut g = Graph::new();
    let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let b = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
    let c = g.add_node(NodeKind::Contrast, [600.0, 0.0]);
    let d = g.add_node(NodeKind::HueSaturation, [600.0, 200.0]);
    g.connect(a, b, 0).unwrap();
    g.connect(b, c, 0).unwrap();
    g.connect(b, d, 0).unwrap();
    let on_b = active_edges(&g, Some(b));
    assert_eq!(on_b.len(), 1, "only Source -> Exposure feeds Exposure");
    let on_c = active_edges(&g, Some(c));
    assert_eq!(on_c.len(), 2);
    assert!(on_c.iter().all(|e| e.to != d), "the sibling branch stays solid");
    assert!(active_edges(&g, None).is_empty());
    let mut ui = GraphUi { viewed: Some(c), ..GraphUi::default() };
    ui.rebuild(&g);
    assert!(ui.has_flow());
    let flow = ui.flow();
    assert_eq!(flow.iter().filter(|f| !f.is_empty()).count(), 2);
    assert_eq!(ui.visuals().wires.iter().filter(|w| w.active).count(), 2);
}

/// The screenshot graph: Source -> Metadata Filter (ISO 800..800) -> Range 1 -> Exposure A -> Export and
/// Unmatched -> Exposure B -> Export. Image 1 is ISO 800, image 2 ISO 100.
fn split_lanes() -> (Graph, [NodeId; 5]) {
    use rawgraph_core::graph::SPLIT_UNMATCHED_PORT;
    let mut g = Graph::new();
    let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let split = g.add_node(NodeKind::MetadataSplit, [300.0, 0.0]);
    let a = g.add_node(NodeKind::Exposure, [600.0, -100.0]);
    let b = g.add_node(NodeKind::Exposure, [600.0, 100.0]);
    let export = g.add_node(NodeKind::Export, [900.0, 0.0]);
    g.connect(src, split, 0).unwrap();
    let ranges = rawgraph_core::NodeData::Ranges(vec![rawgraph_core::NamedRange::number("ISO 800", 800.0, 800.0)]);
    assert!(g.node_mut(split).unwrap().set_data(ImageId(1), Some(ranges)));
    g.connect_ports(split, 0, a, 0).unwrap();
    g.connect_ports(split, SPLIT_UNMATCHED_PORT, b, 0).unwrap();
    g.connect(a, export, 0).unwrap();
    g.connect(b, export, 0).unwrap();
    (g, [src, split, a, b, export])
}

fn iso_capture(image: ImageId) -> Option<rawgraph_core::CaptureInfo> {
    let iso = match image.0 {
        1 => 800.0,
        2 => 100.0,
        _ => return None,
    };
    Some(rawgraph_core::CaptureInfo { iso: Some(iso), ..Default::default() })
}

#[test]
fn only_the_lane_of_the_viewed_image_marches() {
    let (g, [src, split, a, b, export]) = split_lanes();
    let images = [ImageId(1), ImageId(2)];
    let catalog = rawgraph_core::Catalog { images: &images, capture: &iso_capture, memo: None };
    let wire = |from: NodeId, to: NodeId| *g.edges().iter().find(|e| e.from == from && e.to == to).unwrap();
    let iso800 = image_path_edges(&g, export, ImageId(1), &catalog).unwrap();
    assert_eq!(iso800.len(), 3);
    for e in [wire(src, split), wire(split, a), wire(a, export)] {
        assert!(iso800.contains(&e), "{e:?}");
    }
    assert!(!iso800.contains(&wire(split, b)) && !iso800.contains(&wire(b, export)), "the Unmatched lane is muted");
    let other = image_path_edges(&g, export, ImageId(2), &catalog).unwrap();
    for e in [wire(src, split), wire(split, b), wire(b, export)] {
        assert!(other.contains(&e), "{e:?}");
    }
    assert!(!other.contains(&wire(split, a)) && !other.contains(&wire(a, export)), "the Range 1 lane is muted");
    // Viewing Exposure A with an image that never gets there: no image path, every wire marches as before.
    assert_eq!(image_path_edges(&g, a, ImageId(2), &catalog), None);

    // The canvas: 3 marching wires, 2 muted, none of the muted ones has dashes.
    let mut ui = GraphUi { viewed: Some(export), ..GraphUi::default() };
    ui.rebuild(&g);
    assert_eq!(ui.flow().iter().filter(|f| !f.is_empty()).count(), 5, "without an image every wire into Export marches");
    ui.carrying = Some(iso800);
    let wires = ui.visuals().wires;
    assert_eq!(wires.iter().filter(|w| w.active).count(), 3);
    assert_eq!(wires.iter().filter(|w| w.muted).count(), 2);
    assert!(wires.iter().all(|w| !(w.active && w.muted)));
    let flow = ui.flow();
    assert_eq!(flow.iter().filter(|f| !f.is_empty()).count(), 3);
    for (w, f) in ui.geo.wires.iter().zip(&flow) {
        assert_eq!(f.is_empty(), [wire(split, b), wire(b, export)].contains(&w.edge), "{:?}", w.edge);
    }
}

#[test]
fn a_merge_carries_the_image_from_the_input_that_supplies_it() {
    let mut g = Graph::new();
    let s1 = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let s2 = g.add_node(NodeKind::Source, [0.0, 200.0]);
    let m = g.add_node(NodeKind::Merge, [300.0, 0.0]);
    g.connect(s1, m, 0).unwrap();
    g.connect(s2, m, 1).unwrap();
    // An empty catalog: the plain Merge rule. Both Sources (no folder) hold every image: the first input wins.
    let catalog = rawgraph_core::Catalog { images: &[], capture: &iso_capture, memo: None };
    let path = image_path_edges(&g, m, ImageId(1), &catalog).unwrap();
    assert_eq!(path.len(), 1);
    assert_eq!(path[0].from, s1);
}

#[test]
fn fit_uses_the_panel_and_includes_every_node() {
    let (g, _, _) = chain();
    let geo = Geometry::from_graph(&g, None, &[]);
    let canvas = [1200.0, 700.0];
    let v = View::fit(geo.bounds(), canvas);
    let (min, max) = geo.bounds().unwrap();
    let (a, b) = (v.to_screen(min), v.to_screen(max));
    assert!(a[0] >= 0.0 && a[1] >= 0.0 && b[0] <= canvas[0] && b[1] <= canvas[1], "everything visible");
    // A small graph stops at the (smaller since #69) maximum fit zoom instead of filling the panel.
    assert!(b[0] - a[0] > canvas[0] * 0.6 || (v.zoom - FIT_MAX_ZOOM).abs() < 1e-6, "uses most of the panel width or the maximum zoom");
    assert!(near((a[0] + b[0]) / 2.0, canvas[0] / 2.0), "centred");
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
    assert_eq!(geo.node(b).unwrap().in_labels.len(), geo.node(b).unwrap().inputs);
    assert!(geo.node(b).unwrap().in_labels.iter().all(|l| !l.is_empty()), "every input has a label");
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
    let n = g.add_node(NodeKind::HueSaturation, [0.0, 0.0]);
    let place = |g: &mut Graph, id: NodeId, centre: P| {
        let s = node_size(1, 1, true);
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
fn rename_is_one_undo_step_and_empty_resets() {
    let (mut g, id, _) = chain();
    let mut history = crate::history::History::new(&g);
    let original = g.node(id).unwrap().display_name().to_owned();
    g.rename_node(id, "Portrait").unwrap();
    assert!(history.commit(&g));
    assert_eq!(history.undo_len(), 1);
    assert_eq!(history.undo().unwrap().node(id).unwrap().display_name(), original);
    assert!(history.undo().is_none());
    g.rename_node(id, " ").unwrap();
    assert_eq!(g.node(id).unwrap().display_name(), original);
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
    assert_eq!(i.press(&geo, &sel, [360.0, 15.0], Button::Left, Mods { shift: true, ctrl: false }, 100), Action::None, "shift press waits: click toggles, drag extracts");
    assert_eq!(i.release(&geo, [360.0, 15.0]), Action::Toggle(b));
    assert_eq!(i.press(&geo, &sel, [360.0, 15.0], Button::Left, Mods { shift: false, ctrl: true }, 120), Action::Toggle(b));
    // Double click on the same box within the time; a slow second click is just a click.
    i.press(&geo, &none, on_a, Button::Left, Mods::default(), 1000);
    i.release(&geo, on_a);
    assert_eq!(i.press(&geo, &none, on_a, Button::Left, Mods::default(), 1200), Action::Open(a), "a double-click on the title never renames (#105)");
    i.press(&geo, &none, on_a, Button::Left, Mods::default(), 5000);
    i.release(&geo, on_a);
    assert_eq!(i.press(&geo, &none, on_a, Button::Left, Mods::default(), 6000), Action::Select(a));
    let body = [60.0, 40.0];
    i.press(&geo, &none, body, Button::Left, Mods::default(), 8000);
    i.release(&geo, body);
    assert_eq!(i.press(&geo, &none, body, Button::Left, Mods::default(), 8200), Action::Open(a));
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
fn shift_drag_extracts_then_moves_and_finishes_with_one_move_done() {
    let (g, a, b) = chain();
    let geo = Geometry::from_graph(&g, None, &[]);
    let none = Selection::default();
    let mut i = flat(ID);
    let shift = Mods { shift: true, ctrl: false };
    assert_eq!(i.press(&geo, &none, [60.0, 15.0], Button::Left, shift, 0), Action::None);
    assert_eq!(i.moved(&geo, [61.0, 15.0]), Action::None, "below the slop");
    assert_eq!(i.moved(&geo, [90.0, 45.0]), Action::ExtractStart(vec![a]));
    assert_eq!(i.moved(&geo, [90.0, 45.0]), Action::Move(vec![(a, [30.0, 30.0])]));
    assert_eq!(i.release(&geo, [90.0, 45.0]), Action::MoveDone(vec![a]));
    // A selected box takes the whole selection along; a plain drag never extracts.
    let mut sel = Selection::default();
    sel.set(vec![a, b]);
    i.press(&geo, &sel, [60.0, 15.0], Button::Left, shift, 10);
    assert_eq!(i.moved(&geo, [90.0, 45.0]), Action::ExtractStart(vec![a, b]));
    i.release(&geo, [90.0, 45.0]);
    i.press(&geo, &sel, [60.0, 15.0], Button::Left, Mods::default(), 20);
    assert!(matches!(i.moved(&geo, [90.0, 45.0]), Action::Move(_)));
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

#[test]
fn sink_nodes_are_drawn_as_sinks() {
    let mut g = Graph::new();
    let s = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let cam = g.add_node(NodeKind::VirtualWebcam, [300.0, 0.0]);
    let out = g.add_node(NodeKind::Output, [600.0, 0.0]);
    let geo = Geometry::from_graph(&g, None, &[]);
    assert_eq!(geo.node(s).unwrap().role, Role::Source);
    assert_eq!(geo.node(cam).unwrap().role, Role::Sink, "the Virtual Webcam only consumes");
    assert_eq!(geo.node(out).unwrap().role, Role::Sink);
}

#[test]
fn sharpen_is_found_by_the_add_node_search() {
    assert_eq!(filter_kinds("sharpen"), vec![NodeKind::Sharpen]);
    assert!(filter_kinds("").contains(&NodeKind::Sharpen));
}

fn wire_mid(geo: &Geometry) -> P {
    bezier_at(&geo.wire_curve(0).unwrap(), 0.5)
}

#[test]
fn double_click_on_a_wire_deletes_it_slow_or_elsewhere_only_selects() {
    let (g, _, _) = chain();
    let geo = Geometry::from_graph(&g, None, &[]);
    let none = Selection::default();
    let edge = geo.wires[0].edge;
    let mid = wire_mid(&geo);
    let mut i = flat(ID);
    assert_eq!(i.press(&geo, &none, mid, Button::Left, Mods::default(), 1000), Action::SelectWire(edge));
    i.release(&geo, mid);
    assert_eq!(i.press(&geo, &none, [mid[0] + 1.0, mid[1]], Button::Left, Mods::default(), 1200), Action::DeleteWire(edge));
    // Too slow: a plain select again.
    i.release(&geo, mid);
    assert_eq!(i.press(&geo, &none, mid, Button::Left, Mods::default(), 5000), Action::SelectWire(edge));
    i.release(&geo, mid);
    assert_eq!(i.press(&geo, &none, mid, Button::Left, Mods::default(), 9000), Action::SelectWire(edge));
    // A click elsewhere in between resets the pair.
    i.press(&geo, &none, [mid[0], mid[1] + 80.0], Button::Left, Mods::default(), 9100);
    i.release(&geo, [mid[0], mid[1] + 80.0]);
    assert_eq!(i.press(&geo, &none, mid, Button::Left, Mods::default(), 9200), Action::SelectWire(edge));
}

#[test]
fn double_click_timing_needs_the_same_target_within_the_window() {
    assert!(is_double(Some((100, true)), 400));
    assert!(!is_double(Some((100, true)), 100 + crate::graph_input::DOUBLE_CLICK_MS + 1));
    assert!(!is_double(Some((100, false)), 150));
    assert!(!is_double(None, 150));
}

#[test]
fn deleting_the_double_clicked_wire_is_one_undoable_graph_change() {
    let (mut g, _, _) = chain();
    let before = g.clone();
    let geo = Geometry::from_graph(&g, None, &[]);
    let none = Selection::default();
    let mid = wire_mid(&geo);
    let mut i = flat(ID);
    i.press(&geo, &none, mid, Button::Left, Mods::default(), 0);
    i.release(&geo, mid);
    let second = i.press(&geo, &none, mid, Button::Left, Mods::default(), 100);
    let Action::DeleteWire(edge) = second else { panic!("expected DeleteWire, got {second:?}") };
    assert!(g.disconnect_edge(edge));
    assert!(g.edges().is_empty());
    let mut h = crate::history::History::default();
    h.reset(&before);
    h.commit(&g);
    assert_eq!(h.undo().unwrap().edges(), before.edges());
}

#[test]
fn double_click_on_empty_canvas_opens_the_search_once() {
    let (g, _, _) = chain();
    let geo = Geometry::from_graph(&g, None, &[]);
    let none = Selection::default();
    let mut i = flat(ID);
    let p = [700.0, 500.0];
    assert_eq!(i.press(&geo, &none, p, Button::Left, Mods::default(), 0), Action::ClearSelection);
    i.release(&geo, p);
    assert_eq!(i.press(&geo, &none, p, Button::Left, Mods::default(), 150), Action::Search(p));
    i.release(&geo, p);
    assert_eq!(i.press(&geo, &none, p, Button::Left, Mods::default(), 250), Action::ClearSelection, "a third click starts over");
    // Far apart: two single clicks.
    i.release(&geo, p);
    assert_eq!(i.press(&geo, &none, [p[0] + 200.0, p[1]], Button::Left, Mods::default(), 300), Action::ClearSelection);
}

#[test]
fn releasing_a_dragged_connection_on_blank_space_asks_for_a_node() {
    let (g, a, b) = chain();
    let geo = Geometry::from_graph(&g, None, &[]);
    let none = Selection::default();
    let mut i = flat(ID);
    let out_a = port_pos([0.0, 0.0], true, 0);
    let in_b = port_pos([300.0, 0.0], false, 0);
    let blank = [900.0, 600.0];
    i.press(&geo, &none, out_a, Button::Left, Mods::default(), 0);
    i.moved(&geo, blank);
    assert_eq!(i.release(&geo, blank), Action::WireToBlank { node: a, port: 0, output: true, at: blank });
    i.press(&geo, &none, in_b, Button::Left, Mods::default(), 0);
    i.moved(&geo, blank);
    assert_eq!(i.release(&geo, blank), Action::WireToBlank { node: b, port: 0, output: false, at: blank });
    // A click on a port without dragging does nothing; dropping on a node body does nothing.
    i.press(&geo, &none, out_a, Button::Left, Mods::default(), 0);
    assert_eq!(i.release(&geo, out_a), Action::None);
    i.press(&geo, &none, out_a, Button::Left, Mods::default(), 0);
    assert_eq!(i.release(&geo, [360.0, 15.0]), Action::None);
}

#[test]
fn search_filters_by_label_and_category_and_never_offers_output() {
    let all = filter_kinds("");
    assert!(!all.contains(&NodeKind::Output) && all.contains(&NodeKind::Export));
    assert_eq!(filter_kinds("exposure").first(), Some(&NodeKind::Exposure), "label match first");
    assert!(filter_kinds("zzzz-nothing").is_empty());
    let tone = filter_kinds("tone");
    assert!(tone.iter().all(|k| k.label().to_lowercase().contains("tone") || k.category().to_lowercase().contains("tone")));
    assert!(tone.contains(&NodeKind::PointCurve));
    assert_eq!(filter_kinds("  EXPOSURE ").first(), Some(&NodeKind::Exposure), "trimmed, case-insensitive");
}

#[test]
fn search_finds_kinds_by_their_aliases() {
    assert!(filter_kinds("split").contains(&NodeKind::MetadataSplit), "split finds the Metadata Filter");
    assert!(filter_kinds("sort out").contains(&NodeKind::MetadataSplit));
    assert!(filter_kinds("Range").contains(&NodeKind::MetadataSplit), "case-insensitive");
    assert!(filter_kinds("brightness").contains(&NodeKind::Exposure));
    for word in ["crop", "rotate", "straighten", "flip"] {
        assert_eq!(filter_kinds(word).first(), Some(&NodeKind::Transform), "{word}");
    }
    // A label match still ranks before an alias match ("filter" is the label of the Filter node).
    let filter = filter_kinds("filter");
    assert!(filter.contains(&NodeKind::MetadataSplit));
    assert!(filter.iter().position(|k| *k == NodeKind::Blur) < filter.iter().position(|k| *k == NodeKind::MetadataSplit));
    // A single letter only matches aliases by their start.
    assert!(!filter_kinds("q").contains(&NodeKind::Sharpen));
    // The full add-node list too (with a dragged connection it is still filtered by port).
    let (g, _, _) = chain();
    assert!(search_choices(&g, "split", None, None, None, &[]).contains(&Choice::Kind(NodeKind::MetadataSplit)));
    assert!(kind_aliases(NodeKind::Output).is_empty());
}

#[test]
fn search_offers_the_develop_group_and_saved_custom_nodes() {
    let (g, a, _) = chain();
    let custom = vec![("My Look".to_owned(), "My Look".to_owned()), ("Sky".to_owned(), "Sky".to_owned())];
    let develop = search_choices(&g, "develop", None, None, None, &custom);
    assert!(develop.contains(&Choice::DevelopGroup));
    assert!(develop.contains(&Choice::Kind(NodeKind::Develop)), "the Develop kind is still listed");
    assert_eq!(Choice::DevelopGroup.category(), "Develop");
    for word in ["raw", "basic", "group"] {
        assert!(search_choices(&g, word, None, None, None, &custom).contains(&Choice::DevelopGroup), "{word}");
    }
    let found: Vec<Choice> = search_choices(&g, "look", None, None, None, &custom).into_iter().filter(|c| matches!(c, Choice::Custom { .. })).collect();
    assert_eq!(found, vec![Choice::Custom { stem: "My Look".to_owned(), name: "My Look".to_owned() }]);
    assert_eq!(found[0].category(), "Custom nodes");
    assert!(search_choices(&g, "custom", None, None, None, &custom).iter().filter(|c| matches!(c, Choice::Custom { .. })).count() == 2, "category match");
    let all = search_choices(&g, "", None, None, None, &custom);
    assert!(all.contains(&Choice::DevelopGroup) && all.contains(&Choice::Kind(NodeKind::Exposure)));
    let conn = Conn::FromOutput { node: a, port: 0 };
    for list in [search_choices(&g, "", Some(conn), None, None, &custom), search_choices(&g, "", None, Some(g.edges()[0]), None, &custom)] {
        assert!(list.contains(&Choice::DevelopGroup));
        assert!(list.contains(&Choice::Custom { stem: "My Look".into(), name: "My Look".into() }));
    }
}

#[test]
fn search_offers_the_grain_and_vignette_groups_and_inserts_them() {
    let (g, _, _) = chain();
    for (word, preset) in [("grain", Preset::Grain), ("film", Preset::Grain), ("vignette", Preset::Vignette), ("darken", Preset::Vignette)] {
        assert!(search_choices(&g, word, None, None, None, &[]).contains(&Choice::Preset(preset)), "{word}");
    }
    assert!(!search_choices(&g, "grain", None, None, None, &[]).contains(&Choice::Preset(Preset::Vignette)));
    assert_eq!(Choice::Preset(Preset::Grain).category(), "Effects");
    assert_eq!(Choice::Preset(Preset::Vignette).label(), "Vignette (group)");
    assert!(search_choices(&g, "", None, None, None, &[]).contains(&Choice::Preset(Preset::Grain)));
    let mut g = Graph::new();
    let grain = crate::graph_edit::add_grain_group(&mut g, [0.0, 0.0], None).unwrap();
    let vignette = crate::graph_edit::add_vignette_group(&mut g, [200.0, 0.0], None).unwrap();
    assert_eq!(g.node(grain).unwrap().group().unwrap().label, "Grain");
    assert_eq!(g.node(vignette).unwrap().group().unwrap().label, "Vignette");
}

#[test]
fn search_finds_displace_and_the_liquify_group_by_their_aliases() {
    let (g, _, _) = chain();
    for word in ["warp", "distort", "offset", "displacement map"] {
        assert!(search_choices(&g, word, None, None, None, &[]).contains(&Choice::Kind(NodeKind::Displace)), "{word}");
    }
    for word in ["liquify", "push", "warp", "bloat", "pucker", "twirl"] {
        assert!(search_choices(&g, word, None, None, None, &[]).contains(&Choice::Preset(Preset::Liquify)), "{word}");
    }
    let mut g = Graph::new();
    let liquify = crate::graph_edit::add_liquify_group(&mut g, [0.0, 0.0], None).unwrap();
    assert_eq!(g.node(liquify).unwrap().group().unwrap().label, "Liquify");
}

#[test]
fn search_offers_recipes_with_and_without_a_connection() {
    let (g, a, _) = chain();
    let recipes = vec!["Warm Film".to_owned(), "Sky".to_owned()];
    let all = search_choices_with(&g, "", None, None, None, &[], &recipes);
    assert!(all.contains(&Choice::Recipe { stem: "Sky".into() }));
    let found: Vec<Choice> = search_choices_with(&g, "film", None, None, None, &[], &recipes).into_iter().filter(|c| matches!(c, Choice::Recipe { .. })).collect();
    assert_eq!(found, vec![Choice::Recipe { stem: "Warm Film".into() }]);
    assert_eq!((found[0].category(), found[0].tag(), found[0].label().as_str()), ("Recipes", "Recipe", "Warm Film"));
    assert_eq!(search_choices_with(&g, "recipe", None, None, None, &[], &recipes).iter().filter(|c| matches!(c, Choice::Recipe { .. })).count(), 2);
    let conn = Conn::FromOutput { node: a, port: 0 };
    for list in [search_choices_with(&g, "", Some(conn), None, None, &[], &recipes), search_choices_with(&g, "", None, Some(g.edges()[0]), None, &[], &recipes)] {
        assert!(list.contains(&Choice::Recipe { stem: "Sky".into() }));
    }
    let custom = Choice::Custom { stem: "x".into(), name: "x".into() };
    assert_eq!(custom.tag(), "Custom node");
}

#[test]
fn recipe_insert_wires_the_first_free_compatible_port() {
    use crate::graph_edit::paste_linked;
    let (mut g, a, _) = chain();
    let mut src = Graph::new();
    let x = src.add_node(NodeKind::HueSaturation, [0.0, 0.0]);
    let y = src.add_node(NodeKind::Contrast, [250.0, 0.0]);
    src.connect(x, y, 0).unwrap();
    let sub = src.extract_subgraph(&[x, y]);
    let (ids, linked) = paste_linked(&mut g, &sub, [0.0, 300.0], None, Some(Conn::FromOutput { node: a, port: 0 }), None).unwrap();
    assert!(linked);
    assert!(g.edges().iter().any(|e| e.from == a && ids.contains(&e.to)), "wired into an input of the recipe");
    let (_, linked) = paste_linked(&mut g, &sub, [0.0, 600.0], None, None, None).unwrap();
    assert!(linked, "nothing to wire counts as done");
}

#[test]
fn develop_group_splices_into_selected_wire() {
    let (mut g, a, b) = chain();
    let edge = g.edges()[0];
    let id = crate::graph_edit::add_develop_group(&mut g, [100.0, 0.0], None).unwrap();
    assert!(crate::graph_edit::link_group(&mut g, id, None, Some(edge)));
    assert_eq!(g.input_edge(id, 0).map(|(node, _)| node), Some(a));
    assert_ne!(g.input_edge(b, 0).map(|(node, _)| node), Some(a));
    assert!(!g.edges().contains(&edge));
}

#[test]
fn inserting_the_develop_group_is_one_group_node_with_ten_nodes_and_one_undo_step() {
    use crate::graph_edit::add_develop_group;
    let (mut g, _, _) = chain();
    let mut history = crate::history::History::new(&g);
    let before = g.nodes().count();
    let id = add_develop_group(&mut g, [40.0, 60.0], None).unwrap();
    assert!(history.commit(&g));
    assert_eq!(g.node(id).unwrap().kind, NodeKind::Group);
    assert_eq!(g.node(id).unwrap().group().unwrap().members.len(), 10);
    assert_eq!(g.nodes().count(), before + 11, "the group box plus its 10 nodes (Presence is part of Colour since #96)");
    assert_eq!(history.undo_len(), 1);
    let undone = history.undo().unwrap();
    assert_eq!(undone.nodes().count(), before);
    assert!(history.undo().is_none(), "exactly one step");
    // Inside an open group the new box is adopted by it.
    let (mut g, a, _) = chain();
    let outer = g.group_nodes(&[a], "outer").unwrap();
    let inner = add_develop_group(&mut g, [0.0, 0.0], Some(outer)).unwrap();
    assert!(g.node(outer).unwrap().group().unwrap().members.contains(&inner));
}

#[test]
fn a_dragged_connection_only_lists_kinds_with_a_matching_port() {
    let (g, a, b) = chain();
    let from_out = Conn::FromOutput { node: a, port: 0 };
    let from_in = Conn::FromInput { node: b, port: 0 };
    assert_eq!(compatible_port(&g, from_out, NodeKind::Exposure), Some(0));
    assert_eq!(compatible_port(&g, from_out, NodeKind::Source), None, "a Source has no input");
    assert_eq!(compatible_port(&g, from_in, NodeKind::Exposure), Some(0));
    assert_eq!(compatible_port(&g, from_in, NodeKind::Export), None, "Export has no output");
    assert_eq!(compatible_port(&g, Conn::FromOutput { node: NodeId(999), port: 0 }, NodeKind::Exposure), None);
    let fwd = search_kinds(&g, "", Some(from_out), None, None);
    assert!(fwd.contains(&NodeKind::Exposure) && fwd.contains(&NodeKind::Export));
    assert!(!fwd.contains(&NodeKind::Source) && !fwd.contains(&NodeKind::LiveCapture));
    let back = search_kinds(&g, "", Some(from_in), None, None);
    assert!(back.contains(&NodeKind::Source) && back.contains(&NodeKind::Exposure));
    assert!(!back.contains(&NodeKind::Export));
    // "expo" also matches Export (label prefix), but Exposure is the label-prefix hit that comes first in kind order.
    let hits = search_kinds(&g, "expo", Some(from_out), None, None);
    assert!(hits.contains(&NodeKind::Exposure) && hits.iter().all(|k| k.label().to_lowercase().contains("expo")));
}

#[test]
fn splice_search_lists_kinds_that_fit_and_blank_drop_positions_hit_the_port() {
    let (g, _, _) = chain();
    let edge = g.edges()[0];
    assert_eq!(splice_ports(&g, edge, NodeKind::HueSaturation, None), Some((0, 0)));
    assert_eq!(splice_ports(&g, edge, NodeKind::Source, None), None);
    assert_eq!(splice_ports(&g, edge, NodeKind::Export, None), None);
    let list = search_kinds(&g, "", None, Some(edge), None);
    assert!(list.contains(&NodeKind::HueSaturation) && !list.contains(&NodeKind::Source) && !list.contains(&NodeKind::Export));
    let at = [500.0, 300.0];
    assert!(near2(port_pos(blank_drop_pos(at, true), false, 0), at), "input port lands on the release point");
    assert!(near2(port_pos(blank_drop_pos(at, false), true, 0), at), "output port lands on the release point");
    let mid = [100.0, 50.0];
    let p = splice_drop_pos(mid);
    assert!(near(p[0] + NODE_W / 2.0, mid[0]) && near(port_pos(p, false, 0)[1], mid[1]));
}

#[test]
fn add_linked_wires_the_new_node_or_splices_it_and_rolls_back_on_failure() {
    use crate::graph_edit::add_linked;
    let (mut g, a, b) = chain();
    // Dragged from the Source output: new Saturation gets it as input.
    let id = add_linked(&mut g, NodeKind::HueSaturation, [0.0, 100.0], None, Some(Conn::FromOutput { node: a, port: 0 }), None).unwrap();
    assert!(g.edges().iter().any(|e| e.from == a && e.to == id));
    // Dragged from the Exposure input: new Contrast feeds it.
    let up = add_linked(&mut g, NodeKind::Contrast, [0.0, 200.0], None, Some(Conn::FromInput { node: b, port: 0 }), None).unwrap();
    assert!(g.edges().iter().any(|e| e.from == up && e.to == b));
    // Splice into the first wire.
    let edge = *g.edges().iter().find(|e| e.from == a && e.to == b).unwrap();
    let mid = add_linked(&mut g, NodeKind::Blur, [0.0, 0.0], None, None, Some(edge)).unwrap();
    assert!(g.edges().iter().any(|e| e.from == a && e.to == mid) && g.edges().iter().any(|e| e.from == mid && e.to == b));
    assert!(!g.edges().contains(&edge));
    // Incompatible: nothing changes.
    let before = g.clone();
    assert!(add_linked(&mut g, NodeKind::Source, [0.0, 0.0], None, Some(Conn::FromOutput { node: a, port: 0 }), None).is_err());
    assert_eq!(g, before);
    // No connection: a plain add.
    let plain = add_linked(&mut g, NodeKind::Contrast, [5.0, 5.0], None, None, None).unwrap();
    assert_eq!(g.node(plain).unwrap().pos, [5.0, 5.0]);
}

#[test]
fn right_click_on_a_port_opens_the_port_menu() {
    let (g, a, _) = chain();
    let geo = Geometry::from_graph(&g, None, &[]);
    let mut i = flat(ID);
    let out_a = port_pos([0.0, 0.0], true, 0);
    assert_eq!(i.press(&geo, &Selection::default(), out_a, Button::Right, Mods::default(), 0), Action::PortMenu { node: a, port: 0, output: true, at: out_a });
}

#[test]
fn plain_scroll_pans_and_ctrl_scroll_zooms_at_the_cursor() {
    let mut i = flat(ID);
    // Two-finger / wheel scroll: the view moves by the delta, zoom unchanged.
    i.scroll([400.0, 200.0], [-30.0, 45.0], false);
    assert!(near(i.view.zoom, 1.0));
    assert!(near2(i.view.pan, [-30.0, 45.0]));
    // Ctrl+scroll (or pinch): zooms in, the graph point under the cursor stays put.
    let cursor = [400.0, 200.0];
    let under = i.view.to_graph(cursor);
    i.scroll(cursor, [0.0, 120.0], true);
    assert!(i.view.zoom > 1.0);
    assert!(near2(i.view.to_screen(under), cursor));
    // Horizontal delta alone never zooms.
    let z = i.view.zoom;
    i.scroll(cursor, [80.0, 0.0], true);
    assert!(near(i.view.zoom, z));
}

#[test]
fn default_view_and_fit_are_smaller_than_before() {
    assert!(View::default().zoom < 1.0);
    let small = View::fit(Some(([0.0, 0.0], [100.0, 50.0])), [800.0, 300.0]);
    assert!(small.zoom <= 1.5, "a two-node graph is not blown up to 2x any more");
}

fn folder_graph() -> (Graph, NodeId, NodeId) {
    use rawgraph_core::{ExportText, NodeData};
    let mut g = Graph::new();
    let s = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let e = g.add_node(NodeKind::Export, [300.0, 0.0]);
    g.connect(s, e, 0).unwrap();
    crate::source_controls::write_folder(g.node_mut(s).unwrap(), Some("D:\\Photos\\Wedding".to_owned()));
    let text = ExportText { out_dir: "/out/final/".to_owned(), ..ExportText::default() };
    assert!(g.node_mut(e).unwrap().set_data(ImageId(0), Some(NodeData::Export(text))));
    (g, s, e)
}

#[test]
fn export_node_summary_shows_its_folder_or_none() {
    use rawgraph_core::{ExportText, NodeData};
    let (mut g, s, e) = folder_graph();
    let geo = Geometry::from_graph(&g, None, &[]);
    assert_eq!(geo.node(e).unwrap().rows[0].value, "\u{2192} final");
    assert!(geo.node(e).unwrap().link && geo.node(s).unwrap().link);
    let blank = ExportText { out_dir: "  ".to_owned(), ..ExportText::default() };
    g.node_mut(e).unwrap().set_data(ImageId(0), Some(NodeData::Export(blank)));
    let geo = Geometry::from_graph(&g, None, &[]);
    assert_eq!(geo.node(e).unwrap().rows[0].value, "No folder");
    assert!(!geo.node(e).unwrap().link, "nothing to open without a folder");
}

#[test]
fn only_a_selected_folder_summary_line_is_a_link_click() {
    let (g, s, e) = folder_graph();
    let geo = Geometry::from_graph(&g, None, &[s]);
    let node = geo.node(s).unwrap();
    let inside = [node.pos[0] + 20.0, node.pos[1] + summary_top(node.inputs, node.outputs) + SUMMARY_H / 2.0];
    let on_title = [node.pos[0] + 20.0, node.pos[1] + 5.0];
    assert!(node.on_summary(inside) && !node.on_summary(on_title));
    let view = ID;
    assert_eq!(geo.link_at(&view, inside).map(|i| geo.nodes[i].id), Some(s));
    assert_eq!(geo.link_at(&view, on_title), None);
    let mut ui = GraphUi { geo: geo.clone(), inter: Interaction::with_view(view), ..GraphUi::default() };
    // Unselected box: the press is a plain select, no link.
    ui.link_press(inside, true);
    assert_eq!(ui.link_press, None);
    // Selected box: press + release in place opens it; a drag or a release elsewhere does not.
    ui.sel.replace(s);
    ui.link_press(inside, true);
    ui.inter.press(&ui.geo, &ui.sel, inside, Button::Left, Mods::default(), 0);
    assert_eq!(ui.link_release(inside, true), Some(s));
    ui.link_press(inside, true);
    ui.inter.press(&ui.geo, &ui.sel, inside, Button::Left, Mods::default(), 1000);
    ui.inter.moved(&ui.geo, [inside[0] + 30.0, inside[1]]);
    assert_eq!(ui.link_release([inside[0] + 30.0, inside[1]], true), None, "a drag moves the box");
    ui.link_press(inside, false);
    assert_eq!(ui.link_press, None, "only the plain left button");
    let _ = e;
}

// ------------------------------------------------------------------ WP-2: rows, tabs, badges, timing

#[test]
fn box_rows_show_exposed_inputs_first_then_changed_settings_at_most_four() {
    let mut g = Graph::new();
    let hs = g.add_node(NodeKind::HueSaturation, [0.0, 0.0]);
    let img = ImageId(0);
    assert!(param_rows(g.node(hs).unwrap(), img).is_empty(), "nothing changed, nothing exposed: no rows");
    // An exposed input is a row even at its default value.
    g.expose_parameter(hs, "saturation", rawgraph_core::PortType::Images).unwrap();
    let rows = param_rows(g.node(hs).unwrap(), img);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, g.node(hs).unwrap().kind.param_spec("saturation").unwrap().label);
    // Six changed settings: the exposed row, two more and "… +4".
    let names: Vec<&str> = NodeKind::HueSaturation.params().iter().map(|s| s.name).filter(|n| *n != "saturation").take(6).collect();
    for n in &names {
        let spec = NodeKind::HueSaturation.param_spec(n).unwrap();
        let v = if spec.max > spec.default { spec.max } else { spec.min };
        g.node_mut(hs).unwrap().set_param(n, img, v);
    }
    let rows = param_rows(g.node(hs).unwrap(), img);
    assert_eq!(rows.len(), MAX_BOX_ROWS);
    assert_eq!(rows[0].label, NodeKind::HueSaturation.param_spec("saturation").unwrap().label, "exposed first");
    assert_eq!(rows[3].label, "\u{2026} +4");
    // The box grows by one PARAM_H per row.
    let geo = Geometry::from_graph(&g, None, &[]);
    let n = geo.node(hs).unwrap();
    assert!(near(n.size()[1], node_size_rows(1, 1, 0)[1] + 4.0 * PARAM_H));
}

#[test]
fn group_boxes_show_their_published_parameters() {
    let mut g = Graph::new();
    let s = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let e = g.add_node(NodeKind::Exposure, [200.0, 0.0]);
    g.connect(s, e, 0).unwrap();
    g.node_mut(e).unwrap().set_param("ev", ImageId(0), -0.5);
    let grp = g.group_nodes(&[e], "Look").unwrap();
    assert!(Geometry::from_graph(&g, None, &[]).node(grp).unwrap().rows.is_empty(), "nothing published yet");
    g.publish_param(grp, e, "ev", Some("Brightness")).unwrap();
    let geo = Geometry::from_graph(&g, None, &[]);
    let rows = &geo.node(grp).unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].label.as_str(), rows[0].value.as_str()), ("Brightness", "-0.5 EV"));
    let n = geo.node(grp).unwrap();
    assert!(!n.input_tab && !n.output_tab && n.mode.is_none(), "a group box has no tabs and no mode badge");
    assert!(n.members.contains(&e), "the group's timing adds up its members");
}

#[test]
fn which_parameters_can_become_inputs_and_which_channels_outputs() {
    let mut g = Graph::new();
    let e = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
    let f = g.add_node(NodeKind::Blur, [0.0, 200.0]);
    let s = g.add_node(NodeKind::Source, [0.0, 400.0]);
    let x = g.add_node(NodeKind::Export, [0.0, 600.0]);
    assert_eq!(addable_inputs(g.node(e).unwrap()), vec![("ev", "Exposure")]);
    assert_eq!(addable_inputs(g.node(f).unwrap()).iter().map(|(p, _)| *p).collect::<Vec<_>>(), ["radius", "direction"]);
    assert_eq!(addable_inputs(g.node(f).unwrap())[1].1, "Direction (hue)");
    assert!(addable_inputs(g.node(s).unwrap()).is_empty());
    assert!(has_input_tab(NodeKind::DevelopTone) && has_input_tab(NodeKind::Sharpen) && has_input_tab(NodeKind::PointCurve));
    assert!(!has_input_tab(NodeKind::Source) && !has_input_tab(NodeKind::Export) && !has_input_tab(NodeKind::Group));
    assert_eq!(addable_outputs(g.node(e).unwrap()), OUTPUT_ALIASES.to_vec());
    assert!(addable_outputs(g.node(x).unwrap()).is_empty(), "Export has no image output");
    g.expose_parameter(f, "radius", rawgraph_core::PortType::Images).unwrap();
    assert_eq!(addable_inputs(g.node(f).unwrap()).len(), 1, "an exposed parameter is not offered again");
    g.expose_output(e, 0, "G").unwrap();
    assert!(!addable_outputs(g.node(e).unwrap()).contains(&"G"));
}

#[test]
fn an_exposed_input_port_sits_on_its_parameter_row_and_a_removed_one_vanishes() {
    let (mut g, _, b) = chain();
    let port = g.expose_parameter(b, "ev", rawgraph_core::PortType::Images).unwrap();
    let geo = Geometry::from_graph(&g, None, &[]);
    let n = geo.node(b).unwrap();
    let rows_top = TITLE_H + BODY_GAP + n.port_rows as f32 * ROW_H;
    assert!(near(n.port(false, port)[1] - n.pos[1], rows_top + PARAM_H / 2.0), "centred on the first parameter row");
    assert_eq!(n.rows[0].label, "Exposure");
    assert_eq!(n.in_labels[port], "", "the row names the input, no port label beside it");
    assert_eq!(geo.hit(&ID, n.port(false, port)), Hit::Port { node: b, port, output: false });
    // An output alias takes the next port row on the right.
    let out = g.expose_output(b, 0, "Luma").unwrap();
    let geo = Geometry::from_graph(&g, None, &[]);
    let n = geo.node(b).unwrap();
    assert_eq!(n.port_rows, 2);
    assert!(near(n.port(true, out)[1] - n.pos[1], TITLE_H + BODY_GAP + 1.5 * ROW_H));
    // A removed input leaves a hole in the port numbers but is neither drawn nor hit.
    let drawn = |g: &Graph| GraphUi { geo: Geometry::from_graph(g, None, &[]), ..GraphUi::default() }.visuals().ports.len();
    let before = drawn(&g);
    assert!(g.remove_exposed_input(b, port));
    let geo = Geometry::from_graph(&g, None, &[]);
    let n = geo.node(b).unwrap();
    assert!(n.port_opt(false, port).is_none());
    assert_eq!(drawn(&g), before - 1);
}

#[test]
fn badges_follow_mode_count_zoom_and_group_membership() {
    let (mut g, a, b) = chain();
    let geo = Geometry::from_graph(&g, None, &[]);
    let n = geo.node(b).unwrap();
    assert_eq!(n.mode, Some(rawgraph_core::Mode::All));
    let t = title_layout(n, 1.0);
    assert_eq!(t.input, Some(TAB_INSET), "Add Input tab at the left");
    assert_eq!(t.output, Some(NODE_W - TAB_INSET - TAB_SIZE), "Add Output tab at the far right");
    assert_eq!(t.mode, Some(NODE_W - TAB_INSET - 2.0 * TAB_SIZE - TITLE_GAP), "the mode badge left of it");
    assert!(t.count.is_none() && t.warning.is_none());
    assert!(t.text.0 >= TAB_INSET + TAB_SIZE && t.text.1 <= t.mode.unwrap());
    assert!(title_layout(n, 0.45).mode.is_none(), "badges leave out at small zoom; the tabs stay");
    assert!(title_layout(n, 0.45).input.is_some());
    // Individual mode with own values on two images: I badge and a count of 2.
    {
        let node = g.node_mut(b).unwrap();
        node.mode = rawgraph_core::Mode::Individual;
        node.set_param("ev", ImageId(3), 1.0);
        node.set_param("ev", ImageId(4), 1.0);
    }
    let geo = Geometry::from_graph(&g, None, &[]);
    let n = geo.node(b).unwrap();
    assert_eq!((n.mode, n.own_count), (Some(rawgraph_core::Mode::Individual), 2));
    let t = title_layout(n, 1.0);
    let (cx, cw) = t.count.unwrap();
    assert!(near(cw, count_width(2)) && cx + cw <= t.mode.unwrap());
    let mid = [n.pos[0] + cx + cw / 2.0, n.pos[1] + TITLE_H / 2.0];
    assert_eq!(n.tip_at(mid, 1.0), count_tip(2));
    let on_mode = [n.pos[0] + t.mode.unwrap() + 4.0, n.pos[1] + TITLE_H / 2.0];
    assert_eq!(n.tip_at(on_mode, 1.0), mode_tip(rawgraph_core::Mode::Individual));
    // The tabs are hit as tabs, not as the box.
    let on_in = [n.pos[0] + TAB_INSET + 4.0, n.pos[1] + TITLE_H / 2.0];
    assert_eq!(geo.tab_at(&ID, on_in), Some((b, false)));
    let on_out = [n.pos[0] + t.output.unwrap() + 4.0, n.pos[1] + TITLE_H / 2.0];
    assert_eq!(geo.tab_at(&ID, on_out), Some((b, true)));
    assert_eq!(geo.tab_at(&ID, [n.pos[0] + 80.0, n.pos[1] + TITLE_H / 2.0]), None);
    // A Source has settings, so it shows the badge too (as in egui); inside a group no node has one.
    assert_eq!(geo.node(a).unwrap().mode, Some(rawgraph_core::Mode::All));
    let grp = g.group_nodes(&[b], "G").unwrap();
    let inside = Geometry::from_graph(&g, Some(grp), &[]);
    assert!(inside.node(b).unwrap().mode.is_none(), "an inner node shows no mode badge");
}

#[test]
fn warnings_map_to_the_visible_box_and_join_lines() {
    let mut g = Graph::new();
    let s = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let x = g.add_node(NodeKind::Export, [300.0, 0.0]);
    let y = g.add_node(NodeKind::Export, [300.0, 200.0]);
    g.connect(s, x, 0).unwrap();
    let top = issue_map(&g, None);
    assert!(top.get(&x).is_some_and(|t| t.contains("no output folder")), "{top:?}");
    assert!(top.get(&y).is_some_and(|t| t.lines().count() == 2), "unconnected and no folder: two lines {top:?}");
    assert!(!top.contains_key(&s));
    let grp = g.group_nodes(&[x], "Out").unwrap();
    let top = issue_map(&g, None);
    let on_group = top.get(&grp).expect("the issue inside shows on the group box");
    assert!(on_group.starts_with("Inside the group, Export: "), "{on_group}");
    assert!(!top.contains_key(&x), "the inner node is not visible at the top level");
    let inside = issue_map(&g, Some(grp));
    assert!(inside.get(&x).is_some_and(|t| !t.starts_with("Inside")), "inside the open group the node shows its own");
    assert!(!inside.contains_key(&y), "issues outside the open group are left out");
    // The badge sits in the title bar and its hover text is the message.
    let geo = Geometry::from_graph(&g, None, &[]);
    let n = geo.node(grp).unwrap();
    let t = title_layout(n, 1.0);
    let w = t.warning.expect("warning badge");
    assert_eq!(n.tip_at([n.pos[0] + w + TAB_SIZE / 2.0, n.pos[1] + TITLE_H / 2.0], 1.0), *on_group);
    assert!(title_layout(n, 0.4).warning.is_none());
}

#[test]
fn timing_pills_add_up_group_members_and_colour_by_share() {
    use rawgraph_engine::NodeTiming;
    use std::time::Duration;
    let t = |n: u64, ms: u64, computed: u64, hits: u64| NodeTiming { node: NodeId(n), cpu: Duration::from_millis(ms), computed, cache_hits: hits };
    let timings = NodeTimings::new(&[t(1, 60, 1, 0), t(2, 30, 1, 0), t(3, 10, 1, 0), t(4, 0, 0, 3)], false);
    let p = timings.pill(&[NodeId(1)]).unwrap();
    assert_eq!((p.text.as_str(), p.level), ("60 ms", 3), "60 % of the preview: red");
    assert_eq!(timings.pill(&[NodeId(2)]).unwrap().level, 2, "30 %: amber");
    let small = timings.pill(&[NodeId(3)]).unwrap();
    assert_eq!((small.text.as_str(), small.level), ("10 ms", 1));
    assert_eq!(timings.pill(&[NodeId(4)]).unwrap().text, "cached");
    assert_eq!(timings.pill(&[NodeId(4)]).unwrap().level, 0);
    assert!(timings.pill(&[NodeId(9)]).is_none(), "not evaluated: no pill");
    let group = timings.pill(&[NodeId(99), NodeId(2), NodeId(3)]).unwrap();
    assert_eq!(group.text, "40 ms", "a group box adds up its members");
    assert!(NodeTimings::new(&[t(1, 5, 1, 0)], true).pill(&[NodeId(1)]).unwrap().tip.contains("GPU"));
    // The canvas only shows pills while the toggle is on.
    let (g, a, _) = chain();
    let mut ui = GraphUi { inter: Interaction::with_view(ID), ..GraphUi::default() };
    ui.rebuild(&g);
    ui.timings = Some(NodeTimings::new(&[NodeTiming { node: a, cpu: Duration::from_micros(1500), computed: 1, cache_hits: 0 }], false));
    assert!(ui.visuals().nodes.iter().all(|n| n.pill.is_empty()), "toggle off");
    ui.timing_on = true;
    let v = ui.visuals();
    let pill = v.nodes.iter().find(|n| !n.pill.is_empty()).unwrap();
    assert_eq!(pill.pill, "1.5 ms");
    let n = ui.geo.node(a).unwrap();
    let s = n.size();
    let under = [n.pos[0] + s[0] - 5.0, n.pos[1] + s[1] + PILL_GAP + PILL_H / 2.0];
    assert!(ui.tip_at(under).contains("exclusive CPU time"));
}

#[test]
fn param_text_uses_units_signs_and_choices() {
    let ev = NodeKind::Exposure.param_spec("ev").unwrap();
    assert_eq!(param_text(ev, 1.5), "+1.5 EV");
    assert_eq!(param_text(ev, -0.25), "-0.25 EV");
    assert_eq!(param_text(ev, 0.0), "0 EV");
    let mode = NodeKind::Exposure.param_spec("ev_mode").unwrap();
    assert_eq!(param_text(mode, 1.0), "Capture correction");
}
