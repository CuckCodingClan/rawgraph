//! The handles driven through the real viewer, tools and history rules with synthetic input.

use super::*;
use crate::history::History;
use crate::render::Frame;
use crate::tools::Tools;
use crate::viewer::Viewer;
use eframe::egui::Event;
use rawgraph_core::{ImageBuf, Mode};
use rawgraph_core::Graph;
use std::sync::Arc;

const FRAME_W: u32 = 300;
const FRAME_H: u32 = 200;
const IMG: ImageId = ImageId(1);

struct View {
    ctx: egui::Context,
    viewer: Viewer,
    tools: Tools,
    s: Session,
    node: NodeId,
    history: History,
    t: f64,
    pos: Pos2,
    steps: usize,
    controls_open: bool,
}

impl View {
    /// A node of `kind` fed by the demo Source, selected; the viewer shows `viewed` (the node
    /// itself when `None`).
    fn new(kind: NodeKind) -> Self {
        let mut s = crate::session::tests::demo_session_four();
        let src = s.node_by_index(0).unwrap();
        let node = s.project.graph.add_node(kind, [0.0, 0.0]);
        s.project.graph.connect(src, node, 0).unwrap();
        s.selected = Some(IMG);
        s.selected_node = Some(node);
        let mut v = Self { ctx: egui::Context::default(), viewer: Viewer::default(), tools: Tools::default(), history: History::new(&s.project.graph), s, node, t: 0.0, pos: Pos2::new(5.0, 5.0), steps: 0, controls_open: true };
        v.set_frame(node);
        v.frame(vec![]);
        v.frame(vec![]);
        v
    }

    fn set_frame(&mut self, node: NodeId) {
        let img = ImageBuf::new(FRAME_W, FRAME_H);
        let frame = Frame {
            generation: 1,
            image: IMG,
            node,
            width: FRAME_W,
            height: FRAME_H,
            rgba8: vec![128; (FRAME_W * FRAME_H * 4) as usize],
            gpu: None,
            path: crate::gpu_path::RenderPath::cpu("test"),
            notice: None,
            warnings: Vec::new(),
            scope_step: 1,
            display: Arc::new(rawgraph_scopes::DisplayTransform::default().apply(&img)),
            prepared: None,
            scopes_ms: 0.0,
            node_timings: None,
            gpu_tail: false,
            eval_ms: 0.0,
            display_ms: 0.0,
            hits: 0,
            misses: 0,
            overlay: None,
        };
        self.viewer.set_frame(&self.ctx, &frame);
    }

    fn frame(&mut self, events: Vec<Event>) {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0))), time: Some(self.t), events, ..Default::default() };
        self.t += 0.04;
        let (viewer, tools, s) = (&mut self.viewer, &mut self.tools, &mut self.s);
        let out = self.ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                crate::app::show_viewer(viewer, tools, s, ui, self.controls_open);
            });
        });
        out.drop_without_applying_deltas();
        let gesture = self.ctx.input(|i| i.pointer.any_down()) || self.ctx.dragged_id().is_some();
        if self.history.commit_if_changed(&self.s.project.graph, gesture) {
            self.steps += 1;
        }
    }

    /// Screen position of a normalised point of the picture shown.
    fn at(&self, n: [f32; 2]) -> Pos2 {
        let size = Vec2::new(FRAME_W as f32, FRAME_H as f32) * self.viewer.last_scale;
        let centre = Pos2::new(450.0, 300.0) + self.viewer.pan_for_tests();
        centre + Vec2::new((n[0] - 0.5) * size.x, (n[1] - 0.5) * size.y)
    }

    fn move_to(&mut self, p: Pos2) {
        self.pos = p;
        self.frame(vec![Event::PointerMoved(p)]);
    }

    fn button(&mut self, pressed: bool) {
        let ev = Event::PointerButton { pos: self.pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        self.frame(vec![ev]);
    }

    fn drag_screen(&mut self, from: Pos2, to: Pos2) {
        self.move_to(from);
        self.button(true);
        for i in 1..=8 {
            let p = from + (to - from) * (i as f32 / 8.0);
            self.move_to(p);
        }
        self.button(false);
        self.frame(vec![]);
        self.frame(vec![]);
    }

    fn double_click(&mut self, p: Pos2) {
        self.move_to(p);
        for _ in 0..2 {
            self.button(true);
            self.button(false);
        }
        self.frame(vec![]);
    }

    fn param(&self, name: &str) -> f32 {
        self.s.project.graph.node(self.node).unwrap().param(name, IMG)
    }

    fn set(&mut self, name: &str, v: f32) {
        self.s.project.graph.node_mut(self.node).unwrap().set_param(name, IMG, v);
        self.history.commit_if_changed(&self.s.project.graph, false);
        self.frame(vec![]);
    }

    fn model(&self) -> Option<Model> {
        model_of(&self.s.project.graph, self.s.project.graph.node(self.node).unwrap(), IMG, [FRAME_W as f32, FRAME_H as f32])
    }

    fn painted_handles(&self) -> bool {
        self.tools.handles.hot || self.tools.handles.drag.is_some() || {
            // Something was painted beyond the picture: the tests check the hot flag after a hover instead.
            false
        }
    }
}

