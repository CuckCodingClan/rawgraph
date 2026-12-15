//! Structure of migrated graphs: one format-2 graph per old mask kind and per old mask port,
//! written by hand from the old schema.

use serde_json::{json, Value};

use crate::*;
use crate::graph::SPLIT_UNMATCHED_PORT;

const A: ImageId = ImageId(1);

fn node(id: u64, kind: &str, all: Value) -> Value {
    json!({"id": id, "kind": kind, "mode": "All", "all": all, "individual": {}, "pos": [id as f64 * 100.0, 0.0]})
}

fn with(mut n: Value, key: &str, v: Value) -> Value {
    n[key] = v;
    n
}

/// (from, from_port, to, to_port)
fn doc_v(version: u32, nodes: Vec<Value>, edges: &[(u64, u64, u64, u64)]) -> String {
    let next = nodes.iter().map(|n| n["id"].as_u64().unwrap()).max().unwrap_or(0) + 1;
    let nodes: serde_json::Map<String, Value> = nodes.into_iter().map(|n| (n["id"].to_string(), n)).collect();
    let edges: Vec<Value> = edges
        .iter()
        .map(|&(f, fp, t, tp)| {
            let mut e = json!({"from": f, "to": t, "to_port": tp});
            if fp != 0 {
                e["from_port"] = json!(fp);
            }
            e
        })
        .collect();
    json!({"format_version": version, "nodes": nodes, "edges": edges, "next_id": next}).to_string()
}

fn doc(nodes: Vec<Value>, edges: &[(u64, u64, u64, u64)]) -> String {
    doc_v(2, nodes, edges)
}

fn load(text: &str) -> (Graph, Vec<String>) {
    let (g, notes) = Graph::from_json_with_notes(text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    assert_eq!(g.to_json().matches(format!("\"format_version\": {}", crate::GRAPH_FORMAT_VERSION).as_str()).count(), 1, "saved as the current format");
    (g, notes)
}

fn n(g: &Graph, id: u64) -> &Node {
    g.node(NodeId(id)).unwrap_or_else(|| panic!("node {id} is gone"))
}

fn has_edge(g: &Graph, from: u64, to: u64, to_port: usize) -> bool {
    g.edges().iter().any(|e| e.from == NodeId(from) && e.to == NodeId(to) && e.to_port == to_port)
}

fn exposed(g: &Graph, id: u64) -> Vec<String> {
    n(g, id).exposed_inputs().iter().flatten().map(|e| e.parameter.clone()).collect()
}

/// Source -> consumer -> Output with the given mask nodes and extra edges.
fn consumer_doc(consumer: &str, params: Value, masks: Vec<Value>, edges: &[(u64, u64, u64, u64)]) -> String {
    let mut nodes = vec![node(1, "Source", json!({})), node(2, consumer, params), node(9, "Output", json!({}))];
    nodes.extend(masks);
    let mut all = vec![(1, 0, 2, 0), (2, 0, 9, 0)];
    all.extend_from_slice(edges);
    doc(nodes, &all)
}

#[test]
fn catalog_migrates_capture_ev_values_and_derived_exposure() {
    let mut capture = node(2, "CaptureEv", json!({"delta": 1.25}));
    capture["mode"] = json!("Individual");
    capture["individual"] = json!({"1": {"delta": -0.75}});
    let text = doc_v(6, vec![node(1, "Source", json!({})), capture, node(3, "Output", json!({}))], &[(1, 0, 2, 0), (2, 0, 3, 0)]);
    let (mut g, notes) = load(&text);
    assert_eq!(n(&g, 2).kind, NodeKind::Exposure);
    assert_eq!(n(&g, 2).choice("ev_mode", A), 1);
    assert_eq!(n(&g, 2).choice("ev_mode", ImageId(2)), 1);
    assert_eq!(n(&g, 2).param("ev", A), -0.75);
    assert_eq!(g.capture_ev_delta(NodeId(3), A), -0.75);
    assert_eq!(g.capture_ev_delta(NodeId(3), ImageId(2)), 1.25);
    assert_eq!(notes, ["Node 2 \"Capture EV\" became \"Exposure\" (Capture correction)"]);
    assert_eq!(g.expose_parameter(NodeId(2), "ev", PortType::Images).unwrap(), 1);
}

#[test]
fn catalog_migrates_capture_ev_subgraph_publication() {
    let mut doc = json!({"format_version": 5, "nodes": [
        {"kind": "CaptureEv", "all": {"delta": 2.0}},
        {"kind": "Group", "group": {"published": [{"node": 0, "param": "delta"}]}}
    ]});
    let notes = crate::migrate::migrate_subgraph(&mut doc).unwrap();
    assert_eq!(doc["nodes"][0]["all"]["ev"], 2.0);
    assert_eq!(doc["nodes"][1]["group"]["published"][0]["param"], "ev");
    assert_eq!(notes, ["Node 0 \"Capture EV\" became \"Exposure\" (Capture correction)"]);
}

#[test]
fn catalog_migrates_presence_all_individual_and_input() {
    let mut presence = node(2, "Saturation", json!({"vibrance": 0.4, "amount": 1.5}));
    presence["mode"] = json!("Individual");
    presence["individual"] = json!({"1": {"amount": 0.7}});
    presence["exposed_inputs"] = json!([{"parameter": "amount", "ty": "Images"}]);
    let text = doc_v(6, vec![node(1, "Source", json!({})), presence, node(3, "Output", json!({}))], &[(1, 0, 2, 0), (2, 0, 3, 0)]);
    let (g, notes) = load(&text);
    let colour = n(&g, 2);
    assert_eq!(colour.kind, NodeKind::HueSaturation);
    assert_eq!(colour.param("vibrance", A), 0.4);
    assert_eq!(colour.param("saturation", A), 0.7);
    assert_eq!(colour.param("saturation", ImageId(2)), 1.5);
    assert_eq!(exposed(&g, 2), ["saturation"]);
    assert_eq!(notes, ["Node 2 \"Presence\" became \"Colour\""]);
}

#[test]
fn catalog_migrates_published_presence_parameter() {
    let mut g = Graph::new();
    let colour = g.add_node(NodeKind::HueSaturation, [0.0, 0.0]);
    let group = g.group_nodes(&[colour], "Group").unwrap();
    g.publish_param(group, colour, "saturation", Some("Saturation")).unwrap();
    let mut doc: Value = serde_json::from_str(&g.to_json()).unwrap();
    doc["format_version"] = json!(6);
    doc["nodes"][colour.0.to_string()]["kind"] = json!("Saturation");
    doc["nodes"][group.0.to_string()]["group"]["published"][0]["param"] = json!("amount");
    let (loaded, notes) = load(&doc.to_string());
    let published = &loaded.node(group).unwrap().group().unwrap().published[0];
    assert_eq!(published.param.as_deref(), Some("saturation"));
    assert_eq!(published.label, "Saturation");
    assert_eq!(notes, [format!("Node {} \"Presence\" became \"Colour\"", colour.0)]);
}

#[test]
fn catalog_migrates_subgraph_group_publication() {
    let mut g = Graph::new();
    let colour = g.add_node(NodeKind::HueSaturation, [0.0, 0.0]);
    let group = g.group_nodes(&[colour], "Group").unwrap();
    g.publish_param(group, colour, "saturation", Some("Saturation")).unwrap();
    let sub = g.extract_subgraph(&[group]);
    let mut doc: Value = serde_json::from_str(&sub.to_json()).unwrap();
    doc["format_version"] = json!(5);
    let nodes = doc["nodes"].as_array_mut().unwrap();
    let index = nodes.iter().position(|n| n["kind"] == "HueSaturation").unwrap();
    nodes[index]["kind"] = json!("Saturation");
    for node in nodes.iter_mut() {
        if let Some(entries) = node.get_mut("group").and_then(|g| g.get_mut("published")).and_then(Value::as_array_mut) {
            for entry in entries { entry["param"] = json!("amount"); }
        }
    }
    let (loaded, notes) = Subgraph::from_json_with_notes(&doc.to_string()).unwrap();
    assert_eq!(notes.len(), 1);
    let mut target = Graph::new();
    let ids = target.insert_subgraph(&loaded, [0.0, 0.0]);
    let published = &target.node(ids[0]).unwrap().group().unwrap().published[0];
    assert_eq!(published.param.as_deref(), Some("saturation"));
}

#[test]
fn catalog_migrates_relative_white_balance_individual_values() {
    let mut wb = node(2, "WhiteBalance", json!({"temp": 40.0, "tint": -20.0}));
    wb["mode"] = json!("Individual");
    wb["individual"] = json!({"1": {"tint": 30.0}});
    let text = doc_v(6, vec![node(1, "Source", json!({})), wb, node(3, "Output", json!({}))], &[(1, 0, 2, 0), (2, 0, 3, 0)]);
    let (g, notes) = load(&text);
    let wb = n(&g, 2);
    assert_eq!(wb.kind, NodeKind::Develop);
    assert!(wb.toggle("wb_relative", A));
    assert_eq!(wb.param("shift_temp", A), 40.0);
    assert_eq!(wb.param("shift_tint", A), 30.0);
    assert_eq!(wb.param("shift_tint", ImageId(2)), -20.0);
    assert!(notes.iter().any(|n| n == "Node 2 \"WB Shift (relative)\" became \"White Balance\" (Relative)"));
    assert!(has_edge(&g, 1, 2, 0) && has_edge(&g, 2, 3, 0));
}

#[test]
fn catalog_migrates_timelapse_source_graph_and_subgraph() {
    let source = with(node(1, "TimelapseSource", json!({"subfolders": 0.0})), "data", json!({"Folder": "C:/photos"}));
    let text = doc_v(6, vec![source, node(2, "Timelapse", json!({}))], &[(1, 0, 2, 0)]);
    let (g, notes) = load(&text);
    assert_eq!(n(&g, 1).kind, NodeKind::Source);
    assert_eq!(n(&g, 1).choice("order", A), 1);
    assert!(!n(&g, 1).toggle("subfolders", A));
    assert_eq!(n(&g, 1).data(A), Some(&NodeData::Folder("C:/photos".into())));
    assert!(has_edge(&g, 1, 2, 0));
    assert_eq!(notes, ["Node 1 \"Timelapse Source\" became \"Source\" (order: capture time)"]);
    let (again, notes) = load(&g.to_json());
    assert!(notes.is_empty());
    assert_eq!(n(&again, 1).choice("order", A), 1);

    let mut doc = json!({"format_version": 5, "nodes": [{"kind": "TimelapseSource", "all": {"subfolders": 0}, "data": {"Folder": "C:/photos"}}]});
    let notes = crate::migrate::migrate_subgraph(&mut doc).unwrap();
    assert_eq!(doc["nodes"][0]["kind"], "Source");
    assert_eq!(doc["nodes"][0]["all"]["order"], 1.0);
    assert_eq!(doc["nodes"][0]["all"]["subfolders"], 0);
    assert_eq!(doc["nodes"][0]["data"]["Folder"], "C:/photos");
    assert_eq!(notes, ["Node 0 \"Timelapse Source\" became \"Source\" (order: capture time)"]);
}

#[test]
fn catalog_migrates_parametric_curve_with_individual_and_exposure() {
    let mut curve = node(2, "ToneCurve", json!({"shadows": 0.4, "darks": -0.2, "lights": 0.1, "highlights": -0.3}));
    curve["mode"] = json!("Individual");
    curve["individual"] = json!({"1": {"darks": 0.7}});
    curve["exposed_inputs"] = json!([{"parameter": "shadows", "ty": "Images"}]);
    let text = doc_v(6, vec![node(1, "Source", json!({})), curve, node(3, "Output", json!({}))], &[(1, 0, 2, 0), (2, 0, 3, 0)]);
    let (g, notes) = load(&text);
    let c = n(&g, 2);
    assert_eq!(c.kind, NodeKind::PointCurve);
    assert_eq!(c.choice("curve_mode", A), 1);
    assert_eq!(c.param("shadows", A), 0.4);
    assert_eq!(c.param("darks", A), 0.7);
    assert_eq!(c.param("darks", ImageId(2)), -0.2);
    assert_eq!(exposed(&g, 2), ["shadows"]);
    assert!(has_edge(&g, 1, 2, 0) && has_edge(&g, 2, 3, 0));
    assert_eq!(notes, ["Node 2 \"Parametric Curve\" became \"Curves\" (Parametric tab)"]);
}

#[test]
fn catalog_migrates_wb_subgraph_publications() {
    let mut doc = json!({"format_version": 5, "nodes": [
        {"kind": "WhiteBalance", "all": {"temp": 12.0, "tint": -8.0}},
        {"kind": "Group", "group": {"published": [
            {"node": 0, "param": "temp"}, {"node": 0, "param": "tint"}
        ]}}
    ]});
    let notes = crate::migrate::migrate_subgraph(&mut doc).unwrap();
    assert_eq!(doc["nodes"][0]["all"]["shift_temp"], 12.0);
    assert_eq!(doc["nodes"][0]["all"]["shift_tint"], -8.0);
    assert_eq!(doc["nodes"][1]["group"]["published"][0]["param"], "shift_temp");
    assert_eq!(doc["nodes"][1]["group"]["published"][1]["param"], "shift_tint");
    assert_eq!(notes, ["Node 0 \"WB Shift (relative)\" became \"White Balance\" (Relative)"]);
}

#[test]
fn catalog_migrates_subgraph_array_and_preserves_group_publications() {
    let mut doc = json!({"format_version": 5, "nodes": [
        {"kind": "ToneCurve", "all": {"lights": 0.3}, "individual": {"1": {"lights": -0.5}}},
        {"kind": "Group", "group": {"published": [{"label": "Lights", "node": 0, "param": "lights"}]}}
    ]});
    let notes = crate::migrate::migrate_subgraph(&mut doc).unwrap();
    assert_eq!(doc["nodes"][0]["kind"], "PointCurve");
    assert_eq!(doc["nodes"][0]["all"]["curve_mode"], 1.0);
    assert_eq!(doc["nodes"][0]["individual"]["1"]["lights"], -0.5);
    assert_eq!(doc["nodes"][1]["group"]["published"][0]["param"], "lights");
    assert_eq!(notes, ["Node 0 \"Parametric Curve\" became \"Curves\" (Parametric tab)"]);
}

#[test]
fn gradient_mask_becomes_a_linear_data_generator_on_the_consumers_frame() {
    let mask = node(3, "GradientMask", json!({"angle": 30.0, "center": 0.4, "width": 0.6}));
    let (g, notes) = load(&consumer_doc("Exposure", json!({"ev": 1.0}), vec![mask], &[(3, 0, 2, 1)]));
    assert!(notes.is_empty(), "{notes:?}");
    let gen = n(&g, 3);
    assert_eq!(gen.kind, NodeKind::Generator);
    assert_eq!(gen.choice("gradient_style", A), 0);
    assert_eq!(gen.choice("output", A), 1, "Data");
    assert_eq!(gen.param("gradient_angle", A), 30.0);
    assert!((gen.param("gradient_scale", A) - 60.0).abs() < 1e-4);
    // The origin sits on the gradient axis: the old centre 0.4 is 0.1 before the middle.
    let (s, c) = 30f32.to_radians().sin_cos();
    assert!((gen.param("gradient_center_x", A) - (0.5 + (0.4 - 0.5) * c) * 100.0).abs() < 1e-3);
    assert!((gen.param("gradient_center_y", A) - (0.5 + (0.4 - 0.5) * s) * 100.0).abs() < 1e-3);
    assert_eq!(exposed(&g, 2), ["ev"]);
    assert!(has_edge(&g, 3, 2, 1), "the mask feeds the exposed Exposure input");
    assert!(has_edge(&g, 1, 3, 0), "the generator takes the frame the Exposure sees");
    assert!(g.validate().is_empty(), "{:?}", g.validate());
}

#[test]
fn gradient_angles_above_180_wrap_and_a_hard_edge_is_reported() {
    let mask = node(3, "GradientMask", json!({"angle": 270.0, "width": 0.0}));
    let (g, notes) = load(&consumer_doc("Exposure", json!({}), vec![mask], &[(3, 0, 2, 1)]));
    assert_eq!(n(&g, 3).param("gradient_angle", A), -90.0);
    assert_eq!(n(&g, 3).param("gradient_scale", A), 1.0);
    assert!(notes.iter().any(|t| t.starts_with("Gradient Mask (node 3):") && t.contains("hard edge")), "{notes:?}");
}

#[test]
fn every_old_mask_port_becomes_an_exposed_input_of_the_same_parameter() {
    for (kind, port, param) in [
        ("Exposure", 1, "ev"),
        ("Contrast", 1, "amount"),
        ("Saturation", 1, "amount"),
        ("Sharpen", 1, "amount"),
        ("Blur", 1, "radius"),
        ("Blur", 2, "direction"),
    ] {
        // The direction input took an image, every other port a mask.
        let source = if param == "direction" { node(3, "Source", json!({})) } else { node(3, "GradientMask", json!({})) };
        let nodes = vec![node(1, "Source", json!({})), node(2, kind, json!({})), node(9, "Output", json!({})), source];
        let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (2, 0, 9, 0), (3, 0, 2, port)]));
        if kind == "Saturation" {
            assert_eq!(notes, ["Node 2 \"Presence\" became \"Colour\""]);
        } else if kind == "Sharpen" {
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(notes[0].contains("Sharpen"), "{notes:?}");
        } else {
            assert!(notes.is_empty(), "{kind} {param}: {notes:?}");
        }
        let expected = if kind == "Saturation" { "saturation" } else { param };
        assert_eq!(exposed(&g, 2), [expected], "{kind} port {port}");
        assert!(has_edge(&g, 3, 2, 1), "{kind} {param}: first exposed slot is port 1");
        assert!(g.validate().is_empty(), "{kind} {param}: {:?}", g.validate());
    }
}

