// Geometry and entry tests of the compact slider rows, measured on the real inspector through
// the accessibility tree (widget bounds) and the painted text.
use super::*;
use eframe::egui::{self, accesskit::Role, Event, Modifiers, PointerButton, Pos2, Rect};

struct Frame {
    sliders: Vec<Rect>,
    editors: Vec<Rect>,
    texts: Vec<(String, Rect)>,
    clip: Rect,
}

fn walk(shape: &egui::Shape, into: &mut Vec<(String, Rect)>) {
    match shape {
        egui::Shape::Text(t) => into.push((t.galley.text().to_owned(), Rect::from_min_size(t.pos, t.galley.size()))),
        egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, into)),
        _ => {}
    }
}

struct Rig {
    ctx: egui::Context,
    session: Session,
    width: f32,
    t: f64,
}

impl Rig {
    fn new(width: f32) -> (Self, NodeId) {
        let mut session = crate::session::tests::demo_session();
        let id = session.project.graph.add_node(NodeKind::Generator, [0.0, 0.0]);
        session.selected_node = Some(id);
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut rig = Self { ctx, session, width, t: 0.0 };
        rig.frame(vec![]);
        rig.frame(vec![]);
        (rig, id)
    }
    fn frame(&mut self, events: Vec<Event>) -> Frame {
        self.t += 0.05;
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(self.width, 1600.0));
        let input = egui::RawInput { screen_rect: Some(screen), time: Some(self.t), events, ..Default::default() };
        let session = &mut self.session;
        let out = self.ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| show(ui, session));
        });
        let mut frame = Frame { sliders: vec![], editors: vec![], texts: vec![], clip: screen };
        for c in &out.shapes {
            walk(&c.shape, &mut frame.texts);
        }
        if let Some(update) = &out.platform_output.accesskit_update {
            for (_, node) in &update.nodes {
                let Some(b) = node.bounds() else { continue };
                let r = Rect::from_min_max(Pos2::new(b.x0 as f32, b.y0 as f32), Pos2::new(b.x1 as f32, b.y1 as f32));
                match node.role() {
                    Role::Slider => frame.sliders.push(r),
                    Role::SpinButton => frame.editors.push(r),
                    _ => {}
                }
            }
        }
        out.drop_without_applying_deltas();
        frame
    }
    fn click(&mut self, p: Pos2) {
        self.frame(vec![Event::PointerMoved(p)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
        }
    }
    fn param(&self, id: NodeId, name: &str) -> f32 {
        self.session.project.graph.node(id).unwrap().param(name, self.session.current_image())
    }
}

fn text_rect(f: &Frame, text: &str) -> Rect {
    f.texts.iter().find(|(t, _)| t == text).unwrap_or_else(|| panic!("{text:?} not painted in {:?}", f.texts.iter().map(|t| &t.0).collect::<Vec<_>>())).1
}

/// Every standard-slider row of a Generator panel at `width`: no clipping, no overlap, the value
/// editors share one right edge.
fn check_rows(width: f32) {
    let (mut rig, _) = Rig::new(width);
    let f = rig.frame(vec![]);
    assert!(!f.editors.is_empty() && !f.sliders.is_empty(), "no slider rows found at {width}");
    for r in f.sliders.iter().chain(&f.editors) {
        assert!(r.min.x >= f.clip.min.x - 0.5 && r.max.x <= f.clip.max.x + 0.5, "widget {r:?} clipped at width {width}");
    }
    for (t, r) in &f.texts {
        assert!(r.max.x <= f.clip.max.x + 0.5, "text {t:?} {r:?} clipped at width {width}");
    }
    // Value editors that sit on their own row's right end share one column edge.
    let full: Vec<&Rect> = f.editors.iter().filter(|e| e.width() > 60.0).collect();
    assert!(!full.is_empty(), "no full-width editors at {width}");
    let right = full[0].max.x;
    for e in &full {
        assert!((e.max.x - right).abs() < 0.5, "editors not right aligned at {width}: {:?}", full);
    }
    // Slider and editor of the same row never overlap and the track leaves a usable length.
    for s in &f.sliders {
        assert!(s.width() >= 20.0, "track too short {s:?} at {width}");
        for e in &f.editors {
            assert!(!(s.intersects(*e) && s.shrink(1.0).intersects(e.shrink(1.0))), "slider {s:?} overlaps editor {e:?}");
        }
    }
}