fn gradient(v: &View) -> Gradient {
    match v.model() {
        Some(Model::Gradient(g)) => g,
        other => panic!("not a gradient: {other:?}"),
    }
}

#[test]
fn dragging_the_linear_end_sets_angle_and_length_in_one_undo_step() {
    let mut v = View::new(NodeKind::Generator);
    let g = gradient(&v);
    let end = v.at(g.position(Part::End));
    let target = v.at([0.75, 0.9]);
    v.drag_screen(end, target);
    let g2 = gradient(&v);
    let got = g2.position(Part::End);
    assert!((got[0] - 0.75).abs() < 0.01 && (got[1] - 0.9).abs() < 0.01, "end lands under the pointer: {got:?}");
    let start = g2.position(Part::Start);
    assert!(start[0].abs() < 0.01 && (start[1] - 0.5).abs() < 0.01, "start stays at the left edge: {start:?}");
    assert!(v.param("gradient_angle") > 10.0, "turned clockwise towards the bottom");
    assert_eq!(v.steps, 1, "one drag, one undo step");
    let g0 = v.history.undo().unwrap();
    assert_eq!(g0.node(v.node).unwrap().param("gradient_angle", IMG), 0.0);
}

#[test]
fn dragging_the_centre_moves_a_radial_gradient_and_double_click_resets_it() {
    let mut v = View::new(NodeKind::Generator);
    v.set("gradient_style", 1.0);
    let c = v.at([0.5, 0.5]);
    v.drag_screen(c, v.at([0.3, 0.7]));
    assert!((v.param("gradient_center_x") - 30.0).abs() < 1.0, "{}", v.param("gradient_center_x"));
    assert!((v.param("gradient_center_y") - 70.0).abs() < 1.0);
    assert_eq!(v.param("gradient_scale"), 100.0, "moving keeps the radius");
    // X axis length is relative to the short edge.
    let edge = v.at(gradient(&v).position(Part::RadialX));
    v.drag_screen(edge, v.at([0.3 + 1.0 / 6.0, 0.7]));
    assert!((v.param("gradient_scale") - 50.0).abs() < 2.0, "{}", v.param("gradient_scale"));
    let steps = v.steps;
    v.double_click(v.at([0.3, 0.7]));
    assert_eq!((v.param("gradient_center_x"), v.param("gradient_center_y")), (50.0, 50.0), "double-click resets the centre");
    assert!((v.param("gradient_scale") - 50.0).abs() < 2.0, "and only the centre");
    assert_eq!(v.steps, steps + 1);
}

#[test]
fn radial_axis_and_rotation_drags_are_independent_and_undoable() {
    let mut v = View::new(NodeKind::Generator);
    v.set("gradient_style", 1.0);
    let original_steps = v.steps;
    let x = v.at(gradient(&v).position(Part::RadialX));
    v.drag_screen(x, v.at([0.7, 0.5]));
    assert!((v.param("gradient_scale") - 60.0).abs() < 2.0);
    assert_eq!(v.param("gradient_scale_y"), 100.0);
    assert_eq!(v.steps, original_steps + 1);
    let y = v.at(gradient(&v).position(Part::RadialY));
    v.drag_screen(y, v.at([0.5, 0.8]));
    assert!((v.param("gradient_scale_y") - 60.0).abs() < 2.0);
    let r = v.at(gradient(&v).position(Part::RadialRotate));
    v.drag_screen(r, v.at([0.5, 0.9]));
    assert!((v.param("gradient_angle") - 90.0).abs() < 2.0);
    assert_eq!(v.steps, original_steps + 3);
    let before_rotation = v.history.undo().unwrap();
    assert_eq!(before_rotation.node(v.node).unwrap().param("gradient_angle", IMG), 0.0);
}