#[test]
fn blur_radius_and_direction_get_separate_slots() {
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "Blur", json!({"radius": 20.0})),
        node(3, "GradientMask", json!({})),
        node(4, "Source", json!({})),
        node(9, "Output", json!({})),
    ];
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (3, 0, 2, 1), (4, 0, 2, 2), (2, 0, 9, 0)]));
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(exposed(&g, 2), ["radius", "direction"]);
    assert!(has_edge(&g, 3, 2, 1) && has_edge(&g, 4, 2, 2));
    assert_eq!(n(&g, 2).param("radius", A), 20.0);
}

#[test]
fn radial_mask_becomes_a_radial_generator_with_a_smooth_ramp() {
    let mask = node(3, "RadialMask", json!({"center_x": 0.3, "center_y": 0.6, "radius_x": 0.25, "radius_y": 0.25, "feather": 0.4}));
    let (g, notes) = load(&consumer_doc("Exposure", json!({}), vec![mask], &[(3, 0, 2, 1)]));
    assert!(notes.is_empty(), "{notes:?}");
    let gen = n(&g, 3);
    assert_eq!((gen.kind, gen.choice("gradient_style", A), gen.choice("ramp_interpolation", A)), (NodeKind::Generator, 1, 1));
    assert!((gen.param("gradient_scale", A) - 50.0).abs() < 1e-3, "scale is the diameter in percent");
    assert!((gen.param("gradient_center_x", A) - 30.0).abs() < 1e-3 && (gen.param("gradient_center_y", A) - 60.0).abs() < 1e-3);
    let Some(NodeData::GradientRamp(ramp)) = gen.data(A) else { panic!("ramp data") };
    let positions: Vec<f32> = ramp.colors.iter().map(|c| c.position).collect();
    assert!((positions[1] - 0.6).abs() < 1e-5 && positions.len() == 3, "{positions:?}");
    assert_eq!((ramp.colors[0].color, ramp.colors[2].color), ([1.0; 3], [0.0; 3]));
    // Inverted: the colours swap.
    let mask = node(3, "RadialMask", json!({"invert": 1.0}));
    let (g, _) = load(&consumer_doc("Exposure", json!({}), vec![mask], &[(3, 0, 2, 1)]));
    let Some(NodeData::GradientRamp(ramp)) = n(&g, 3).data(A) else { panic!("ramp data") };
    assert_eq!(ramp.colors[0].color, [0.0; 3]);
}

#[test]
fn unequal_radial_radii_map_onto_the_frame_relative_axes_and_the_angle_is_reported() {
    let mask = node(3, "RadialMask", json!({"radius_x": 0.4, "radius_y": 0.1, "angle": 45.0}));
    let (g, notes) = load(&consumer_doc("Exposure", json!({}), vec![mask], &[(3, 0, 2, 1)]));
    let gen = n(&g, 3);
    assert!((gen.param("gradient_scale", A) - 80.0).abs() < 1e-3 && (gen.param("gradient_scale_y", A) - 20.0).abs() < 1e-3, "diameters 2 * rx, 2 * ry");
    assert!(gen.toggle("gradient_frame_axes", A) && gen.param("gradient_angle", A) == 0.0);
    assert!(notes.len() == 1 && notes[0].starts_with("Radial Mask (node 3):") && notes[0].contains("angle is dropped"), "{notes:?}");
}

#[test]
fn brush_mask_becomes_draw_and_keeps_the_strokes_per_image() {
    let stroke = json!({"Strokes": [{"points": [[0.1, 0.1], [0.5, 0.5]], "radius": 0.05, "hardness": 0.5, "flow": 1.0, "erase": false}]});
    let mask = with(with(node(3, "BrushMask", json!({})), "mode", json!("Individual")), "individual_data", json!({"1": stroke.clone()}));
    let (g, notes) = load(&consumer_doc("Blur", json!({}), vec![mask], &[(3, 0, 2, 1)]));
    assert!(notes.is_empty(), "{notes:?}");
    let draw = n(&g, 3);
    assert_eq!((draw.kind, draw.mode), (NodeKind::Draw, Mode::Individual));
    assert!(matches!(draw.data(A), Some(NodeData::Strokes(s)) if s.len() == 1 && s[0].points.len() == 2));
    assert!(draw.data(ImageId(2)).is_none());
    assert!(has_edge(&g, 1, 3, 0), "Draw takes the frame, hence the photos, of the Filter");
    assert!(has_edge(&g, 3, 2, 1));
    assert_eq!(g.nodes().count(), 4);
}

#[test]
fn inverted_brush_mask_gets_an_inversion_curve() {
    let mask = with(node(3, "BrushMask", json!({"invert": 1.0})), "data", json!({"Strokes": []}));
    let (g, notes) = load(&consumer_doc("Exposure", json!({}), vec![mask], &[(3, 0, 2, 1)]));
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(n(&g, 3).kind, NodeKind::PointCurve, "the old id keeps the output");
    let draw = g.nodes().find(|x| x.kind == NodeKind::Draw).expect("a Draw node");
    assert!(has_edge(&g, draw.id.0, 3, 0) && has_edge(&g, 3, 2, 1) && has_edge(&g, 1, draw.id.0, 0));
    assert_eq!(draw.param("width", A), 1024.0, "Draw keeps only its own parameters");
    let entries = curve_set(n(&g, 3), A);
    assert_eq!(entries.iter().map(|e| e.channel).collect::<Vec<_>>(), [1, 2, 3]);
    let p = &entries[0].points;
    assert!(p[0][0] == 0.0 && p[0][1] > 0.84, "m = 0 becomes 1 (t = 0.847)");
    assert!(p.last().unwrap()[1] == 0.0, "m = 1 becomes 0");
}

#[test]
fn luminance_mask_becomes_luma_grey_plus_a_curve() {
    let mask = node(3, "LuminanceMask", json!({"low": 0.3, "high": 0.8, "feather": 0.2}));
    let nodes = vec![node(1, "Source", json!({})), node(2, "Exposure", json!({})), node(9, "Output", json!({})), mask];
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (2, 0, 9, 0), (1, 0, 3, 0), (3, 0, 2, 1)]));
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(n(&g, 3).kind, NodeKind::PointCurve);
    let bw = g.nodes().find(|x| x.kind == NodeKind::BlackWhite).expect("grey node");
    assert!((bw.param("green", A) - 0.674_081_8).abs() < 1e-6);
    assert!(has_edge(&g, 1, bw.id.0, 0) && has_edge(&g, bw.id.0, 3, 0) && has_edge(&g, 3, 2, 1));
    let entries = curve_set(n(&g, 3), A);
    assert_eq!(entries.len(), 3);
    assert!(entries[0].points.len() <= MAX_CURVE_POINTS_FOR_TESTS);
}

const MAX_CURVE_POINTS_FOR_TESTS: usize = 32;

#[test]
fn mask_adjust_becomes_rgb_curves_and_a_neutral_adjust_is_an_empty_curve_set() {
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "Exposure", json!({})),
        node(9, "Output", json!({})),
        node(3, "GradientMask", json!({})),
        node(4, "MaskAdjust", json!({"low": 0.2, "high": 0.9, "gamma": 2.0, "invert": 1.0})),
        node(5, "MaskAdjust", json!({})),
    ];
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (2, 0, 9, 0), (3, 0, 4, 0), (4, 0, 5, 0), (5, 0, 2, 1)]));
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!((n(&g, 4).kind, n(&g, 5).kind), (NodeKind::PointCurve, NodeKind::PointCurve));
    assert!(has_edge(&g, 3, 4, 0) && has_edge(&g, 4, 5, 0) && has_edge(&g, 5, 2, 1));
    assert_eq!(curve_set(n(&g, 4), A).len(), 3);
    assert!(curve_set(n(&g, 5), A).is_empty(), "the default adjust does nothing");
    assert!(has_edge(&g, 1, 3, 0), "the chain's generator takes the consumer's frame");
}