#[test]
fn rows_are_not_clipped_and_editors_are_right_aligned_at_a_normal_width() {
    check_rows(360.0);
    // Two-line layout: label left and editor right on the first line, full-width track below.
    let (mut rig, _) = Rig::new(360.0);
    let f = rig.frame(vec![]);
    let label = text_rect(&f, "Gradient scale (%)");
    let editor = f.editors.iter().find(|e| (e.center().y - label.center().y).abs() < 4.0 && e.min.x > label.max.x).expect("editor shares the label row");
    let slider = f.sliders.iter().find(|s| s.center().y > label.center().y && s.center().y - label.center().y < 40.0).expect("track below the label");
    assert!(label.max.x <= editor.min.x + 1.0 && slider.min.y >= label.max.y - 1.0, "{label:?} {slider:?} {editor:?}");
    assert!(slider.width() > 360.0 - 40.0, "track spans the panel: {slider:?}");
    // The angle is a dial: its number sits on the label's row, on the same right edge.
    let angle = text_rect(&f, "Gradient angle (deg)");
    let number = f.editors.iter().find(|e| (e.center().y - angle.center().y).abs() < 8.0).expect("the angle's number shares the label row");
    assert!((number.max.x - editor.max.x).abs() < 0.5 && angle.max.x < number.min.x, "{angle:?} {number:?} {editor:?}");
}

#[test]
fn rows_are_not_clipped_and_editors_are_right_aligned_at_a_narrow_width() {
    check_rows(220.0);
    // Narrow: nothing wraps; the label may sit above its slider row, never overlapping it.
    let (mut rig, _) = Rig::new(220.0);
    let f = rig.frame(vec![]);
    let label = text_rect(&f, "Gradient angle (deg)");
    assert!(label.height() < 24.0, "label wrapped: {label:?}");
}

#[test]
fn center_x_and_y_are_stacked_with_full_width_tracks_at_every_width() {
    for width in [360.0, 220.0] {
        let (mut rig, _) = Rig::new(width);
        let f = rig.frame(vec![]);
        let cx = text_rect(&f, "Gradient center X (%)");
        let cy = text_rect(&f, "Gradient center Y (%)");
        assert!(cy.min.y > cx.max.y - 1.0, "stacked rows at {width}: {cx:?} {cy:?}");
        let track = |l: Rect| *f.sliders.iter().find(|s| s.center().y > l.center().y && s.center().y - l.center().y < 40.0).expect("track below label");
        for t in [track(cx), track(cy)] {
            assert!(t.width() > width - 40.0, "track keeps the full width at {width}: {t:?}");
        }
    }
}

#[test]
fn typing_a_value_sets_the_parameter() {
    let (mut rig, id) = Rig::new(360.0);
    let f = rig.frame(vec![]);
    let angle = text_rect(&f, "Gradient angle (deg)");
    let editor = *f.editors.iter().find(|e| (e.center().y - angle.center().y).abs() < 4.0).unwrap();
    // Double-click opens the text editor of a DragValue; type and confirm.
    rig.click(editor.center());
    rig.click(editor.center());
    rig.frame(vec![Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }]);
    rig.frame(vec![Event::Text("42".to_owned())]);
    rig.frame(vec![Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
    rig.frame(vec![]);
    assert!((rig.param(id, "gradient_angle") - 42.0).abs() < 1e-3, "{}", rig.param(id, "gradient_angle"));
}

#[test]
fn center_x_and_y_edit_independently() {
    let (mut rig, id) = Rig::new(360.0);
    let f = rig.frame(vec![]);
    let editor_of = |text: &str| { let l = text_rect(&f, text); *f.editors.iter().find(|e| (e.center().y - l.center().y).abs() < 4.0 && e.min.x > l.max.x).expect("editor on the label row") };
    let (ex, ey) = (editor_of("Gradient center X (%)"), editor_of("Gradient center Y (%)"));
    let type_into = |rig: &mut Rig, r: Rect, text: &str| {
        rig.click(r.center());
        rig.click(r.center());
        rig.frame(vec![Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }]);
        rig.frame(vec![Event::Text(text.to_owned())]);
        rig.frame(vec![Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        rig.frame(vec![]);
    };
    type_into(&mut rig, ex, "20");
    assert!((rig.param(id, "gradient_center_x") - 20.0).abs() < 1e-3 && (rig.param(id, "gradient_center_y") - 50.0).abs() < 1e-3);
    type_into(&mut rig, ey, "80");
    assert!((rig.param(id, "gradient_center_x") - 20.0).abs() < 1e-3 && (rig.param(id, "gradient_center_y") - 80.0).abs() < 1e-3);
    // The ranges are unchanged: -100..=200 % clamps an out-of-range entry.
    type_into(&mut rig, ex, "500");
    assert!((rig.param(id, "gradient_center_x") - 200.0).abs() < 1e-3);
}