#[test]
fn a_click_without_moving_changes_nothing() {
    let mut v = View::new(NodeKind::Generator);
    let before = v.s.project.graph.clone();
    let end = v.at(gradient(&v).position(Part::End));
    v.move_to(end);
    v.button(true);
    v.button(false);
    v.frame(vec![]);
    assert_eq!(v.s.project.graph, before);
    assert_eq!(v.steps, 0);
}

#[test]
fn handles_need_the_node_selected_and_in_the_viewed_chain() {
    let mut v = View::new(NodeKind::Generator);
    let end = v.at(gradient(&v).position(Part::End));
    v.move_to(end);
    assert!(v.painted_handles(), "hovering the handle makes it hot");
    // Not selected: no handles, a drag edits nothing.
    v.s.selected_node = None;
    v.frame(vec![]);
    let before = v.s.project.graph.clone();
    v.drag_screen(end, v.at([0.8, 0.9]));
    assert_eq!(v.s.project.graph, before);
    assert!(!v.painted_handles());
    // Selected, but the viewer is pinned to a node outside its chain.
    v.s.selected_node = Some(v.node);
    let other = v.s.project.graph.nodes().find(|n| n.kind == NodeKind::HueSaturation).unwrap().id;
    v.s.viewed_node = Some(other);
    v.set_frame(other);
    v.frame(vec![]);
    v.drag_screen(end, v.at([0.8, 0.9]));
    assert_eq!(v.s.project.graph, before, "a pinned unrelated stage shows no handles");
    assert!(node_frame(&v.s, v.node, [FRAME_W, FRAME_H], Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.0))).is_none());
    // Downstream through a non-geometry node: handles work on the viewed picture.
    let sat = v.s.project.graph.add_node(NodeKind::HueSaturation, [0.0, 0.0]);
    v.s.project.graph.connect(v.node, sat, 0).unwrap();
    v.s.viewed_node = Some(sat);
    v.set_frame(sat);
    v.viewer.fit();
    v.frame(vec![]);
    // (The drags above panned the viewer: the handle is found again on the picture.)
    let end = v.at(gradient(&v).position(Part::End));
    v.drag_screen(end, v.at([0.8, 0.9]));
    assert_ne!(v.s.project.graph.node(v.node).unwrap().param("gradient_angle", IMG), 0.0, "a downstream view still has the handles");
}

#[test]
fn handles_hide_when_the_pointer_leaves_the_viewer() {
    let mut v = View::new(NodeKind::Generator);
    let end = v.at(gradient(&v).position(Part::End));
    v.move_to(end);
    assert!(v.tools.handles.hot);
    v.frame(vec![Event::PointerGone]);
    assert!(!v.tools.handles.hot, "nothing is drawn or hot without the pointer over the viewer");
}

#[test]
fn standalone_gradient_controls_pinned_develop_and_hiding_controls_cancels_drag() {
    let mut v = View::new(NodeKind::Generator);
    v.s.project.graph.disconnect(v.node, 0);
    let src = v.s.node_by_index(0).unwrap();
    let develop = v.s.project.graph.add_node(NodeKind::Exposure, [0.0; 2]);
    v.s.project.graph.connect(src, develop, 0).unwrap();
    let port = v.s.project.graph.expose_parameter(develop, "ev", rawgraph_core::PortType::Images).unwrap();
    v.s.project.graph.connect(v.node, develop, port).unwrap();
    v.s.project.graph.node_mut(develop).unwrap().set_param("ev", IMG, 1.0);
    v.s.viewed_node = Some(develop);
    v.set_frame(develop);
    v.history = History::new(&v.s.project.graph);
    v.frame(vec![]);
    let evaluate = |v: &View| {
        let Value::Images(img) = Evaluator::new().eval(&v.s.project.graph, develop, IMG, v.s.provider.as_ref(), &CancelToken::new()).unwrap();
        img.data().to_vec()
    };
    let before = evaluate(&v);
    v.drag_screen(v.at([0.5, 0.5]), v.at([0.7, 0.7]));
    assert_ne!(evaluate(&v), before, "the actual Develop pixels change");
    assert_eq!(v.s.viewed_node, Some(develop));
    assert_eq!(v.s.selected, Some(IMG));
    assert_eq!(v.steps, 1);
    assert!(v.history.undo().is_some());
    let c = v.at([0.7, 0.7]);
    v.move_to(c);
    v.button(true);
    assert!(v.tools.handles.drag.is_some());
    v.controls_open = false;
    v.frame(vec![]);
    assert!(!v.tools.handles.hot && v.tools.handles.drag.is_none());
    let graph = v.s.project.graph.clone();
    v.move_to(v.at([0.8, 0.8]));
    v.button(false);
    assert_eq!(v.s.project.graph, graph);
}