fn combine_doc(mode: f32) -> String {
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "Exposure", json!({})),
        node(9, "Output", json!({})),
        node(3, "GradientMask", json!({})),
        node(4, "RadialMask", json!({})),
        node(5, "MaskCombine", json!({"mode": mode})),
    ];
    doc(nodes, &[(1, 0, 2, 0), (2, 0, 9, 0), (3, 0, 5, 0), (4, 0, 5, 1), (5, 0, 2, 1)])
}

#[test]
fn multiply_maximum_and_minimum_combine_become_one_layer() {
    for (mode, blend) in [(0.0, 3.0), (3.0, 7.0), (4.0, 6.0)] {
        let (g, notes) = load(&combine_doc(mode));
        assert!(notes.is_empty(), "{notes:?}");
        let layer = n(&g, 5);
        assert_eq!(layer.kind, NodeKind::Layer);
        assert_eq!((layer.param("l2_blend", A), layer.param("l2_fit", A)), (blend, 3.0), "mode {mode}");
        assert!(has_edge(&g, 3, 5, 0) && has_edge(&g, 4, 5, 1) && has_edge(&g, 5, 2, 1));
    }
}

#[test]
fn add_combine_is_clamped_to_one_behind_the_layer() {
    let (g, _) = load(&combine_doc(1.0));
    let layer = g.nodes().find(|x| x.kind == NodeKind::Layer).expect("the adding layer");
    assert_eq!(layer.param("l2_blend", A), 1.0);
    assert!(has_edge(&g, 3, layer.id.0, 0) && has_edge(&g, 4, layer.id.0, 1));
    assert_eq!(n(&g, 5).kind, NodeKind::PointCurve, "the old id keeps the output");
    assert!(has_edge(&g, layer.id.0, 5, 0) && has_edge(&g, 5, 2, 1));
    let entries = curve_set(n(&g, 5), A);
    assert_eq!(entries.len(), 3);
    let last = entries[0].points.last().unwrap();
    assert!(last[0] == 1.0 && last[1] < 0.85, "flat above a mask value of 1");
}

#[test]
fn subtract_combine_is_a_minus_min_a_b() {
    let (g, _) = load(&combine_doc(2.0));
    let helper = g.nodes().find(|x| x.kind == NodeKind::Layer && x.id.0 != 5).expect("the minimum layer");
    assert_eq!(helper.param("l2_blend", A), 6.0, "Darken");
    assert_eq!(n(&g, 5).param("l2_blend", A), 2.0, "Subtract");
    assert!(has_edge(&g, 3, helper.id.0, 0) && has_edge(&g, 4, helper.id.0, 1));
    assert!(has_edge(&g, 3, 5, 0) && has_edge(&g, helper.id.0, 5, 1) && has_edge(&g, 5, 2, 1));
}

#[test]
fn hue_mask_is_removed_and_the_slider_applies_everywhere() {
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "Saturation", json!({"amount": 1.5})),
        node(9, "Output", json!({})),
        node(3, "HueMask", json!({"hue": 30.0})),
        node(4, "MaskAdjust", json!({"invert": 1.0})),
    ];
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (2, 0, 9, 0), (1, 0, 3, 0), (3, 0, 4, 0), (4, 0, 2, 1)]));
    assert!(g.node(NodeId(3)).is_none() && g.node(NodeId(4)).is_none(), "the dependent adjust goes too");
    assert!(exposed(&g, 2).is_empty());
    assert_eq!(n(&g, 2).param("saturation", A), 1.5);
    assert!(notes.iter().any(|t| t.starts_with("Hue Mask (node 3):") && t.contains("no equivalent")), "{notes:?}");
    assert!(notes.iter().any(|t| t.starts_with("Mask Adjust (node 4):")), "{notes:?}");
    assert!(notes.iter().any(|t| t.starts_with("Saturation (node 2):") && t.contains("slider now applies everywhere")), "{notes:?}");
    assert!(g.validate().is_empty(), "{:?}", g.validate());
}

#[test]
fn mask_combine_with_a_removed_input_is_removed() {
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "Exposure", json!({})),
        node(9, "Output", json!({})),
        node(3, "GradientMask", json!({})),
        node(4, "HueMask", json!({})),
        node(5, "MaskCombine", json!({})),
    ];
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (2, 0, 9, 0), (1, 0, 4, 0), (3, 0, 5, 0), (4, 0, 5, 1), (5, 0, 2, 1)]));
    assert!(g.node(NodeId(5)).is_none() && g.node(NodeId(4)).is_none());
    assert!(g.node(NodeId(3)).is_some(), "an independent mask stays");
    assert!(notes.iter().any(|t| t.starts_with("Mask Combine (node 5):")), "{notes:?}");
}

#[test]
fn depth_estimate_and_normals_are_renamed() {
    // Depth Estimate feeds Normals (depth input) which has a height image too.
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "DepthEstimate", json!({})),
        node(3, "Normals", json!({"strength": 2.0})),
        node(4, "Normals", json!({"mode": 1.0, "strength": 3.0})),
        node(9, "Output", json!({})),
        node(8, "Output", json!({})),
    ];
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (2, 0, 3, 0), (1, 0, 4, 1), (3, 0, 9, 0), (4, 0, 8, 0)]));
    assert_eq!((n(&g, 2).kind, n(&g, 3).kind), (NodeKind::DepthMap, NodeKind::NormalMap));
    assert!(has_edge(&g, 2, 3, 0), "the depth input is the only input");
    assert!(has_edge(&g, 1, 4, 0), "the height image moves to port 0");
    assert_eq!((n(&g, 3).param("strength", A), n(&g, 4).param("strength", A)), (2.0, 3.0));
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn a_mask_node_feeding_a_depth_estimate_consumer_keeps_its_image_source_frame_rules() {
    // A depth map used as a control of Blur.
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "Blur", json!({})),
        node(3, "DepthEstimate", json!({})),
        node(9, "Output", json!({})),
    ];
    let (g, _) = load(&doc(nodes, &[(1, 0, 2, 0), (1, 0, 3, 0), (3, 0, 2, 1), (2, 0, 9, 0)]));
    assert_eq!(n(&g, 3).kind, NodeKind::DepthMap);
    assert_eq!(exposed(&g, 2), ["radius"]);
    assert!(has_edge(&g, 3, 2, 1) && has_edge(&g, 1, 3, 0));
    assert_eq!(g.edges().len(), 4, "no frame edge is added to a depth map");
}

#[test]
fn exposed_inputs_of_the_old_file_keep_their_wires_and_lose_the_mask_type() {
    let mut dev = node(2, "DevelopTone", json!({}));
    dev["exposed_inputs"] = json!([{"parameter": "highlights", "ty": "Mask"}, null, {"parameter": "blacks", "ty": "Images"}]);
    let nodes = vec![node(1, "Source", json!({})), dev, node(3, "GradientMask", json!({})), node(4, "Source", json!({})), node(9, "Output", json!({}))];
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (3, 0, 2, 1), (4, 0, 2, 3), (2, 0, 9, 0)]));
    assert_eq!(exposed(&g, 2), ["highlights", "blacks"]);
    assert!(has_edge(&g, 3, 2, 1) && has_edge(&g, 4, 2, 3));
    let _ = notes;
    assert!(g.validate().is_empty(), "{:?}", g.validate());
}

#[test]
fn an_old_exposed_blur_radius_sets_the_slider_to_its_maximum() {
    let mut blur = node(2, "Blur", json!({"radius": 12.0}));
    blur["exposed_inputs"] = json!([{"parameter": "radius", "ty": "Mask"}]);
    let nodes = vec![node(1, "Source", json!({})), blur, node(3, "RadialMask", json!({})), node(9, "Output", json!({}))];
    // Old ports: 0 image, 1 radius mask, 2 direction, 3 first exposed input.
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (3, 0, 2, 3), (2, 0, 9, 0)]));
    assert_eq!(n(&g, 2).param("radius", A), 1000.0, "the old exposed radius was the maximum");
    assert!(has_edge(&g, 3, 2, 1));
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn both_an_old_mask_port_and_an_exposed_input_keep_only_the_mask_port() {
    let mut exp = node(2, "Exposure", json!({}));
    exp["exposed_inputs"] = json!([{"parameter": "ev", "ty": "Images"}]);
    let nodes = vec![
        node(1, "Source", json!({})),
        exp,
        node(3, "GradientMask", json!({})),
        node(4, "RadialMask", json!({})),
        node(9, "Output", json!({})),
    ];
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (3, 0, 2, 1), (4, 0, 2, 2), (2, 0, 9, 0)]));
    assert_eq!(exposed(&g, 2), ["ev"]);
    assert!(has_edge(&g, 3, 2, 1) && !has_edge(&g, 4, 2, 1));
    assert!(notes.iter().any(|t| t.contains("connected twice")), "{notes:?}");
}

#[test]
fn per_image_values_of_old_mask_nodes_are_converted_per_image() {
    let mut mask = node(3, "GradientMask", json!({"angle": 0.0}));
    mask["mode"] = json!("Individual");
    mask["individual"] = json!({"2": {"angle": 180.0, "width": 1.0}});
    let (g, _) = load(&consumer_doc("Exposure", json!({}), vec![mask], &[(3, 0, 2, 1)]));
    let gen = n(&g, 3);
    assert_eq!(gen.mode, Mode::Individual);
    assert_eq!(gen.param("gradient_angle", ImageId(1)), 0.0);
    assert_eq!(gen.param("gradient_angle", ImageId(2)), 180.0);
    assert_eq!(gen.param("gradient_scale", ImageId(2)), 100.0);
    assert_eq!(gen.param("gradient_scale", ImageId(1)), 50.0);
}

#[test]
fn a_mask_shared_by_consumers_with_different_frames_is_copied_per_frame() {
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "Exposure", json!({})),
        node(3, "Transform", json!({"left": 0.1})),
        node(4, "Exposure", json!({})),
        node(5, "GradientMask", json!({"angle": 20.0})),
        node(9, "Output", json!({})),
        node(8, "Output", json!({})),
    ];
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (1, 0, 3, 0), (3, 0, 4, 0), (5, 0, 2, 1), (5, 0, 4, 1), (2, 0, 9, 0), (4, 0, 8, 0)]));
    assert!(has_edge(&g, 1, 5, 0), "the first consumer keeps the original");
    let clone = g.input_of(NodeId(4), 1).expect("the second Exposure has a mask").0;
    assert_ne!(clone, 5, "the second consumer has its own copy");
    assert!(has_edge(&g, 3, clone, 0), "the copy takes the second frame");
    assert_eq!(n(&g, clone).kind, NodeKind::Generator);
    assert_eq!(n(&g, clone).param("gradient_angle", A), 20.0);
    assert_eq!(g.nodes().filter(|x| x.kind == NodeKind::Generator).count(), 2);
    assert!(notes.iter().any(|t| t.starts_with("Gradient Mask (node 5):") && t.contains("copy was made")), "{notes:?}");
    assert!(g.validate().is_empty(), "{:?}", g.validate());
}

#[test]
fn a_shared_chain_and_the_strokes_of_a_shared_brush_are_copied_whole() {
    let stroke = json!({"Strokes": [{"points": [[0.1, 0.1]], "radius": 0.05, "hardness": 0.5, "flow": 1.0, "erase": false}]});
    let brush = with(with(node(6, "BrushMask", json!({})), "mode", json!("Individual")), "individual_data", json!({"1": stroke, "3": {"Strokes": []}}));
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "Exposure", json!({})),
        node(7, "Source", json!({})),
        node(4, "Exposure", json!({})),
        node(5, "GradientMask", json!({})),
        brush,
        node(10, "MaskCombine", json!({"mode": 0.0})),
        node(9, "Output", json!({})),
        node(8, "Output", json!({})),
    ];
    let (g, _) = load(&doc(
        nodes,
        &[(1, 0, 2, 0), (7, 0, 4, 0), (5, 0, 10, 0), (6, 0, 10, 1), (10, 0, 2, 1), (10, 0, 4, 1), (2, 0, 9, 0), (4, 0, 8, 0)],
    ));
    let copy = g.input_of(NodeId(4), 1).unwrap().0;
    assert_ne!(copy, 10);
    assert_eq!(n(&g, copy).kind, NodeKind::Layer);
    let inputs: Vec<NodeId> = (0..2).filter_map(|p| g.input_of(NodeId(copy), p)).collect();
    assert_eq!(inputs.len(), 2);
    let draws: Vec<&Node> = g.nodes().filter(|x| x.kind == NodeKind::Draw).collect();
    assert_eq!(draws.len(), 2);
    for d in draws {
        assert!(matches!(d.data(A), Some(NodeData::Strokes(s)) if s.len() == 1), "each copy keeps the strokes per photo");
        assert!(d.data(ImageId(3)).is_some());
        assert!(g.input_of(d.id, 0).is_some(), "and has a frame");
    }
    assert!(g.validate().is_empty(), "{:?}", g.validate());
}

