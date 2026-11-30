use crate::compare::{self, Half, SharedView};
use crate::handles::Handles;
use crate::history::History;
use crate::session::Session;
use crate::viewer::Viewer;
use eframe::egui::{self, Event, Modifiers, PointerButton, Pos2, Rect, Vec2};
use rawgraph_core::{ImageId, NodeId, NodeKind};

struct Split {
    ctx: egui::Context,
    session: Session,
    node: NodeId,
    other: NodeId,
    viewer: Viewer,
    view: SharedView,
    handles: [Handles; 2],
    history: History,
    pins: [Option<NodeId>; 2],
    controls: bool,
    pos: Pos2,
    time: f64,
    steps: usize,
}
impl Split {
    fn new() -> Self {
        let mut session = crate::session::tests::demo_session_four();
        let src = session.node_by_index(0).unwrap();
        let node = session.project.graph.add_node(NodeKind::Generator, [0.0, 0.0]);
        session.project.graph.connect(src, node, 0).unwrap();
        session.selected = Some(ImageId(1));
        session.selected_node = Some(node);
        let history = History::new(&session.project.graph);
        let mut s = Self { ctx: egui::Context::default(), session, node, other: src, viewer: Viewer::default(), view: SharedView::default(), handles: Default::default(), history, pins: [None, None], controls: true, pos: Pos2::ZERO, time: 0.0, steps: 0 };
        s.frame(vec![]); s.frame(vec![]); s
    }
    fn frame(&mut self, events: Vec<Event>) {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0))), time: Some(self.time), events, ..Default::default() };
        self.time += 0.04;
        let targets = self.pins.map(|node| self.session.viewer_target(None, node));
        let out = self.ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                let half = || Half { texture: Some(egui::TextureId::Managed(0)), size: [300, 200], uv: None, badge: None, label: String::new(), entry: None, note: None, tag: "TEST" };
                compare::show_with_handles(ui, &mut self.view, &mut self.viewer, [&half(), &half()], &mut self.handles, &mut self.session, targets, self.controls);
            });
        });
        out.drop_without_applying_deltas();
        let gesture = self.ctx.input(|i| i.pointer.any_down()) || self.ctx.dragged_id().is_some();
        if self.history.commit_if_changed(&self.session.project.graph, gesture) { self.steps += 1; }
    }
    fn move_to(&mut self, p: Pos2) { self.pos = p; self.frame(vec![Event::PointerMoved(p)]); }
    fn button(&mut self, pressed: bool) { self.frame(vec![Event::PointerButton { pos: self.pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]); }
    fn drag(&mut self, from: Pos2, to: Pos2) {
        self.move_to(from); self.button(true);
        for i in 1..=8 { self.move_to(from + (to - from) * (i as f32 / 8.0)); }
        self.button(false); self.frame(vec![]);
    }
    fn center(pane: usize) -> Pos2 { Pos2::new(if pane == 0 { 224.5 } else { 675.5 }, 300.0) }
    fn x(&self) -> f32 { self.session.project.graph.node(self.node).unwrap().param("gradient_center_x", ImageId(1)) }
}

#[test]
fn split_handles_drag_both_panes_and_undo_once() {
    for pane in 0..2 {
        let mut s = Split::new();
        let before = s.x();
        let view = s.view;
        let start = Split::center(pane);
        s.drag(start, start + Vec2::new(55.0, 10.0));
        assert!(s.x() > before + 1.0, "pane {pane}: {} -> {}", before, s.x());
        assert_eq!(s.steps, 1);
        assert_eq!(s.view, view);
        s.session.project.graph = s.history.undo().unwrap();
        assert!((s.x() - before).abs() < 0.01);
    }
}

#[test]
fn split_handles_ignore_unrelated_and_closed() {
    let mut s = Split::new();
    s.pins[0] = Some(s.other);
    let before = s.x();
    let p = Split::center(0);
    s.drag(p, p + Vec2::new(50.0, 0.0));
    assert_eq!(s.x(), before);
    s.view = SharedView::default();
    s.controls = false;
    let p = Split::center(1);
    s.drag(p, p + Vec2::new(50.0, 0.0));
    assert_eq!(s.x(), before);
}

#[test]
fn split_drag_crossing_divider_keeps_original_frame() {
    let mut s = Split::new();
    s.pins[1] = Some(s.other);
    let before = s.x();
    let view = s.view;
    s.drag(Split::center(0), Pos2::new(510.0, 300.0));
    assert!(s.x() > before + 10.0);
    assert_eq!(s.steps, 1);
    assert_eq!(s.view, view);
}

#[test]
fn split_double_click_resets_in_the_pane_it_happens_in() {
    for pane in 0..2 {
        let mut s = Split::new();
        let before = s.x();
        let start = Split::center(pane);
        let moved = start + Vec2::new(55.0, 0.0);
        s.drag(start, moved);
        assert!(s.x() > before + 1.0);
        for _ in 0..2 {
            s.move_to(moved);
            s.button(true);
            s.button(false);
        }
        s.frame(vec![]);
        assert!((s.x() - before).abs() < 0.01, "pane {pane}: double-click resets the centre: {}", s.x());
    }
}

#[test]
fn split_scroll_and_zoom_are_ignored_while_a_handle_is_dragged() {
    let mut s = Split::new();
    let view = s.view;
    let start = Split::center(0);
    s.move_to(start);
    s.button(true);
    s.move_to(start + Vec2::new(30.0, 0.0));
    s.frame(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: Vec2::new(0.0, 3.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Modifiers::NONE }]);
    s.frame(vec![Event::Zoom(1.5)]);
    s.frame(vec![]);
    assert_eq!(s.view, view, "the pair keeps its zoom and pan during a handle drag");
    assert_eq!(s.viewer.navigation_step, 0, "scrolling does not step to another photo during a handle drag");
    s.button(false);
}
