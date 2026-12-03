#[cfg(test)]
use rawgraph_scope_views::two_line_slider::show;
pub use rawgraph_scope_views::two_line_slider::two_line;

/// Drives a two-line slider found by its label text through real pointer events.
#[cfg(test)]
pub(crate) mod testing {
    use eframe::egui::{self, Event, Modifiers, PointerButton, Pos2, Rect, Vec2};

    fn find_text(out: &egui::FullOutput, text: &str) -> Option<Rect> {
        fn visit(shape: &egui::Shape, text: &str, found: &mut Option<Rect>) {
            match shape {
                egui::Shape::Text(t) if t.galley.job.text == text => *found = Some(Rect::from_min_size(t.pos, t.galley.size())),
                egui::Shape::Vec(shapes) => for s in shapes { visit(s, text, found); },
                _ => {}
            }
        }
        let mut found = None;
        for s in &out.shapes { visit(&s.shape, text, &mut found); }
        found
    }

    /// Horizontal extent `(left, right, y)` of the 4 px track line painted closest below `label`.
    fn find_track(out: &egui::FullOutput, label: Rect) -> Option<(f32, f32, f32)> {
        fn visit(shape: &egui::Shape, label: Rect, best: &mut Option<(f32, f32, f32)>) {
            match shape {
                egui::Shape::LineSegment { points, stroke } if stroke.width == 4.0 && points[0].y > label.center().y && (points[0].x - label.left()).abs() < 40.0 => {
                    if best.is_none_or(|b| points[0].y < b.2) { *best = Some((points[0].x, points[1].x, points[0].y)); }
                }
                egui::Shape::Vec(shapes) => for s in shapes { visit(s, label, best); },
                _ => {}
            }
        }
        let mut best = None;
        for s in &out.shapes { visit(&s.shape, label, &mut best); }
        best
    }

    pub struct Rig { ctx: egui::Context, time: f64, pub width: f32, pub label: Rect, track: (f32, f32, f32) }

    impl Rig {
        /// Warms up four frames, then locates `label` and the track line below it.
        pub fn new(width: f32, label: &str, ui_fn: impl FnMut(&mut egui::Ui)) -> Self { Self::with_setup(width, label, |_| {}, ui_fn) }

        /// Like `new`, with `setup` run on the fresh context before the first frame.
        pub fn with_setup(width: f32, label: &str, setup: impl FnOnce(&egui::Context), mut ui_fn: impl FnMut(&mut egui::Ui)) -> Self {
            let mut rig = Self { ctx: egui::Context::default(), time: 0.0, width, label: Rect::NOTHING, track: (0.0, 0.0, 0.0) };
            setup(&rig.ctx);
            for _ in 0..3 { rig.frame(vec![], &mut ui_fn); }
            let out = rig.frame(vec![], &mut ui_fn);
            rig.label = find_text(&out, label).unwrap_or_else(|| panic!("label {label:?} was not painted"));
            rig.track = find_track(&out, rig.label).unwrap_or_else(|| panic!("no track below {label:?}"));
            rig
        }