#[test]
fn consumers_in_one_pixel_chain_share_one_mask_framed_by_the_chain_root() {
    // Exposure 2 takes its image from Exposure 3, which uses the same brush: both see the Source's frame.
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "Exposure", json!({})),
        node(3, "Exposure", json!({})),
        node(5, "BrushMask", json!({})),
        node(9, "Output", json!({})),
    ];
    let (g, notes) = load(&doc(nodes, &[(1, 0, 3, 0), (3, 0, 2, 0), (5, 0, 3, 1), (5, 0, 2, 1), (2, 0, 9, 0)]));
    assert!(has_edge(&g, 1, 5, 0), "the brush takes the frame of the chain's Source");
    assert!(!has_edge(&g, 3, 5, 0));
    assert_eq!(g.nodes().filter(|n| n.kind == NodeKind::Draw).count(), 1, "no copy for a pure pixel chain");
    assert!(!notes.iter().any(|t| t.contains("copy")), "{notes:?}");
    assert!(g.validate().is_empty(), "{:?}", g.validate());
}

#[test]
fn a_consumer_behind_a_crop_gets_its_own_copy_in_its_frame() {
    // Source -> Exposure 2 [brush] -> Crop 3 -> Exposure 4 [brush]: the old mask was drawn in each
    // consumer's frame; the cropped one cannot use the original (its frame depends on the mask).
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "Exposure", json!({})),
        node(3, "Transform", json!({"left": 0.3})),
        node(4, "Exposure", json!({})),
        node(5, "BrushMask", json!({})),
        node(9, "Output", json!({})),
    ];
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (2, 0, 3, 0), (3, 0, 4, 0), (5, 0, 2, 1), (5, 0, 4, 1), (4, 0, 9, 0)]));
    let draws: Vec<_> = g.nodes().filter(|n| n.kind == NodeKind::Draw).map(|n| n.id).collect();
    assert_eq!(draws.len(), 2, "{notes:?}");
    assert!(has_edge(&g, 1, 5, 0), "the original is framed by the Source");
    assert!(draws.iter().any(|d| g.input_of(*d, 0) == Some(rawgraph_core_id(3))), "the copy is framed by the crop");
    assert!(notes.iter().any(|t| t.contains("comes after the mask")), "{notes:?}");
    assert!(g.validate().is_empty(), "{:?}", g.validate());
}

fn rawgraph_core_id(n: u64) -> crate::NodeId {
    crate::NodeId(n)
}

#[test]
fn a_mask_that_only_feeds_a_normal_map_takes_the_frame_of_the_source() {
    let nodes = vec![node(1, "Source", json!({})), node(3, "GradientMask", json!({})), node(4, "Normals", json!({})), node(9, "Output", json!({}))];
    let (g, _) = load(&doc(nodes, &[(3, 0, 4, 0), (4, 0, 9, 0)]));
    assert!(has_edge(&g, 1, 3, 0));
    assert!(has_edge(&g, 3, 4, 0));
}

#[test]
fn a_radius_mask_and_an_exposed_radius_are_multiplied() {
    let mut blur = node(2, "Blur", json!({"radius": 12.0}));
    blur["exposed_inputs"] = json!([{"parameter": "radius", "ty": "Mask"}]);
    let nodes = vec![
        node(1, "Source", json!({})),
        blur,
        node(3, "GradientMask", json!({})),
        node(4, "RadialMask", json!({})),
        node(9, "Output", json!({})),
    ];
    // Old ports: 1 radius mask, 3 first exposed input.
    let (g, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (3, 0, 2, 1), (4, 0, 2, 3), (2, 0, 9, 0)]));
    assert_eq!(n(&g, 2).param("radius", A), 1000.0);
    let layer = g.input_of(NodeId(2), 1).unwrap();
    assert_eq!(n(&g, layer.0).kind, NodeKind::Layer);
    assert_eq!(n(&g, layer.0).param("l2_blend", A), 3.0, "Multiply");
    assert!(has_edge(&g, 3, layer.0, 0) && has_edge(&g, 4, layer.0, 1));
    assert!(notes.iter().any(|t| t.contains("multiplied")), "{notes:?}");
    assert!(g.validate().is_empty(), "{:?}", g.validate());
}

#[test]
fn an_exposure_with_both_inputs_says_that_the_result_differs() {
    let mut exp = node(2, "Exposure", json!({}));
    exp["exposed_inputs"] = json!([{"parameter": "ev", "ty": "Images"}]);
    let nodes = vec![node(1, "Source", json!({})), exp, node(3, "GradientMask", json!({})), node(4, "RadialMask", json!({})), node(9, "Output", json!({}))];
    let (_, notes) = load(&doc(nodes, &[(1, 0, 2, 0), (3, 0, 2, 1), (4, 0, 2, 2), (2, 0, 9, 0)]));
    assert!(notes.iter().any(|t| t.contains("connected twice") && t.contains("differs")), "{notes:?}");
}

#[test]
fn per_image_values_keep_only_what_differs_and_report_per_image_approximations() {
    let mut mask = node(3, "RadialMask", json!({"radius_x": 0.3, "radius_y": 0.3}));
    mask["mode"] = json!("Individual");
    mask["individual"] = json!({"2": {"radius_x": 0.4, "radius_y": 0.1, "angle": 30.0}});
    let (g, notes) = load(&consumer_doc("Exposure", json!({}), vec![mask], &[(3, 0, 2, 1)]));
    assert!(notes.iter().any(|t| t.starts_with("Radial Mask (node 3): image 2:") && t.contains("angle is dropped")), "{notes:?}");
    let v: Value = serde_json::from_str(&g.to_json()).unwrap();
    let image2 = v["nodes"]["3"]["individual"]["2"].as_object().expect("the override");
    assert!(image2.contains_key("gradient_scale") && !image2.contains_key("output") && !image2.contains_key("gradient_style"), "{image2:?}");
    assert!(v["nodes"]["3"].get("individual_data").is_none(), "the ramp is the same for every image");

    let mut mask = node(3, "GradientMask", json!({}));
    mask["mode"] = json!("Individual");
    mask["individual"] = json!({"2": {"width": 0.0}});
    let (g, notes) = load(&consumer_doc("Exposure", json!({}), vec![mask], &[(3, 0, 2, 1)]));
    assert!(notes.iter().any(|t| t.contains("image 2:") && t.contains("hard edge")), "{notes:?}");
    assert_eq!(n(&g, 3).param("gradient_scale", ImageId(2)), 1.0);
    assert_eq!(n(&g, 3).param("gradient_scale", ImageId(1)), 50.0);
}

#[test]
fn a_mask_is_never_wired_to_a_frame_that_depends_on_it() {
    // The second Exposure takes the first one's output, which already used the mask.
    let nodes = vec![
        node(1, "Source", json!({})),
        node(2, "Exposure", json!({})),
        node(3, "Exposure", json!({})),
        node(4, "BrushMask", json!({})),
        node(9, "Output", json!({})),
    ];
    let (g, _) = load(&doc(nodes, &[(1, 0, 2, 0), (2, 0, 3, 0), (4, 0, 2, 1), (4, 0, 3, 1), (3, 0, 9, 0)]));
    assert!(has_edge(&g, 1, 4, 0), "the first consumer's frame is used and that is upstream");
    assert!(!has_edge(&g, 2, 4, 0));
    assert!(g.validate().is_empty(), "{:?}", g.validate());
}

#[test]
fn version_1_fixture_loads_and_its_brush_mask_becomes_a_draw() {
    let text = include_str!("../tests/fixtures/graph_v1.json");
    let (g, notes) = load(text);
    assert!(notes.iter().all(|t| t.starts_with("Node 5")), "{notes:?}");
    assert_eq!(g.nodes().count(), 11);
    let draw = n(&g, 8);
    assert_eq!((draw.kind, draw.mode), (NodeKind::Draw, Mode::Individual));
    assert!(matches!(draw.data(A), Some(NodeData::Strokes(s)) if s.len() == 1));
    assert!(draw.data(ImageId(2)).is_none());
    assert_eq!(exposed(&g, 9), ["radius"]);
    assert!(has_edge(&g, 8, 9, 1) && has_edge(&g, 7, 8, 0), "the Merge feeding the Filter frames the Draw");
    assert_eq!(g.edges().len(), 12);
    assert_eq!(Graph::from_json(&g.to_json()), Ok(g));
}

#[test]
fn format_3_documents_keep_their_nodes_and_only_report_the_assumed_tone() {
    let (g, notes) = Graph::from_json_with_notes(include_str!("../tests/fixtures/graph_v3.json")).unwrap();
    assert!(notes.iter().all(|t| t.contains("assumed Legacy tone") || t.starts_with("Node 5")), "{notes:?}");
    assert_eq!(g.nodes().count(), 11);
}

#[test]
fn unusable_documents_still_fail_with_the_normal_error() {
    assert!(matches!(Graph::from_json_with_notes("[1]"), Err(GraphError::Parse(_))));
    let text = doc(vec![node(1, "Nope", json!({}))], &[]);
    assert!(matches!(Graph::from_json_with_notes(&text), Err(GraphError::Parse(m)) if m.contains("Nope")));
    let text = doc_v(1, vec![node(1, "Exposure", json!({"ev": 99.0}))], &[]);
    assert!(Graph::from_json_with_notes(&text).is_err(), "out-of-range parameters of kept nodes are still rejected");
}

// ---------------------------------------------------------------- sub-graphs

fn sub_node(kind: &str, all: Value) -> Value {
    json!({"kind": kind, "mode": "All", "all": all, "pos": [0.0, 0.0]})
}

#[test]
fn version_1_sub_graphs_with_masks_migrate_and_paste() {
    let text = json!({
        "format_version": 1,
        "nodes": [
            sub_node("Exposure", json!({"ev": 1.0})),
            sub_node("GradientMask", json!({"angle": 0.0})),
            sub_node("Saturation", json!({})),
            sub_node("HueMask", json!({}))
        ],
        "edges": [{"from": 1, "to": 0, "to_port": 1}, {"from": 3, "to": 2, "to_port": 1}]
    })
    .to_string();
    let (sub, notes) = Subgraph::from_json_with_notes(&text).unwrap();
    assert!(notes.iter().any(|t| t.starts_with("Hue Mask")), "{notes:?}");
    assert_eq!(sub.kinds(), vec![NodeKind::Exposure, NodeKind::Generator, NodeKind::HueSaturation]);
    let mut g = Graph::new();
    let ids = g.insert_subgraph(&sub, [0.0, 0.0]);
    assert_eq!(ids.len(), 3);
    assert_eq!(g.node(ids[0]).unwrap().exposed_inputs().iter().flatten().count(), 1);
    assert!(g.edges().iter().any(|e| e.from == ids[1] && e.to == ids[0] && e.to_port == 1));
    assert!(sub.to_json().contains(&format!("\"format_version\": {}", crate::graph::SUBGRAPH_FORMAT_VERSION)));
}

#[test]
fn format_2_sub_graphs_load_unchanged() {
    let mut g = Graph::new();
    let a = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
    let b = g.add_node(NodeKind::Generator, [0.0, 0.0]);
    g.expose_parameter(a, "ev", PortType::Images).unwrap();
    g.connect(b, a, 1).unwrap();
    let sub = g.extract_subgraph(&[a, b]);
    let (back, notes) = Subgraph::from_json_with_notes(&sub.to_json()).unwrap();
    assert!(notes.is_empty());
    assert_eq!(back, sub);
}

// ---------------------------------------------------------------- keywords (graph format 5)

fn meta_keywords(g: &Graph, id: u64, image: u64) -> bool {
    // Since graph 8 the old switches live in a Metadata node in front of the Export: the keywords are
    // written unless that node strips everything or excludes them. No Metadata node: written (the Export
    // has no switch since graph 11).
    let Some(meta) = g.nodes().find(|x| x.kind == NodeKind::Metadata && g.input_edge(NodeId(id), 0).map(|(f, _)| f) == Some(x.id)) else {
        return true;
    };
    match meta.data(ImageId(image)) {
        Some(NodeData::MetaEdits(e)) => !e.strip_all && e.get(&MetaKey::iptc("Keywords")) != Some(&FieldEdit::Exclude),
        _ => true,
    }
}

#[test]
fn old_exports_keep_their_metadata_choice_for_keywords() {
    let off = json!({"meta_camera": 0.0, "meta_exposure": 0.0, "meta_date": 0.0, "meta_author": 0.0, "meta_software": 0.0});
    let mut some = off.clone();
    some["meta_date"] = json!(1.0);
    let mut gps_only = off.clone();
    gps_only["meta_gps"] = json!(1.0);
    for (all, want, what) in [
        (json!({}), true, "defaults copy metadata"),
        (off.clone(), false, "all old toggles off"),
        (some, true, "one toggle on"),
        (gps_only, true, "GPS only still copied metadata"),
    ] {
        for version in [2, 4] {
            let text = doc_v(version, vec![node(1, "Source", json!({})), node(2, "Export", all.clone())], &[(1, 0, 2, 0)]);
            let (g, _) = load(&text);
            assert_eq!(meta_keywords(&g, 2, 1), want, "{what} (format {version})");
        }
    }
    // A per-image override that differs from the node-wide choice is carried over.
    let mut text: Value = serde_json::from_str(&doc_v(4, vec![node(1, "Source", json!({})), node(2, "Export", off)], &[(1, 0, 2, 0)])).unwrap();
    text["nodes"]["2"]["mode"] = json!("Individual");
    text["nodes"]["2"]["individual"] = json!({"7": {"meta_camera": 1.0}});
    let (g, _) = load(&text.to_string());
    assert!(!meta_keywords(&g, 2, 1));
    assert!(meta_keywords(&g, 2, 7));
    // Format 5 files are not touched: an absent toggle stays on.
    let off5 = json!({"meta_camera": 0.0, "meta_exposure": 0.0, "meta_date": 0.0, "meta_author": 0.0, "meta_software": 0.0});
    let (g, _) = load(&doc_v(5, vec![node(1, "Source", json!({})), node(2, "Export", off5)], &[(1, 0, 2, 0)]));
    assert!(meta_keywords(&g, 2, 1));
}