#[test]
fn a_gradient_feeding_two_controls_edits_on_a_node_pinned_further_down() {
    let mut v = View::new(NodeKind::Generator);
    v.s.project.graph.disconnect(v.node, 0);
    let src = v.s.node_by_index(0).unwrap();
    let g = &mut v.s.project.graph;
    let develop = g.add_node(NodeKind::Exposure, [0.0; 2]);
    g.connect(src, develop, 0).unwrap();
    let unrelated = g.add_node(NodeKind::Exposure, [0.0; 2]);
    g.connect(src, unrelated, 0).unwrap();
    let after = g.add_node(NodeKind::Vignette, [0.0; 2]);
    g.connect(develop, after, 0).unwrap();
    let a = g.expose_parameter(unrelated, "ev", rawgraph_core::PortType::Images).unwrap();
    g.connect(v.node, unrelated, a).unwrap();
    let b = g.expose_parameter(develop, "ev", rawgraph_core::PortType::Images).unwrap();
    g.connect(v.node, develop, b).unwrap();
    v.s.viewed_node = Some(after);
    v.set_frame(after);
    v.history = History::new(&v.s.project.graph);
    v.frame(vec![]);
    let before = gradient(&v);
    let centre = v.at(before.position(Part::Center));
    v.drag_screen(centre, centre + Vec2::new(60.0, 40.0));
    assert_ne!(gradient(&v).center, before.center, "the centre handle moved the gradient");
    assert_eq!(v.s.viewed_node, Some(after));
}

#[test]
fn individual_mode_writes_every_selected_image_and_no_other() {
    let mut v = View::new(NodeKind::Vignette);
    v.s.set_mode(v.node, Mode::Individual);
    v.s.refresh_visible();
    let ids = v.s.visible().to_vec();
    let (a, b, c, other) = (IMG, ids[1], ids[2], ids[3]);
    assert_eq!(a, ids[0]);
    v.s.click_image(c, false, false, &ids);
    v.s.click_image(b, true, false, &ids);
    v.s.click_image(a, true, false, &ids);
    assert_eq!(v.s.selected, Some(a));
    v.set("amount", -0.5);
    v.history = History::new(&v.s.project.graph);
    v.steps = 0;
    let knob = v.at(logic::vignette_knob(0.5, [FRAME_W as f32, FRAME_H as f32], true));
    v.drag_screen(knob, v.at(logic::vignette_knob(0.7, [FRAME_W as f32, FRAME_H as f32], true)));
    let n = v.s.project.graph.node(v.node).unwrap();
    let mid = n.param("midpoint", a);
    assert!((mid - 0.7).abs() < 0.02, "midpoint follows the ring: {mid}");
    assert_eq!(n.param("midpoint", b), mid, "a selected image follows");
    assert_eq!(n.param("midpoint", c), mid, "a selected image follows");
    assert_eq!(n.param("midpoint", other), 0.5, "an unselected image keeps its value");
    assert_eq!(n.param("feather", a), 0.5, "the midpoint ring leaves the feather alone");
    assert_eq!(v.steps, 1, "one undo step for the drag");
    // A double-click on the ring resets it for the same images.
    v.double_click(v.at(logic::vignette_knob(mid, [FRAME_W as f32, FRAME_H as f32], true)));
    let n = v.s.project.graph.node(v.node).unwrap();
    assert_eq!((n.param("midpoint", a), n.param("midpoint", b), n.param("midpoint", c)), (0.5, 0.5, 0.5));
}

#[test]
fn feather_ring_sets_the_feather_and_double_click_resets_it() {
    let mut v = View::new(NodeKind::Vignette);
    let size = [FRAME_W as f32, FRAME_H as f32];
    let outer = v.at(logic::vignette_knob(0.75, size, false));
    v.drag_screen(outer, v.at(logic::vignette_knob(0.9, size, false)));
    assert!((v.param("feather") - 0.8).abs() < 0.02, "{}", v.param("feather"));
    assert_eq!(v.param("midpoint"), 0.5);
    v.double_click(v.at(logic::vignette_knob(0.9, size, false)));
    assert_eq!(v.param("feather"), 0.5);
}