        pub fn frame(&mut self, events: Vec<Event>, ui_fn: &mut impl FnMut(&mut egui::Ui)) -> egui::FullOutput {
            self.time += 0.05;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(self.width, 900.0))), time: Some(self.time), events, ..Default::default() };
            let mut out = self.ctx.run_ui(input, |ui| { egui::CentralPanel::default().show(ui, |ui| ui_fn(ui)); });
            out.textures_delta.clear();
            out
        }

        /// Point on the painted track at `fraction` of its length.
        pub fn track(&self, fraction: f32) -> Pos2 {
            let (l, r, y) = self.track;
            Pos2::new(l + (r - l) * fraction, y)
        }

        /// Track length in points, to assert the track spans the available width.
        pub fn track_len(&self) -> f32 { self.track.1 - self.track.0 }

        fn button(p: Pos2, pressed: bool) -> Event { Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE } }

        pub fn click(&mut self, p: Pos2, ui_fn: &mut impl FnMut(&mut egui::Ui)) {
            self.frame(vec![Event::PointerMoved(p)], ui_fn);
            self.frame(vec![Self::button(p, true)], ui_fn);
            self.frame(vec![Self::button(p, false)], ui_fn);
        }

        pub fn drag(&mut self, from: Pos2, to: Pos2, ui_fn: &mut impl FnMut(&mut egui::Ui)) {
            self.frame(vec![Event::PointerMoved(from)], ui_fn);
            self.frame(vec![Self::button(from, true)], ui_fn);
            self.frame(vec![Event::PointerMoved(to)], ui_fn);
            self.frame(vec![Self::button(to, false)], ui_fn);
        }
    }

    /// Real-pointer check shared by every surface: dragging the track edits the value (both
    /// directions), and a double-click on the label resets it to `default`.
    pub fn assert_drag_and_label_reset(width: f32, label: &str, default: f32, draw: impl FnMut(&mut egui::Ui) -> f32) {
        assert_drag_and_label_reset_with(width, label, default, |_| {}, draw);
    }

    pub fn assert_drag_and_label_reset_with(width: f32, label: &str, default: f32, setup: impl FnOnce(&egui::Context), mut draw: impl FnMut(&mut egui::Ui) -> f32) {
        let last = std::cell::Cell::new(f32::NAN);
        let mut ui_fn = |ui: &mut egui::Ui| last.set(draw(ui));
        let mut rig = Rig::with_setup(width, label, setup, &mut ui_fn);
        let read = || last.get();
        let start = read();
        rig.drag(rig.track(0.15), rig.track(0.9), &mut ui_fn);
        rig.frame(vec![], &mut ui_fn);
        let high = read();
        assert_ne!(high, start, "{label}: dragging the track did not edit the value");
        rig.drag(rig.track(0.5), rig.track(0.1), &mut ui_fn);
        rig.frame(vec![], &mut ui_fn);
        let low = read();
        assert!(low < high, "{label}: dragging left must lower the value ({low} vs {high})");
        assert!((low - default).abs() > 1e-3, "{label}: fixture must leave the default");
        let p = rig.label.center();
        rig.click(p, &mut ui_fn);
        rig.click(p, &mut ui_fn);
        rig.frame(vec![], &mut ui_fn);
        assert!((read() - default).abs() < 1e-3, "{label}: label double-click must reset to {default}, got {}", read());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_scope_views::two_line_slider::{position, value_at};
    use eframe::egui::{self, Pos2, Sense, Vec2};
    use egui::{Event, Modifiers, PointerButton, Rect};
    struct Harness { ctx: egui::Context, value: f32, t: f64, track: Rect, label: Rect, id: egui::Id }
    impl Harness {
        fn new() -> Self { let mut h = Self { ctx: egui::Context::default(), value: 0.5, t: 0.0, track: Rect::NOTHING, label: Rect::NOTHING, id: egui::Id::NULL }; h.frame(vec![]); h.frame(vec![]); h }
        fn frame(&mut self, events: Vec<Event>) {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 200.0))), time: Some(self.t), events, ..Default::default() };
            self.t += 0.04;
            let out = self.ctx.run_ui(input, |ui| { egui::CentralPanel::default().show(ui, |ui| { ui.horizontal(|ui| {
                let label = ui.add(egui::Label::new("Test").sense(Sense::click())); self.label = label.rect;
                let response = show(ui, &mut self.value, 0.0..=1.0, 0.25, false, &label, 120.0, 3); self.track = response.rect; self.id = response.id;
            }); }); });
            out.drop_without_applying_deltas();
        }
        fn click(&mut self, p: Pos2) { self.frame(vec![Event::PointerMoved(p)]); for pressed in [true, false] { self.frame(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]); } }
    }
    #[test]
    fn two_line_uses_full_width_at_narrow_and_wide_sizes() {
        for width in [180.0, 420.0] {
            let ctx = egui::Context::default();
            let mut value = 0.5;
            for _ in 0..2 {
                let output = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 200.0))), ..Default::default() }, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let available = ui.available_width();
                        let bounds = two_line(ui, &mut value, 0.0..=1.0, 0.25, false, "Exposure", 3).rect;
                        assert!((bounds.width() - available).abs() < 1.0, "{bounds:?} vs {available}");
                        assert!(bounds.height() >= 2.0 * ui.spacing().interact_size.y);
                    });
                });
                output.drop_without_applying_deltas();
            }
        }
    }
    #[test]
    fn paired_two_line_tracks_are_full_width_and_distinct() {
        let ctx = egui::Context::default();
        let mut values = [0.2, 0.8];
        for width in [180.0, 420.0] {
            for _ in 0..2 {
                let output = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 240.0))), ..Default::default() }, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let available = ui.available_width();
                        let a = two_line(ui, &mut values[0], 0.0..=1.0, 0.5, false, "X", 3);
                        let b = two_line(ui, &mut values[1], 0.0..=1.0, 0.5, false, "Y", 3);
                        assert!((a.rect.width() - available).abs() < 1.0);
                        assert!((b.rect.width() - available).abs() < 1.0);
                        assert!(a.rect.bottom() <= b.rect.top());
                        assert_ne!(a.id, b.id);
                    });
                });
                output.drop_without_applying_deltas();
            }
        }
    }
    #[test]
    fn two_line_keyboard_reset_and_numeric_entry() {
        let ctx = egui::Context::default();
        let mut value = 0.5;
        let mut time = 0.0;
        let mut rect = Rect::NOTHING;
        let mut id = egui::Id::NULL;
        let mut frame = |value: &mut f32, events: Vec<Event>| {
            time += 0.05;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 200.0))), time: Some(time), events, ..Default::default() };
            let output = ctx.run_ui(input, |ui| { egui::CentralPanel::default().show(ui, |ui| {
                let response = two_line(ui, value, 0.0..=1.0, 0.25, false, "Exposure", 3);
                rect = response.rect;
                id = response.id;
            }); });
            output.drop_without_applying_deltas();
            (rect, id)
        };
        frame(&mut value, vec![]);
        let (r, track_id) = frame(&mut value, vec![]);
        ctx.memory_mut(|m| m.request_focus(track_id));
        frame(&mut value, vec![Event::Key { key: egui::Key::ArrowRight, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert!(value > 0.5);
        let p = Pos2::new(r.left() + 40.0, r.bottom() - 9.0);
        for _ in 0..2 {
            frame(&mut value, vec![Event::PointerMoved(p)]);
            for pressed in [true, false] { frame(&mut value, vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]); }
        }
        assert!((value - 0.25).abs() < 0.001);
        let p = Pos2::new(r.right() - 30.0, r.top() + 9.0);
        frame(&mut value, vec![Event::PointerMoved(p)]);
        for pressed in [true, false] { frame(&mut value, vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]); }
        frame(&mut value, vec![Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }, Event::Text("0.75".into()), Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert!((value - 0.75).abs() < 0.001, "numeric entry: {value}");
    }
    #[test]
    fn track_and_label_double_click_reset() {
        let mut h = Harness::new(); let p = h.track.left_center() + Vec2::new(75.0, 0.0);
        h.click(p); h.click(p); assert!((h.value - 0.25).abs() < 0.001);
        h.value = 0.8; let p = h.label.center(); h.click(p); h.click(p); assert!((h.value - 0.25).abs() < 0.001);
    }
    #[test]
    fn click_drag_and_keyboard_change_value() {
        let mut h = Harness::new(); let p = h.track.left_center() + Vec2::new(20.0, 0.0);
        h.click(p); assert!(h.value < 0.3);
        h.frame(vec![Event::PointerMoved(p), Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        let q = p + Vec2::new(60.0, 0.0); h.frame(vec![Event::PointerMoved(q)]); assert!(h.value > 0.5);
        h.frame(vec![Event::PointerButton { pos: q, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        h.ctx.memory_mut(|m| m.request_focus(h.id));
        let before = h.value;
        h.frame(vec![Event::Key { key: egui::Key::ArrowRight, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert!(h.value > before);
    }
    #[test]
    fn focused_slider_keeps_arrows_from_gallery() {
        let mut h = Harness::new();
        h.ctx.memory_mut(|m| m.request_focus(h.id));
        h.frame(vec![]); // Register the focused widget's arrow-key filter.
        assert!(!crate::filmstrip::gallery_keyboard_available(&h.ctx));
        let before = h.value;
        h.frame(vec![Event::Key { key: egui::Key::ArrowRight, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert!(h.value > before);
        h.ctx.memory_mut(|m| m.surrender_focus(h.id));
        assert!(crate::filmstrip::gallery_keyboard_available(&h.ctx));
    }
    #[test]
    fn log_mapping_and_default_are_consistent() {
        assert_eq!(value_at(0.0, 0.0, 100.0, true), 0.0);
        assert_eq!(value_at(1.0, 0.0, 100.0, true), 100.0);
        assert!((value_at(0.1, 0.0, 100.0, true) - 0.1).abs() < 0.0001);
        assert!((position(10.0, 1.0, 100.0, true) - 0.5).abs() < 0.0001);
        assert!((value_at(0.5, 1.0, 100.0, true) - 10.0).abs() < 0.0001);
    }
}