#[test]
fn old_sub_graph_exports_keep_their_metadata_choice_for_keywords() {
    for (all, want) in [(json!({}), true), (json!({"meta_camera": 0.0, "meta_exposure": 0.0, "meta_date": 0.0, "meta_author": 0.0, "meta_software": 0.0}), false)] {
        let text = json!({"format_version": 3, "nodes": [sub_node("Export", all.clone())], "edges": []}).to_string();
        let sub = Subgraph::from_json(&text).unwrap();
        let mut g = Graph::new();
        let ids = g.insert_subgraph(&sub, [0.0, 0.0]);
        let export = ids.iter().copied().find(|&i| g.node(i).unwrap().kind == NodeKind::Export).unwrap();
        assert_eq!(meta_keywords(&g, export.0, A.0), want, "{all}");
    }
}

#[test]
fn a_format_5_file_with_keyword_data_loads_and_saves_as_6() {
    // Keywords era (graph 5): the Export toggle is stored and must survive; the groups step only re-labels.
    let off5 = json!({"meta_camera": 0.0, "meta_exposure": 0.0, "meta_date": 0.0, "meta_author": 0.0, "meta_software": 0.0});
    let mut with_keywords = off5.clone();
    with_keywords["meta_keywords"] = json!(1.0);
    let text = doc_v(5, vec![node(1, "Source", json!({})), node(2, "Export", with_keywords)], &[(1, 0, 2, 0)]);
    let (g, notes) = load(&text);
    // The only note is the graph-8 step moving the (non-default) switches into a Metadata node; the graph-11
    // step finds that node upstream and only drops the switches.
    assert!(notes.len() == 1 && notes[0].contains("Metadata node"), "{notes:?}");
    assert!(meta_keywords(&g, 2, 1));
    assert!(g.to_json().contains("\"format_version\": 11"));
    // Sub-graph format 4 (keywords) becomes the current one.
    let sub = json!({"format_version": 4, "nodes": [sub_node("Export", json!({"meta_keywords": 1.0}))], "edges": []}).to_string();
    let sub = Subgraph::from_json(&sub).unwrap();
    assert!(sub.to_json().contains("\"format_version\": 10"));
}

#[test]
fn format_6_unaffected_graph_loads_without_notes_and_saves_as_current() {
    let text = doc_v(6, vec![node(1, "Source", json!({})), node(2, "Output", json!({}))], &[(1, 0, 2, 0)]);
    let (graph, notes) = load(&text);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(serde_json::from_str::<Value>(&graph.to_json()).unwrap()["format_version"], 11);
}

#[test]
fn a_build_before_groups_reports_this_format_as_newer() {
    // An older build refuses what this build (graph 11, sub-graph 10) writes: simulate the check
    // with the numbers, on the raw JSON before anything is parsed.
    assert_eq!((GRAPH_FORMAT_VERSION, crate::graph::SUBGRAPH_FORMAT_VERSION), (11, 10));
    let text = Graph::new().to_json().replace("\"format_version\": 11", "\"format_version\": 12");
    assert!(matches!(Graph::from_json(&text), Err(GraphError::UnsupportedVersion(12))));
    assert!(matches!(Graph::from_json_repaired(&text), Err(GraphError::UnsupportedVersion(12))));
    let sub = json!({"format_version": 11, "nodes": [], "edges": []}).to_string();
    assert_eq!(Subgraph::from_json(&sub), Err(GraphError::UnsupportedSubgraphVersion(11)));
}

// ---- Sharpen: Lightroom scales (graph 10 / sub-graph 9) ----

fn sharpen_doc(version: u32, all: Value) -> String {
    doc_v(version, vec![node(1, "Source", json!({})), node(2, "Sharpen", all), node(9, "Output", json!({}))], &[(1, 0, 2, 0), (2, 0, 9, 0)])
}

#[test]
fn an_old_sharpen_at_its_defaults_stays_an_identity() {
    // Old defaults (Amount 0): the new default 40 must not apply; the values are written explicitly.
    for all in [json!({}), json!({"radius": 0.15})] {
        let (g, notes) = load(&sharpen_doc(8, all));
        let s = n(&g, 2);
        assert_eq!((s.param("amount", A), s.param("masking", A)), (0.0, 0.0));
        assert!((s.param("radius", A) - 0.9).abs() < 1e-5, "0.15 per mille of a 24 MP file is 0.9 px");
        assert_eq!(s.param("detail", A), 33.0);
        assert!(notes.iter().any(|t| t.contains("Sharpen")), "{notes:?}");
    }
}

#[test]
fn an_old_sharpen_keeps_its_amount_radius_and_threshold_as_new_values() {
    // Old 0.6 is inside the new range (0.6 * 100 * 2 / 1.2 = 100); old 0.9 and above reach the clamp below.
    let (g, _) = load(&sharpen_doc(8, json!({"amount": 0.6, "radius": 0.3, "threshold": 0.25})));
    let s = n(&g, 2);
    assert!((s.param("amount", A) - 0.6 * 100.0 * 2.0 / 1.2).abs() < 1e-3, "{}", s.param("amount", A));
    assert!((s.param("radius", A) - 1.8).abs() < 1e-5);
    assert!((s.param("masking", A) - 25.0).abs() < 1e-4);
    // Out of the new ranges: clamped.
    let (g, _) = load(&sharpen_doc(8, json!({"amount": 3.0, "radius": 2.0})));
    assert_eq!((n(&g, 2).param("amount", A), n(&g, 2).param("radius", A)), (150.0, 3.0));
    // Per-image values are converted too, and only the ones that exist.
    let mut doc: Value = serde_json::from_str(&sharpen_doc(8, json!({"amount": 0.0}))).unwrap();
    doc["nodes"]["2"]["mode"] = json!("Individual");
    doc["nodes"]["2"]["individual"] = json!({"1": {"amount": 0.6}});
    let (g, _) = load(&doc.to_string());
    assert!((n(&g, 2).param("amount", A) - 100.0).abs() < 1e-3);
}

#[test]
fn a_new_sharpen_node_has_lightroom_defaults_and_current_files_are_untouched() {
    let (g, notes) = load(&sharpen_doc(9, json!({"amount": 55.0, "radius": 2.5, "detail": 80.0, "masking": 10.0})));
    let s = n(&g, 2);
    assert_eq!((s.param("amount", A), s.param("radius", A), s.param("detail", A), s.param("masking", A)), (55.0, 2.5, 80.0, 10.0));
    assert!(notes.is_empty(), "{notes:?}");
    let mut fresh = Graph::new();
    let id = fresh.add_node(NodeKind::Sharpen, [0.0, 0.0]);
    let s = fresh.node(id).unwrap();
    assert_eq!((s.param("amount", A), s.param("radius", A), s.param("detail", A), s.param("masking", A)), (40.0, 1.0, 25.0, 0.0));
}

#[test]
fn old_sharpen_in_a_sub_graph_is_converted_and_its_published_threshold_is_dropped() {
    let mut doc = json!({"format_version": 7, "nodes": [
        {"kind": "Sharpen", "mode": "All", "all": {"amount": 0.9, "threshold": 0.1}, "pos": [0.0, 0.0]},
        {"kind": "Group", "group": {"published": [
            {"label": "Amount", "node": 0, "param": "amount"},
            {"label": "Threshold", "node": 0, "param": "threshold"}
        ]}}
    ], "edges": []});
    let notes = crate::migrate::migrate_subgraph(&mut doc).unwrap();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!((doc["nodes"][0]["all"]["amount"].as_f64().unwrap() - 150.0).abs() < 1e-3);
    assert!(doc["nodes"][0]["all"].get("threshold").is_none());
    assert!((doc["nodes"][0]["all"]["masking"].as_f64().unwrap() - 10.0).abs() < 1e-6);
    assert_eq!(doc["nodes"][1]["group"]["published"].as_array().unwrap().len(), 1);
    assert_eq!(doc["format_version"], crate::graph::SUBGRAPH_FORMAT_VERSION);
}