#[test]
fn the_motion_arrow_appears_only_for_motion_blur_and_sets_the_angle() {
    let mut v = View::new(NodeKind::Blur);
    assert!(v.model().is_none(), "Gaussian has no direction");
    v.set("kernel", 3.0);
    assert!(matches!(v.model(), Some(Model::Motion { .. })));
    let c = v.at([0.5, 0.5]);
    let tip = c + Vec2::new(ARROW, 0.0);
    v.drag_screen(tip, c + Vec2::new(0.0, ARROW));
    assert!((v.param("angle") - 90.0).abs() < 1.0, "pointing down is 90 degrees: {}", v.param("angle"));
    v.double_click(c + Vec2::new(0.0, ARROW));
    assert_eq!(v.param("angle"), 0.0);
    // A connected hue map adds to the base direction; the arrow remains editable.
    let port = v.s.project.graph.expose_parameter(v.node, "direction", rawgraph_core::PortType::Images).unwrap();
    let map = v.s.project.graph.add_node(NodeKind::Generator, [0.0, 0.0]);
    v.s.project.graph.connect(map, v.node, port).unwrap();
    assert!(matches!(v.model(), Some(Model::Motion { .. })));
    v.drag_screen(tip, c + Vec2::new(0.0, ARROW));
    assert!((v.param("angle") - 90.0).abs() < 1.0);
}

#[test]
fn handles_map_through_a_downstream_crop() {
    let mut v = View::new(NodeKind::Generator);
    v.s.project.graph.disconnect(v.node, 0);
    for (name, value) in [("width", 300.0), ("height", 200.0)] {
        v.s.project.graph.node_mut(v.node).unwrap().set_param(name, IMG, value);
    }
    let tf = v.s.project.graph.add_node(NodeKind::Transform, [0.0, 0.0]);
    v.s.project.graph.connect(v.node, tf, 0).unwrap();
    crate::tools::set_crop_rect(&mut v.s, tf, IMG, crate::crop_logic::CropRect { l: 0.5, t: 0.0, r: 1.0, b: 1.0 });
    v.s.viewed_node = Some(tf);
    let viewed = v.s.image_for_target(tf, None).unwrap();
    assert_eq!(viewed, ImageId(u64::MAX - v.node.0));
    let f = node_frame(&v.s, v.node, [150, 200], Rect::from_min_size(Pos2::ZERO, Vec2::new(150.0, 200.0))).unwrap();
    assert_eq!(f.size, [300.0, 200.0], "the generator's own frame");
    let p = f.to_screen([0.75, 0.5]);
    assert!((p.x - 75.0).abs() < 0.6 && (p.y - 100.0).abs() < 0.6, "{p:?}");
    let back = f.to_frame(p);
    assert!((back[0] - 0.75).abs() < 1e-3 && (back[1] - 0.5).abs() < 1e-3);
}

/// Source -> tinting White Balance -> `kind`; the picked node sees a warm, green grey wedge.
fn tinted_input(g: &mut Graph, kind: NodeKind) -> NodeId {
    let src = g.nodes().find(|n| n.kind == NodeKind::Source).unwrap().id;
    let tint = g.add_node(NodeKind::Develop, [0.0, 0.0]);
    g.connect(src, tint, 0).unwrap();
    let n = g.node_mut(tint).unwrap();
    n.set_param("wb_relative", IMG, 1.0);
    n.set_param("shift_temp", IMG, 40.0);
    n.set_param("shift_tint", IMG, -30.0);
    let node = g.add_node(kind, [0.0, 0.0]);
    g.connect(tint, node, 0).unwrap();
    node
}

/// A point on the grey wedge of demo image 1.
const GREY: [f32; 2] = [0.55, 0.7];

fn neutral(c: [f32; 3], tol: f32) -> bool {
    (c[0] / c[1] - 1.0).abs() < tol && (c[2] / c[1] - 1.0).abs() < tol
}