#[test]
fn a_newer_file_is_refused_before_its_contents_are_read() {
    // A future node kind or data variant must give "newer", not "not valid".
    let g = format!(r#"{{"format_version": {}, "nodes": {{"1": {{"kind": "SomethingFromTheFuture"}}}}, "edges": []}}"#, crate::GRAPH_FORMAT_VERSION + 1);
    assert_eq!(Graph::from_json(&g), Err(GraphError::UnsupportedVersion(crate::GRAPH_FORMAT_VERSION + 1)));
    let sub = format!(r#"{{"format_version": {}, "nodes": [{{"kind": "SomethingFromTheFuture"}}], "edges": []}}"#, crate::graph::SUBGRAPH_FORMAT_VERSION + 1);
    let err = crate::Subgraph::from_json(&sub).unwrap_err();
    assert_eq!(err, GraphError::UnsupportedSubgraphVersion(crate::graph::SUBGRAPH_FORMAT_VERSION + 1));
    assert!(err.to_string().contains(&format!("({})", crate::graph::SUBGRAPH_FORMAT_VERSION)), "{err}");
}

// ---------------------------------------------------------------- Export metadata -> Metadata node (graph 8)

fn meta_edits_of(g: &Graph, id: u64, image: ImageId) -> MetaEdits {
    match n(g, id).data(image) {
        Some(NodeData::MetaEdits(e)) => e.clone(),
        other => panic!("node {id} has no MetaEdits: {other:?}"),
    }
}

fn export_with_data(all: Value, data: Value) -> Value {
    with(node(2, "Export", all), "data", data)
}

/// The GPS fields the old default (GPS off) kept out of the files.
const GPS_FIELDS: [&str; 6] = ["GPSLatitude", "GPSLatitudeRef", "GPSLongitude", "GPSLongitudeRef", "GPSAltitude", "GPSAltitudeRef"];

#[test]
fn a_default_old_export_keeps_gps_out_through_a_metadata_node() {
    // GPS was off by default and the Export no longer has a switch: a Metadata Edit node in front of it
    // keeps it out, so old projects write exactly what they wrote before.
    for version in [2, 6, 7, 10] {
        let text = doc_v(version, vec![node(1, "Source", json!({})), node(2, "Export", json!({}))], &[(1, 0, 2, 0)]);
        let (g, notes) = load(&text);
        assert_eq!(g.nodes().count(), 3, "format {version}");
        assert_eq!(n(&g, 3).kind, NodeKind::Metadata);
        assert!(has_edge(&g, 1, 3, 0) && has_edge(&g, 3, 2, 0) && !has_edge(&g, 1, 2, 0), "format {version}");
        let e = meta_edits_of(&g, 3, A);
        assert_eq!(e.fields.len(), GPS_FIELDS.len(), "format {version}: {e:?}");
        for f in GPS_FIELDS {
            assert_eq!(e.get(&MetaKey::exif(f)), Some(&FieldEdit::Exclude), "{f}");
        }
        assert!(notes.len() == 1 && notes[0].contains("GPS location") && notes[0].contains("Metadata Edit node (3)"), "format {version}: {notes:?}");
    }
}

#[test]
fn graph_10_export_switches_are_dropped_or_kept_as_a_metadata_node() {
    // GPS switched on, everything else at its default: nothing to keep out, no new node.
    let text = doc_v(10, vec![node(1, "Source", json!({})), node(2, "Export", json!({"meta_gps": 1.0}))], &[(1, 0, 2, 0)]);
    let (g, notes) = load(&text);
    assert_eq!(g.nodes().count(), 2);
    assert!(notes.is_empty(), "{notes:?}");
    assert!(n(&g, 2).param_spec("meta_gps").is_none());

    // Camera and keywords off (GPS on): those stay excluded, named in the note.
    let all = json!({"meta_gps": 1.0, "meta_camera": 0.0, "meta_keywords": 0.0});
    let (g, notes) = load(&doc_v(10, vec![node(1, "Source", json!({})), node(2, "Export", all)], &[(1, 0, 2, 0)]));
    let e = meta_edits_of(&g, 3, A);
    for f in ["Make", "Model", "LensModel"] {
        assert_eq!(e.get(&MetaKey::exif(f)), Some(&FieldEdit::Exclude), "{f}");
    }
    assert_eq!(e.get(&MetaKey::iptc("Keywords")), Some(&FieldEdit::Exclude));
    assert!(e.get(&MetaKey::exif("GPSLatitude")).is_none(), "GPS was on");
    assert!(notes.len() == 1 && notes[0].contains("Camera data, Keywords"), "{notes:?}");

    // A Metadata node already upstream (graph 8..=10 files): the switches had no effect; dropped, no note.
    let off = json!({"meta_camera": 0.0});
    let nodes = vec![node(1, "Source", json!({})), node(2, "Metadata", json!({})), node(3, "Export", off)];
    let (g, notes) = load(&doc_v(10, nodes, &[(1, 0, 2, 0), (2, 0, 3, 0)]));
    assert_eq!(g.nodes().count(), 3);
    assert!(notes.is_empty(), "{notes:?}");

    // A bypassed Metadata node does not count.
    let mut meta = node(2, "Metadata", json!({}));
    meta["bypassed"] = json!(true);
    let nodes = vec![node(1, "Source", json!({})), meta, node(3, "Export", json!({}))];
    let (g, notes) = load(&doc_v(10, nodes, &[(1, 0, 2, 0), (2, 0, 3, 0)]));
    assert_eq!(g.nodes().filter(|x| x.kind == NodeKind::Metadata).count(), 2, "{notes:?}");

    // Per image: one image with GPS switched on keeps it, the rest do not.
    let mut export = node(2, "Export", json!({}));
    export["mode"] = json!("Individual");
    export["individual"] = json!({"7": {"meta_gps": 1.0}});
    let (g, _) = load(&doc_v(10, vec![node(1, "Source", json!({})), export], &[(1, 0, 2, 0)]));
    assert_eq!(meta_edits_of(&g, 3, A).get(&MetaKey::exif("GPSLatitude")), Some(&FieldEdit::Exclude));
    assert!(meta_edits_of(&g, 3, ImageId(7)).get(&MetaKey::exif("GPSLatitude")).is_none());
}

#[test]
fn published_export_switches_are_removed_with_them() {
    let mut g = Graph::new();
    let s = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let e = g.add_node(NodeKind::Export, [200.0, 0.0]);
    g.connect(s, e, 0).unwrap();
    let group = g.group_nodes(&[e], "Out").expect("group");
    g.publish_param(group, e, "quality", Some("Quality")).unwrap();
    let mut doc: Value = serde_json::from_str(&g.to_json()).unwrap();
    doc["format_version"] = json!(10);
    doc["nodes"][e.0.to_string()]["all"] = json!({"meta_gps": 1.0});
    let published = doc["nodes"][group.0.to_string()]["group"]["published"].as_array_mut().unwrap();
    published.push(json!({"label": "GPS", "node": e.0, "param": "meta_gps"}));
    let (back, _) = load(&doc.to_string());
    let published = &back.node(group).unwrap().group().unwrap().published;
    assert_eq!(published.iter().map(|p| p.param.as_deref()).collect::<Vec<_>>(), [Some("quality")]);
}

// ---------------------------------------------------------------- Export formats (graph 11 / sub-graph 10)

/// Format, png_depth, tiff_depth, exr_depth, raw_values of the Export (node 2) of `g` for `image`.
fn format_of(g: &Graph, image: ImageId) -> (ExportFileFormat, ExportDepth, bool) {
    let s = export_spec(n(g, 2), image);
    (s.format, s.depth, s.raw_values)
}

#[test]
fn every_old_export_format_index_maps_to_format_and_bit_depth() {
    use ExportDepth as D;
    use ExportFileFormat as F;
    let table = [
        (0.0, F::Jpeg, D::Eight, false, "JPEG"),
        (1.0, F::Png, D::Eight, false, "PNG 8-bit"),
        (2.0, F::Png, D::Sixteen, false, "PNG 16-bit"),
        (3.0, F::Tiff, D::Eight, false, "TIFF 8-bit"),
        (4.0, F::Tiff, D::Sixteen, false, "TIFF 16-bit"),
        (5.0, F::Exr, D::Float32, false, "EXR 32-bit float"),
        (6.0, F::Avif, D::Eight, false, "AVIF 8-bit"),
        (7.0, F::Xmp, D::Eight, false, "Adobe XMP sidecar"),
        (8.0, F::Png, D::Sixteen, true, "PNG 16-bit raw values"),
        (9.0, F::Webp, D::Eight, false, "WebP"),
        (10.0, F::Heic, D::Eight, false, "HEIC"),
    ];
    for (old, format, depth, raw, label) in table {
        // GPS on so no Metadata node gets in the way of node 2 being the Export.
        let text = doc_v(10, vec![node(1, "Source", json!({})), node(2, "Export", json!({"format": old, "meta_gps": 1.0}))], &[(1, 0, 2, 0)]);
        let (g, notes) = load(&text);
        assert!(notes.is_empty(), "old {old}: the conversion is exact, no note: {notes:?}");
        assert_eq!(format_of(&g, A), (format, depth, raw), "old {old}");
        assert_eq!(export_spec(n(&g, 2), A).format_label(), label, "old {old}");
    }
}

#[test]
fn per_image_old_formats_are_converted_each_with_its_own_depth() {
    use ExportDepth as D;
    use ExportFileFormat as F;
    let mut export = node(2, "Export", json!({"format": 4.0, "meta_gps": 1.0}));
    export["mode"] = json!("Individual");
    export["individual"] = json!({"7": {"format": 8.0}, "8": {"format": 3.0}, "9": {"quality": 50.0}});
    let (g, _) = load(&doc_v(10, vec![node(1, "Source", json!({})), export], &[(1, 0, 2, 0)]));
    assert_eq!(format_of(&g, A), (F::Tiff, D::Sixteen, false), "All: TIFF 16-bit");
    assert_eq!(format_of(&g, ImageId(7)), (F::Png, D::Sixteen, true), "image 7: data map");
    assert_eq!(format_of(&g, ImageId(8)), (F::Tiff, D::Eight, false), "image 8: TIFF 8-bit, not the All 16-bit");
    assert_eq!(format_of(&g, ImageId(9)), (F::Tiff, D::Sixteen, false), "image 9 inherits the All format");
    assert_eq!(export_spec(n(&g, 2), ImageId(9)).quality, 50);
}

#[test]
fn a_current_file_keeps_its_format_values_and_a_sub_graph_is_converted_too() {
    // Graph 11: index 2 is TIFF now, nothing is converted again.
    let mut g = Graph::new();
    let e = g.add_node(NodeKind::Export, [0.0, 0.0]);
    g.node_mut(e).unwrap().set_param("format", A, 2.0);
    let (back, notes) = Graph::from_json_with_notes(&g.to_json()).unwrap();
    assert!(notes.is_empty());
    assert_eq!(export_spec(back.node(e).unwrap(), A).format, ExportFileFormat::Tiff);

    let text = json!({"format_version": 9, "nodes": [sub_node("Export", json!({"format": 8.0, "meta_gps": 1.0}))], "edges": []}).to_string();
    let sub = Subgraph::from_json(&text).unwrap();
    let mut g = Graph::new();
    let ids = g.insert_subgraph(&sub, [0.0, 0.0]);
    let s = export_spec(g.node(ids[0]).unwrap(), A);
    assert_eq!((s.format, s.depth, s.raw_values), (ExportFileFormat::Png, ExportDepth::Sixteen, true));
}

#[test]
fn a_published_format_control_is_kept_plain_and_dropped_when_mapped() {
    let mut g = Graph::new();
    let s = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let e = g.add_node(NodeKind::Export, [200.0, 0.0]);
    g.connect(s, e, 0).unwrap();
    let group = g.group_nodes(&[e], "Out").expect("group");
    g.publish_param(group, e, "format", Some("Format")).unwrap();
    let mut doc: Value = serde_json::from_str(&g.to_json()).unwrap();
    doc["format_version"] = json!(10);
    doc["nodes"][e.0.to_string()]["all"] = json!({"format": 2.0, "meta_gps": 1.0});
    let (back, notes) = load(&doc.to_string());
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(back.node(group).unwrap().group().unwrap().published.len(), 1, "a plain 1:1 control keeps working");
    assert_eq!(export_spec(back.node(e).unwrap(), A).format_label(), "PNG 16-bit");

    doc["nodes"][group.0.to_string()]["group"]["published"][0]["range"] = json!([0.0, 4.0, 0.0]);
    let (back, notes) = load(&doc.to_string());
    assert!(back.node(group).unwrap().group().unwrap().published.is_empty());
    assert!(notes.len() == 1 && notes[0].contains("Format"), "{notes:?}");
}

#[test]
fn default_export_metadata_of_a_new_export_needs_no_metadata_node() {
    let mut g = Graph::new();
    let s = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let e = g.add_node(NodeKind::Export, [100.0, 0.0]);
    g.connect(s, e, 0).unwrap();
    let (back, notes) = Graph::from_json_with_notes(&g.to_json()).unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(back.nodes().count(), 2);
}

#[test]
fn gps_switched_on_or_off_and_other_switches_become_field_edits() {
    // GPS on (the old non-default): the Metadata node passes everything, so it needs no exclusions.
    let text = doc_v(7, vec![node(1, "Source", json!({})), node(2, "Export", json!({"meta_gps": 1.0}))], &[(1, 0, 2, 0)]);
    let (g, notes) = load(&text);
    assert_eq!(n(&g, 3).kind, NodeKind::Metadata);
    assert!(has_edge(&g, 1, 3, 0) && has_edge(&g, 3, 2, 0) && !has_edge(&g, 1, 2, 0));
    let e = meta_edits_of(&g, 3, A);
    assert!(e.fields.is_empty() && !e.strip_all, "{e:?}");
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(!n(&g, 2).toggle("meta_gps", A), "the old parameter is dropped (back to its default)");

    // Camera and GPS-less: the camera fields are excluded, GPS (off by default and untouched) is not mentioned.
    let text = doc_v(7, vec![node(1, "Source", json!({})), node(2, "Export", json!({"meta_camera": 0.0, "meta_software": 0.0}))], &[(1, 0, 2, 0)]);
    let (g, _) = load(&text);
    let e = meta_edits_of(&g, 3, A);
    for name in ["Make", "Model", "LensModel", "Software"] {
        assert_eq!(e.get(&MetaKey::exif(name)), Some(&FieldEdit::Exclude), "{name}");
    }
    assert!(e.get(&MetaKey::exif("Artist")).is_none() && !e.strip_all);
}

#[test]
fn artist_copyright_and_description_become_set_edits() {
    let data = json!({"Export": {"out_dir": "/o", "name_template": "{name}", "artist": "Ann", "copyright": "(c) Ann", "description": "Alps"}});
    let text = doc_v(7, vec![node(1, "Source", json!({})), export_with_data(json!({}), data)], &[(1, 0, 2, 0)]);
    let (g, _) = load(&text);
    let e = meta_edits_of(&g, 3, A);
    assert_eq!(e.get(&MetaKey::exif("Artist")), Some(&FieldEdit::Set("Ann".into())));
    assert_eq!(e.get(&MetaKey::exif("Copyright")), Some(&FieldEdit::Set("(c) Ann".into())));
    assert_eq!(e.get(&MetaKey::exif("ImageDescription")), Some(&FieldEdit::Set("Alps".into())));
    // The Export keeps its folder and file name, and loses the metadata texts.
    let t = export_spec(n(&g, 2), A).text;
    assert_eq!((t.out_dir.as_str(), t.name_template.as_str(), t.artist.as_str(), t.copyright.as_str(), t.description.as_str()), ("/o", "{name}", "", "", ""));

    // The Author switch off: artist and copyright were not written, the description was.
    let data = json!({"Export": {"artist": "Ann", "copyright": "(c) Ann", "description": "Alps"}});
    let text = doc_v(7, vec![node(1, "Source", json!({})), export_with_data(json!({"meta_author": 0.0}), data)], &[(1, 0, 2, 0)]);
    let (g, _) = load(&text);
    let e = meta_edits_of(&g, 3, A);
    assert_eq!(e.get(&MetaKey::exif("Artist")), Some(&FieldEdit::Exclude));
    assert_eq!(e.get(&MetaKey::exif("ImageDescription")), Some(&FieldEdit::Set("Alps".into())));
}

#[test]
fn every_switch_off_strips_everything() {
    let off = json!({"meta_camera": 0.0, "meta_exposure": 0.0, "meta_date": 0.0, "meta_gps": 0.0, "meta_author": 0.0, "meta_software": 0.0, "meta_keywords": 0.0});
    let text = doc_v(7, vec![node(1, "Source", json!({})), node(2, "Export", off)], &[(1, 0, 2, 0)]);
    let (g, _) = load(&text);
    assert!(meta_edits_of(&g, 3, A).strip_all);
}

#[test]
fn per_image_export_choices_become_per_image_edits() {
    let mut export = node(2, "Export", json!({}));
    export["mode"] = json!("Individual");
    export["individual"] = json!({"7": {"meta_gps": 1.0, "meta_camera": 0.0}});
    let (g, _) = load(&doc_v(7, vec![node(1, "Source", json!({})), export], &[(1, 0, 2, 0)]));
    assert_eq!(n(&g, 3).mode, Mode::Individual);
    // Image A kept the old defaults, so GPS stays out (a Metadata node otherwise passes everything).
    let a = meta_edits_of(&g, 3, A);
    assert!(!a.strip_all && a.get(&MetaKey::exif("GPSLatitude")) == Some(&FieldEdit::Exclude) && a.get(&MetaKey::exif("Make")).is_none(), "{a:?}");
    let seven = meta_edits_of(&g, 3, ImageId(7));
    assert_eq!(seven.get(&MetaKey::exif("Make")), Some(&FieldEdit::Exclude));
    assert!(seven.get(&MetaKey::exif("GPSLatitude")).is_none(), "GPS was switched on for image 7: {seven:?}");
}

#[test]
fn a_migrated_or_new_file_is_left_alone() {
    let mut g = Graph::new();
    let s = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let m = g.add_node(NodeKind::Metadata, [100.0, 0.0]);
    let e = g.add_node(NodeKind::Export, [200.0, 0.0]);
    g.connect(s, m, 0).unwrap();
    g.connect(m, e, 0).unwrap();
    assert!(!g.node_mut(e).unwrap().set_param("meta_gps", A, 1.0), "the Export has no metadata switches any more");
    g.node_mut(e).unwrap().set_param("format", A, 2.0);
    let (back, notes) = Graph::from_json_with_notes(&g.to_json()).unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(back.nodes().count(), 3);
    assert_eq!(back.to_json(), g.to_json());
}

#[test]
fn sub_graph_exports_get_a_metadata_node_too() {
    let nodes = json!([sub_node("Source", json!({})), with(sub_node("Export", json!({"meta_gps": 1.0})), "data", json!({"Export": {"artist": "Ann"}}))]);
    let text = json!({"format_version": 6, "nodes": nodes, "edges": [{"from": 0, "to": 1, "to_port": 0}]}).to_string();
    let (sub, notes) = Subgraph::from_json_with_notes(&text).unwrap();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(sub.kinds(), vec![NodeKind::Source, NodeKind::Export, NodeKind::Metadata]);
    let mut g = Graph::new();
    let ids = g.insert_subgraph(&sub, [0.0, 0.0]);
    assert!(g.edges().iter().any(|e| e.from == ids[0] && e.to == ids[2]));
    assert!(g.edges().iter().any(|e| e.from == ids[2] && e.to == ids[1]));
    assert!(!g.edges().iter().any(|e| e.from == ids[0] && e.to == ids[1]));
    assert_eq!(g.node(ids[2]).unwrap().data(A), Some(&NodeData::MetaEdits({
        let mut e = MetaEdits::default();
        e.set(MetaKey::exif("Artist"), "Ann");
        e
    })));
    // A default sub-graph Export: no graph-8 node, but GPS was off by default, so the graph-11 step keeps it out.
    let text = json!({"format_version": 6, "nodes": [sub_node("Export", json!({}))], "edges": []}).to_string();
    assert_eq!(Subgraph::from_json(&text).unwrap().kinds(), vec![NodeKind::Export, NodeKind::Metadata]);
    // GPS switched on: nothing to keep out.
    let text = json!({"format_version": 6, "nodes": [sub_node("Export", json!({"meta_gps": 1.0}))], "edges": []}).to_string();
    assert_eq!(Subgraph::from_json(&text).unwrap().kinds(), vec![NodeKind::Export, NodeKind::Metadata], "graph-8 node, no second one");
}

#[test]
fn a_grouped_export_brings_its_metadata_node_into_the_group() {
    let mut g = Graph::new();
    let s = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let e = g.add_node(NodeKind::Export, [200.0, 0.0]);
    g.connect(s, e, 0).unwrap();
    g.group_nodes(&[e], "Out").expect("group");
    let mut doc: Value = serde_json::from_str(&g.to_json()).unwrap();
    doc["format_version"] = json!(7);
    doc["nodes"][e.0.to_string()]["all"] = json!({"meta_gps": 1.0});
    let (back, _) = Graph::from_json_with_notes(&doc.to_string()).expect("loads and validates");
    let meta: Vec<_> = back.nodes().filter(|x| x.kind == NodeKind::Metadata).map(|x| x.id).collect();
    assert_eq!(meta.len(), 1);
    let group = back.nodes().find(|x| x.group().is_some()).and_then(|x| x.group()).expect("group stays");
    assert!(group.members.contains(&meta[0]) && group.members.contains(&e));
}

// ---------------------------------------------------------------- Vignette and Grain groups

/// Source(1) -> effect(2) -> Output(9) in a format-7 file written while the effect was a node kind.
fn effect_doc(kind: &str, all: Value, individual: Value) -> String {
    let mut effect = node(2, kind, all);
    effect["individual"] = individual;
    effect["mode"] = json!("Individual");
    doc_v(7, vec![node(1, "Source", json!({})), effect, node(9, "Output", json!({}))], &[(1, 0, 2, 0), (2, 0, 9, 0)])
}

fn group_of(g: &Graph, id: u64) -> &crate::GroupDef {
    n(g, id).group().unwrap_or_else(|| panic!("node {id} is not a group"))
}

fn published<'a>(g: &'a Graph, group: u64, label: &str) -> &'a crate::graph::Published {
    group_of(g, group).published.iter().find(|p| p.label == label).unwrap_or_else(|| panic!("no control {label}"))
}

#[test]
fn an_old_grain_node_becomes_the_grain_group_with_its_wires_and_values() {
    let all = json!({"amount": 60.0, "size": 2.0, "roughness": 20.0, "colour": 1.0, "seed": 7.0});
    let text = effect_doc("Grain", all, json!({}));
    let (g, notes) = load(&text);
    assert_eq!(n(&g, 2).kind, NodeKind::Group, "same id as the old node");
    let def = group_of(&g, 2);
    assert_eq!(def.label, "Grain");
    assert_eq!((def.inputs.len(), def.outputs.len()), (1, 1));
    // Source -> group input, group output -> Output: the wires keep their outer ends.
    let (entry, exit) = (def.inputs[0].node, def.outputs[0].node);
    assert!(has_edge(&g, 1, entry.0, def.inputs[0].port), "{:?}", g.edges());
    assert!(g.edges().iter().any(|e| e.from == exit && e.to == NodeId(9)), "{:?}", g.edges());
    // The controls show the old values.
    for (label, want) in [("Amount", 60.0), ("Size", 2.0), ("Roughness", 20.0), ("Colour", 1.0), ("Seed", 7.0)] {
        let p = published(&g, 2, label).clone();
        let got = g.published_value(&p, A).unwrap();
        assert!((got - want).abs() < 1e-3, "{label}: {got} != {want}");
    }
    assert_eq!(notes.iter().filter(|t| t.contains("Node 2 \"Grain\" became a Grain group")).count(), 1, "{notes:?}");
    assert!(notes[0].contains("looks slightly different"), "{notes:?}");
    // A second load of the saved file changes nothing (the group is now ordinary data).
    let (again, again_notes) = load(&g.to_json());
    assert_eq!(again, g);
    assert!(again_notes.is_empty(), "{again_notes:?}");
}

#[test]
fn an_old_grain_node_keeps_its_individual_values_and_defaults() {
    let all = json!({"amount": 10.0});
    let individual = json!({"1": {"amount": 80.0, "seed": 3.0}, "2": {"size": 3.5}});
    let (g, _) = load(&effect_doc("Grain", all, individual));
    let (amount, seed, size) = (published(&g, 2, "Amount").clone(), published(&g, 2, "Seed").clone(), published(&g, 2, "Size").clone());
    let b = ImageId(2);
    assert!((g.published_value(&amount, A).unwrap() - 80.0).abs() < 1e-3, "image 1 has its own amount");
    assert!((g.published_value(&amount, b).unwrap() - 10.0).abs() < 1e-3, "image 2 inherits All");
    assert!((g.published_value(&seed, A).unwrap() - 3.0).abs() < 1e-3);
    assert_eq!(g.published_value(&seed, b), Some(0.0), "an untouched control keeps the old default");
    assert!((g.published_value(&size, b).unwrap() - 3.5).abs() < 1e-3);
    assert!((g.published_value(&size, A).unwrap() - 1.0).abs() < 1e-3, "default size");
}

#[test]
fn an_old_vignette_node_becomes_the_vignette_group_and_keeps_a_signed_amount() {
    for amount in [-0.6f32, 0.4, 0.0] {
        let all = json!({"amount": amount, "midpoint": 0.5, "feather": 0.5});
        let (g, notes) = load(&effect_doc("Vignette", all, json!({})));
        assert_eq!(group_of(&g, 2).label, "Vignette");
        let p = published(&g, 2, "Amount").clone();
        let got = g.published_value(&p, A).unwrap();
        assert!((got - amount).abs() < 1e-3, "{amount}: {got}");
        let mid = published(&g, 2, "Midpoint").clone();
        assert!((g.published_value(&mid, A).unwrap() - 0.5).abs() < 1e-3);
        assert!(notes.iter().any(|t| t.contains("Node 2 \"Vignette\" became a Vignette group")), "{notes:?}");
    }
    // A per-image amount of the other sign works through the split maps.
    let individual = json!({"1": {"amount": 0.7}});
    let (g, _) = load(&effect_doc("Vignette", json!({"amount": -0.3}), individual));
    let p = published(&g, 2, "Amount").clone();
    assert!((g.published_value(&p, A).unwrap() - 0.7).abs() < 1e-3);
    assert!((g.published_value(&p, ImageId(2)).unwrap() + 0.3).abs() < 1e-3);
}

#[test]
fn retired_effects_inside_a_group_and_a_subgraph_are_converted_too() {
    // Old Grain inside a group of a graph: the group's port and its published entry follow.
    let grain = node(2, "Grain", json!({"amount": 33.0}));
    let mut outer = node(3, "Group", json!({}));
    outer["group"] = json!({
        "label": "Look", "members": [2],
        "inputs": [{"label": "In", "node": 2, "port": 0}],
        "outputs": [{"label": "Out", "node": 2, "port": 0}],
        "published": [{"label": "Film amount", "node": 2, "param": "amount"}]
    });
    let text = doc_v(7, vec![node(1, "Source", json!({})), grain, outer, node(9, "Output", json!({}))], &[(1, 0, 2, 0), (2, 0, 9, 0)]);
    let (g, _) = load(&text);
    let look = group_of(&g, 3);
    let amount = look.published.iter().find(|p| p.label == "Film amount").expect("the entry keeps its label");
    assert!((g.published_value(amount, A).unwrap() - 33.0).abs() < 1e-3);
    let inner = group_of(&g, 2);
    assert_eq!(look.inputs[0].node, inner.inputs[0].node);
    assert_eq!(look.outputs[0].node, inner.outputs[0].node);
    // A sub-graph (recipe, clipboard) of the same format.
    let sub = json!({
        "format_version": crate::graph::SUBGRAPH_FORMAT_VERSION,
        "nodes": [
            {"kind": "Source", "mode": "All", "all": {}, "pos": [0.0, 0.0]},
            {"kind": "Vignette", "mode": "All", "all": {"amount": -0.5}, "pos": [100.0, 0.0]}
        ],
        "edges": [{"from": 0, "to": 1, "to_port": 0}]
    })
    .to_string();
    let (sub, notes) = Subgraph::from_json_with_notes(&sub).unwrap();
    assert!(notes.iter().any(|t| t.contains("\"Vignette\" became a Vignette group")), "{notes:?}");
    let mut target = Graph::new();
    let ids = target.insert_subgraph(&sub, [0.0, 0.0]);
    assert!(ids.iter().any(|id| target.node(*id).is_some_and(|n| n.kind == NodeKind::Group)));
    assert!(!sub.kinds().iter().any(|k| format!("{k:?}") == "Vignette"));
}

#[test]
fn a_bypassed_old_effect_stays_bypassed() {
    let mut effect = node(2, "Grain", json!({"amount": 50.0}));
    effect["bypassed"] = json!(true);
    let text = doc_v(7, vec![node(1, "Source", json!({})), effect, node(9, "Output", json!({}))], &[(1, 0, 2, 0), (2, 0, 9, 0)]);
    let (g, _) = load(&text);
    let layers: Vec<_> = g.nodes().filter(|n| n.kind == NodeKind::Layer).collect();
    assert_eq!(layers.len(), 1);
    assert!(layers[0].is_bypassed(), "the Layer that blends the grain is bypassed, so the picture passes");
}

// ---------------------------------------------------------------- Metadata Filter merged into the Split (graph 10)

const FILTER_FORMAT: u32 = 9;

/// Source -> old Metadata Filter (node 2) -> Exposure (3); `all` are the filter's parameters.
fn filter_doc(all: Value) -> String {
    doc_v(FILTER_FORMAT, vec![node(1, "Source", json!({})), node(2, "MetadataFilter", all), node(3, "Exposure", json!({}))], &[(1, 0, 2, 0), (2, 0, 3, 0)])
}