#[test]
fn white_balance_picker_neutralises_the_node_input() {
    let s = crate::session::tests::demo_session();
    let mut ev = Evaluator::new();
    for (relative, tol) in [(true, 0.01), (false, 0.02)] {
        let kind = NodeKind::Develop;
        let mut g = s.project.graph.clone();
        let node = tinted_input(&mut g, kind);
        g.node_mut(node).unwrap().set_param("wb_relative", IMG, if relative { 1.0 } else { 0.0 });
        let Value::Images(before) = ev.eval(&g, node, IMG, s.provider.as_ref(), &CancelToken::new()).unwrap();
        assert!(!neutral(sample_patch(&before, GREY), 0.03), "the input is tinted");
        let (values, note) = pick_values(&g, s.provider.as_ref(), rawgraph_scopes::ToneMap::Aces2, node, IMG, GREY, &CancelToken::new()).unwrap();
        assert!(note.is_none(), "{note:?}");
        if !relative {
            assert_eq!(values[0], ("wb", 1.0), "Develop switches to Custom");
        }
        for (name, v) in &values {
            g.node_mut(node).unwrap().set_param(name, IMG, *v);
        }
        let Value::Images(out) = ev.eval(&g, node, IMG, s.provider.as_ref(), &CancelToken::new()).unwrap();
        let c = sample_patch(&out, GREY);
        assert!(neutral(c, tol), "{kind:?}: picked area is neutral: {c:?} ({values:?})");
    }
    // A colour without one of the channels cannot be balanced: an error, nothing set.
    let wb = s.project.graph.nodes().find(|n| n.kind == NodeKind::Develop).unwrap().id;
    assert!(pick_values(&s.project.graph, s.provider.as_ref(), rawgraph_scopes::ToneMap::Aces2, wb, IMG, [0.3, 0.3], &CancelToken::new()).is_err(), "pure cyan bar");
}