fn wire(g: &Graph, from: u64, from_port: usize, to: u64) -> bool {
    g.edges().iter().any(|e| e.from == NodeId(from) && e.from_port == from_port && e.to == NodeId(to))
}

fn ranges_of(g: &Graph, id: u64, image: ImageId) -> Vec<NamedRange> {
    match n(g, id).data(image) {
        Some(NodeData::Ranges(r)) => r.clone(),
        other => panic!("node {id} has no ranges: {other:?}"),
    }
}

fn iso_caps(i: ImageId) -> Option<CaptureInfo> {
    // 1: ISO 50, 2: ISO 200, 3: ISO 800, 4: no ISO.
    let iso = match i.0 {
        1 => Some(50.0),
        2 => Some(200.0),
        3 => Some(800.0),
        _ => None,
    };
    Some(CaptureInfo { iso, ..Default::default() })
}

fn reaches(g: &Graph, node: u64) -> Vec<u64> {
    (1..=4).filter(|i| g.contains(NodeId(node), ImageId(*i), &iso_caps)).collect()
}

#[test]
fn a_plain_range_filter_becomes_one_range_and_its_consumers_stay_on_range_1() {
    let (g, notes) = load(&filter_doc(json!({"min": 100.0, "max": 400.0})));
    let f = n(&g, 2);
    assert_eq!(f.kind, NodeKind::MetadataSplit);
    assert_eq!(ranges_of(&g, 2, A), vec![NamedRange::number("", 100.0, 400.0)]);
    assert_eq!((f.choice("measure", A), f.choice("missing", A)), (0, 1), "ISO; missing values are excluded like before");
    assert!(wire(&g, 2, 0, 3), "{:?}", g.edges());
    assert_eq!(reaches(&g, 3), vec![2], "only ISO 200 lies in 100..400");
    assert!(g.validate().is_empty(), "{:?}", g.validate());
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("Range 1"));
    assert_eq!(g.output_label(NodeId(2), 0, A), "Range 1", "an unnamed range keeps the static output label");
    assert_eq!(Graph::from_json(&g.to_json()), Ok(g));
}

#[test]
fn an_inverted_filter_sends_its_consumers_to_unmatched() {
    let (g, _) = load(&filter_doc(json!({"min": 100.0, "max": 400.0, "invert": 1.0})));
    assert!(wire(&g, 2, SPLIT_UNMATCHED_PORT, 3), "{:?}", g.edges());
    // Present values outside the range; the image without ISO was excluded (Missing: Exclude) and still is.
    assert_eq!(reaches(&g, 3), vec![1, 3]);
    assert_eq!(n(&g, 2).choice("missing", A), 1);
}

#[test]
fn missing_include_and_exclude_map_as_the_table_says() {
    // not inverted, Exclude: exact.
    let (g, notes) = load(&filter_doc(json!({"min": 100.0, "max": 400.0, "missing": 0.0})));
    assert_eq!(reaches(&g, 3), vec![2]);
    assert!(notes.iter().all(|t| !t.contains("no longer pass")), "{notes:?}");
    // not inverted, Include: closest (the missing image no longer passes), and the note says so.
    let (g, notes) = load(&filter_doc(json!({"min": 100.0, "max": 400.0, "missing": 1.0})));
    assert_eq!(reaches(&g, 3), vec![2]);
    assert!(notes.iter().any(|t| t.contains("no longer pass")), "{notes:?}");
    // inverted, Exclude: exact (outside the range, nothing missing).
    let (g, _) = load(&filter_doc(json!({"min": 100.0, "max": 400.0, "invert": 1.0, "missing": 0.0})));
    assert_eq!((reaches(&g, 3), n(&g, 2).choice("missing", A)), (vec![1, 3], 1));
    // inverted, Include: exact (outside the range plus the missing ones): the Unmatched output carries all of it.
    let (g, notes) = load(&filter_doc(json!({"min": 100.0, "max": 400.0, "invert": 1.0, "missing": 1.0})));
    assert_eq!((reaches(&g, 3), n(&g, 2).choice("missing", A)), (vec![1, 3, 4], 0));
    assert!(notes.iter().all(|t| !t.contains("no longer pass")), "{notes:?}");
}

#[test]
fn another_key_and_an_empty_range_survive() {
    // Flash (index 4) 1..1 keeps its key.
    let (g, _) = load(&filter_doc(json!({"measure": 4.0, "min": 1.0, "max": 1.0})));
    assert_eq!(n(&g, 2).choice("measure", A), 4);
    assert_eq!(ranges_of(&g, 2, A)[0].min, 1.0);
    // min above max matched nothing: no range, so nothing leaves through Range 1.
    let (g, _) = load(&filter_doc(json!({"min": 400.0, "max": 100.0})));
    assert!(ranges_of(&g, 2, A).is_empty());
    assert!(reaches(&g, 3).is_empty());
}

#[test]
fn a_keyword_filter_becomes_one_range_named_like_the_text() {
    let mut f = node(2, "MetadataFilter", json!({"measure": 5.0, "keyword_op": 1.0}));
    f["data"] = json!({"Keyword": "Travel"});
    let text = doc_v(FILTER_FORMAT, vec![node(1, "Source", json!({})), f, node(3, "Exposure", json!({}))], &[(1, 0, 2, 0), (2, 0, 3, 0)]);
    let (g, _) = load(&text);
    assert_eq!(ranges_of(&g, 2, A)[0].name, "Travel");
    assert_eq!((n(&g, 2).choice("measure", A), n(&g, 2).choice("keyword_op", A)), (5, 1));
    assert!(wire(&g, 2, 0, 3));
    assert_eq!(g.output_label(NodeId(2), 0, A), "Travel", "the range name labels the output");
    let kw = |keywords: &[&str]| CaptureInfo { keywords: keywords.iter().map(|k| (*k).to_owned()).collect(), ..Default::default() };
    let caps = |i: ImageId| Some(if i.0 == 1 { kw(&["travel|italy"]) } else { kw(&["food"]) });
    assert!(!g.contains(NodeId(3), ImageId(1), &caps), "\"does not contain travel\" turns image 1 away");
    assert!(g.contains(NodeId(3), ImageId(2), &caps));
    // Inverted keyword filter: consumers on Unmatched.
    let mut f = node(2, "MetadataFilter", json!({"measure": 5.0, "invert": 1.0}));
    f["data"] = json!({"Keyword": "Travel"});
    let (g, _) = load(&doc_v(FILTER_FORMAT, vec![node(1, "Source", json!({})), f, node(3, "Exposure", json!({}))], &[(1, 0, 2, 0), (2, 0, 3, 0)]));
    assert!(wire(&g, 2, SPLIT_UNMATCHED_PORT, 3));
    assert!(!g.contains(NodeId(3), ImageId(1), &caps) && g.contains(NodeId(3), ImageId(2), &caps));
}

#[test]
fn per_image_values_of_a_filter_become_per_image_ranges() {
    let mut f = node(2, "MetadataFilter", json!({"min": 100.0, "max": 400.0}));
    f["mode"] = json!("Individual");
    f["individual"] = json!({"3": {"min": 500.0, "max": 1000.0, "missing": 1.0}, "4": {"invert": 1.0}});
    let text = doc_v(FILTER_FORMAT, vec![node(1, "Source", json!({})), f, node(3, "Exposure", json!({}))], &[(1, 0, 2, 0), (2, 0, 3, 0)]);
    let (g, notes) = load(&text);
    let f = n(&g, 2);
    assert_eq!(f.mode, Mode::Individual);
    assert_eq!(ranges_of(&g, 2, A)[0].min, 100.0);
    let three = ranges_of(&g, 2, ImageId(3));
    assert_eq!((three[0].min, three[0].max), (500.0, 1000.0), "image 3 has its own range");
    let four = ranges_of(&g, 2, ImageId(4));
    assert_eq!((four[0].min, four[0].max), (100.0, 400.0), "image 4 keeps the node-wide numbers");
    assert_eq!(f.choice("missing", ImageId(3)), 1, "per-image missing translated: Include without invert -> Exclude");
    assert!(notes.iter().any(|t| t.contains("per-image Invert")), "{notes:?}");
    assert!(notes.iter().any(|t| t.contains("no longer pass")), "{notes:?}");
    assert_eq!(Graph::from_json(&g.to_json()), Ok(g));
}

#[test]
fn old_splits_keep_their_ranges_and_their_unmatched_wire_moves_to_port_12() {
    let mut split = node(2, "MetadataSplit", json!({"measure": 0.0}));
    split["data"] = json!({"Ranges": [{"name": "low", "min": 0.0, "max": 400.0}, {"name": "high", "min": 401.0, "max": 6400.0}]});
    let nodes = vec![
        node(1, "Source", json!({})),
        split,
        node(3, "Exposure", json!({})),
        node(4, "Contrast", json!({})),
        node(5, "HueSaturation", json!({})),
        node(6, "Merge", json!({})),
    ];
    let text = doc_v(FILTER_FORMAT, nodes, &[(1, 0, 2, 0), (2, 0, 3, 0), (2, 1, 4, 0), (2, 6, 5, 0), (3, 0, 6, 0), (4, 0, 6, 1), (5, 0, 6, 2)]);
    let (g, notes) = load(&text);
    assert!(notes.is_empty(), "{notes:?}");
    assert!(wire(&g, 2, 0, 3) && wire(&g, 2, 1, 4), "range ports stay");
    assert!(wire(&g, 2, SPLIT_UNMATCHED_PORT, 5) && !wire(&g, 2, 6, 5), "{:?}", g.edges());
    assert_eq!(ranges_of(&g, 2, A).len(), 2);
    // Behaviour is unchanged: ISO 50 and 200 are low, 800 high, the image without ISO is unmatched.
    assert_eq!(reaches(&g, 3), vec![1, 2]);
    assert_eq!(reaches(&g, 4), vec![3]);
    assert_eq!(reaches(&g, 5), vec![4]);
    assert!(g.validate().is_empty(), "{:?}", g.validate());
}

#[test]
fn a_new_format_file_is_left_alone() {
    // Graph 10 already has 12 ranges: port 6 is Range 7 there and must not move.
    let mut g = Graph::new();
    let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
    let f = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
    let e = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
    g.connect(src, f, 0).unwrap();
    g.connect_ports(f, 6, e, 0).unwrap();
    let (back, notes) = load(&g.to_json());
    assert!(notes.is_empty() && wire(&back, f.0, 6, e.0), "{notes:?} {:?}", back.edges());
}

#[test]
fn filter_nodes_in_a_sub_graph_and_a_group_output_are_converted_too() {
    let sub = json!({"format_version": 8, "nodes": [
        {"kind": "MetadataFilter", "mode": "All", "all": {"min": 10.0, "max": 20.0, "invert": 1.0}, "pos": [0.0, 0.0]},
        {"kind": "MetadataSplit", "mode": "All", "all": {}, "pos": [0.0, 0.0]},
        {"kind": "Exposure", "mode": "All", "all": {}, "pos": [0.0, 0.0]},
        {"kind": "Contrast", "mode": "All", "all": {}, "pos": [0.0, 0.0]}
    ], "edges": [{"from": 0, "to": 2, "to_port": 0}, {"from": 1, "from_port": 6, "to": 3, "to_port": 0}]}).to_string();
    let (sub, _) = Subgraph::from_json_with_notes(&sub).unwrap();
    assert_eq!(sub.kinds(), vec![NodeKind::MetadataSplit, NodeKind::MetadataSplit, NodeKind::Exposure, NodeKind::Contrast]);
    let mut g = Graph::new();
    let ids = g.insert_subgraph(&sub, [0.0, 0.0]);
    assert!(wire(&g, ids[0].0, SPLIT_UNMATCHED_PORT, ids[2].0), "inverted filter: Unmatched");
    assert!(wire(&g, ids[1].0, SPLIT_UNMATCHED_PORT, ids[3].0), "old split Unmatched moved");
}

#[test]
fn published_controls_of_the_removed_filter_parameters_are_dropped() {
    let mut g = Graph::new();
    let f = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
    let grp = g.group_nodes(&[f], "G").unwrap();
    g.publish_param(grp, f, "missing", None).unwrap();
    let mut doc: Value = serde_json::from_str(&g.to_json()).unwrap();
    doc["format_version"] = json!(FILTER_FORMAT);
    doc["nodes"]["1"]["kind"] = json!("MetadataFilter");
    doc["nodes"]["1"]["all"] = json!({"min": 1.0, "max": 2.0});
    doc["nodes"]["2"]["group"]["published"] = json!([{"label": "Min", "node": 1, "param": "min"}, {"label": "Measure", "node": 1, "param": "measure"}]);
    let (g, _) = load(&doc.to_string());
    let published = &n(&g, 2).group().unwrap().published;
    assert_eq!(published.iter().map(|p| p.param.as_deref()).collect::<Vec<_>>(), [Some("measure")]);
}