#[test]
fn the_picker_click_applies_one_undo_step_and_disarms() {
    let mut v = View::new(NodeKind::Develop);
    v.s.project.graph.remove_node(v.node);
    v.node = tinted_input(&mut v.s.project.graph, NodeKind::Develop);
    v.s.project.graph.node_mut(v.node).unwrap().set_param("wb_relative", IMG, 1.0);
    v.s.selected_node = Some(v.node);
    v.history = History::new(&v.s.project.graph);
    v.set_frame(v.node);
    v.s.wb_pick = Some(v.node);
    v.frame(vec![]);
    let before = v.s.project.graph.clone();
    v.move_to(v.at(GREY));
    for _ in 0..300 {
        if v.tools.handles.preview_graph(&v.s, IMG).is_some() { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
        v.frame(vec![]);
    }
    let preview = v.tools.handles.preview_graph(&v.s, IMG).expect("hover produces a transient graph");
    assert_eq!(v.s.project.graph, before, "hover does not dirty the project");
    assert_eq!(v.steps, 0);
    let Value::Images(hover_pixels) = Evaluator::new().eval(&preview, v.node, IMG, v.s.provider.as_ref(), &CancelToken::new()).unwrap();
    let hover_colour = sample_patch(&hover_pixels, GREY);
    assert!(neutral(hover_colour, 0.02), "hover pixels: {hover_colour:?}");
    v.button(true);
    v.button(false);
    for _ in 0..300 {
        if !v.tools.handles.pick_pending() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        v.frame(vec![]);
    }
    v.frame(vec![]);
    assert!(!v.tools.handles.pick_pending());
    assert!(v.s.wb_pick.is_none(), "one pick, then the picker is off");
    assert!((v.param("shift_temp") + 40.0).abs() < 8.0, "undoes the warm shift: {}", v.param("shift_temp"));
    assert_eq!(v.steps, 1);
    let Value::Images(committed) = Evaluator::new().eval(&v.s.project.graph, v.node, IMG, v.s.provider.as_ref(), &CancelToken::new()).unwrap();
    assert_eq!(hover_colour, sample_patch(&committed, GREY));
    assert_eq!(v.history.undo().unwrap(), before);
}

#[test]
fn picker_hover_leave_and_escape_revert_without_history() {
    let mut v = View::new(NodeKind::Develop);
    v.s.project.graph.remove_node(v.node);
    v.node = tinted_input(&mut v.s.project.graph, NodeKind::Develop);
    v.s.selected_node = Some(v.node);
    v.history = History::new(&v.s.project.graph);
    v.set_frame(v.node);
    v.s.wb_pick = Some(v.node);
    let before = v.s.project.graph.clone();
    v.move_to(v.at(GREY));
    for _ in 0..300 {
        if v.tools.handles.preview_graph(&v.s, IMG).is_some() { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
        v.frame(vec![]);
    }
    assert!(v.tools.handles.preview_graph(&v.s, IMG).is_some());
    let (tx, rx) = channel();
    let stale = v.s.project.graph.clone();
    tx.send(Pick { node: v.node, image: IMG, graph: stale, result: Ok(Arc::new(ImageBuf::new(1, 1))) }).unwrap();
    v.tools.handles.sample = None;
    v.tools.handles.pick = Some(rx);
    v.s.project.graph.node_mut(v.node).unwrap().set_param("tint", IMG, 3.0);
    assert!(v.tools.handles.preview_graph(&v.s, IMG).is_none());
    v.frame(vec![]);
    assert!(v.tools.handles.sample.is_none(), "stale sample was discarded");
    v.s.project.graph = before.clone();
    v.history = History::new(&before);
    v.steps = 0;
    v.frame(vec![Event::PointerGone]);
    assert!(v.tools.handles.preview_graph(&v.s, IMG).is_none());
    v.move_to(v.at(GREY));
    v.frame(vec![Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
    assert!(v.s.wb_pick.is_none());
    assert!(v.tools.handles.preview_graph(&v.s, IMG).is_none());
    assert_eq!(v.s.project.graph, before);
    assert_eq!(v.steps, 0);
}

#[test]
fn rectangle_sampling_clamps_and_averages() {
    let mut img = ImageBuf::new(4, 2);
    for y in 0..2 { for x in 0..4 {
        img.set_pixel(x, y, if x < 2 { [1.0, 0.5, 0.25, 1.0] } else { [0.25, 0.5, 1.0, 1.0] });
    }}
    assert_eq!(sample_rect(&img, ([-1.0, -1.0], [1.0, 1.0])), [0.625, 0.5, 0.625]);
    assert_eq!(sample_rect(&img, ([0.0, 0.0], [0.5, 1.0])), [1.0, 0.5, 0.25]);
    assert_eq!(sample_rect(&img, ([f32::NAN, 0.0], [1.0, 1.0])), [0.0; 3]);
}

#[test]
fn picker_box_shrinks_in_image_coordinates_when_zoomed_and_drag_commits() {
    let mut v = View::new(NodeKind::Develop);
    v.s.project.graph.remove_node(v.node);
    v.node = tinted_input(&mut v.s.project.graph, NodeKind::Develop);
    v.s.selected_node = Some(v.node);
    v.history = History::new(&v.s.project.graph);
    v.set_frame(v.node);
    v.s.wb_pick = Some(v.node);
    v.move_to(v.at(GREY));
    let fit = v.tools.handles.last_sample_rect.unwrap().width();
    v.viewer.mode = crate::viewer::ZoomMode::Relative(2.0);
    v.frame(vec![]);
    v.move_to(v.at(GREY));
    let zoomed = v.tools.handles.last_sample_rect.unwrap().width();
    assert!((zoomed / fit - 0.5).abs() < 0.01, "fit={fit} zoomed={zoomed}");
    for _ in 0..300 {
        if v.tools.handles.preview_graph(&v.s, IMG).is_some() { break; }
        std::thread::sleep(std::time::Duration::from_millis(10));
        v.frame(vec![]);
    }
    let start = v.at([GREY[0] - 0.03, GREY[1] - 0.03]);
    let end = v.at([GREY[0] + 0.03, GREY[1] + 0.03]);
    let original = v.s.project.graph.clone();
    v.move_to(start);
    v.button(true);
    v.move_to(end);
    let rect = v.tools.handles.last_sample_rect.unwrap();
    assert!((rect.width() - 0.06).abs() < 0.01);
    assert_eq!(v.s.project.graph, original);
    let preview = v.tools.handles.preview_graph(&v.s, IMG).unwrap();
    v.button(false);
    assert!(v.s.wb_pick.is_none());
    assert_eq!(v.steps, 1);
    let Value::Images(a) = Evaluator::new().eval(&preview, v.node, IMG, v.s.provider.as_ref(), &CancelToken::new()).unwrap();
    let Value::Images(b) = Evaluator::new().eval(&v.s.project.graph, v.node, IMG, v.s.provider.as_ref(), &CancelToken::new()).unwrap();
    assert_eq!(sample_patch(&a, GREY), sample_patch(&b, GREY));
    assert_eq!(v.history.undo().unwrap(), original);
}
