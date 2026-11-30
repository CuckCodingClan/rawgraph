use super::*;
use eframe::egui::{Event, Modifiers, PointerButton};

struct Rig {
    ctx: egui::Context,
    id: egui::Id,
    value: [f32; 3],
    t: f64,
    changes: usize,
}

impl Rig {
    fn new(value: [f32; 3]) -> Self {
        let mut r = Self { ctx: egui::Context::default(), id: egui::Id::unique("picker-test"), value, t: 0.0, changes: 0 };
        r.frame(vec![]);
        r.frame(vec![]);
        r
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.t += 0.05;
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, 500.0))), time: Some(self.t), events, ..Default::default() };
        let (id, value, changes) = (self.id, &mut self.value, &mut self.changes);
        let out = self.ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                if show(ui, id, value) {
                    *changes += 1;
                }
            });
        });
        out.drop_without_applying_deltas();
    }

    fn button(&mut self, pos: Pos2, pressed: bool) {
        self.frame(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
    }

    fn click(&mut self, pos: Pos2) {
        self.frame(vec![Event::PointerMoved(pos)]);
        self.button(pos, true);
        self.button(pos, false);
        self.frame(vec![]);
    }

    /// Opens the picker with a click on the swatch button (the first widget of the panel).
    fn open(&mut self) -> Layout {
        assert!(layout(&self.ctx, self.id).is_none(), "the picker is closed at first");
        self.click(Pos2::new(20.0, 16.0));
        self.frame(vec![]);
        layout(&self.ctx, self.id).expect("a click on the swatch opens the picker")
    }

    fn at(rect: Rect, u: f32, v: f32) -> Pos2 {
        Pos2::new(rect.left() + u * rect.width(), rect.top() + v * rect.height())
    }
}

#[test]
fn hex_and_display_hsv_round_trip() {
    assert_eq!(parse_hex("#FF8000"), parse_hex("ff8000"));
    assert_eq!(hex(parse_hex("FF8000").unwrap()), "#FF8000");
    assert!(parse_hex("#GG0000").is_none() && parse_hex("#FFF").is_none());
    let source = [0.75, 0.25, 0.5];
    for (a, b) in source.into_iter().zip(from_hsv(to_hsv(source))) {
        assert!((a - b).abs() < 1e-5);
    }
}

#[test]
fn dragging_in_the_square_sets_saturation_and_value_and_keeps_the_hue() {
    let mut r = Rig::new([1.0, 0.0, 0.0]);
    let l = r.open();
    assert_eq!(r.changes, 0, "opening edits nothing");
    let from = Rig::at(l.square, 0.9, 0.1);
    r.frame(vec![Event::PointerMoved(from)]);
    r.button(from, true);
    let mut seen = vec![];
    for i in 1..=5 {
        let p = Rig::at(l.square, 0.9 - 0.1 * i as f32, 0.1 + 0.1 * i as f32);
        r.frame(vec![Event::PointerMoved(p)]);
        seen.push(r.value);
    }
    let to = Rig::at(l.square, 0.4, 0.6);
    r.button(to, false);
    seen.dedup();
    assert!(seen.len() >= 4, "the colour follows the pointer while dragging: {seen:?}");
    let hsv = to_hsv(r.value);
    assert!((hsv[1] - 0.4).abs() < 0.02 && (hsv[2] - 0.4).abs() < 0.02, "saturation and value from the position: {hsv:?}");
    assert!(hsv[0].abs() < 0.01 || (hsv[0] - 1.0).abs() < 0.01, "still red: {hsv:?}");
    let before = r.changes;
    r.frame(vec![]);
    r.frame(vec![]);
    assert_eq!(r.changes, before, "nothing changes after the release");
}

#[test]
fn the_hue_strip_changes_only_the_hue_and_grey_keeps_it() {
    let mut r = Rig::new([0.8, 0.2, 0.2]);
    let l = r.open();
    let before = to_hsv(r.value);
    r.click(Rig::at(l.strip, 0.5, 1.0 / 3.0));
    let after = to_hsv(r.value);
    assert!((after[0] - 1.0 / 3.0).abs() < 0.02, "a third down the strip is green: {after:?}");
    assert!((after[1] - before[1]).abs() < 0.01 && (after[2] - before[2]).abs() < 0.01, "saturation and value stay: {before:?} -> {after:?}");
    // Down to black and back up: the hue is remembered although black has none.
    r.click(Rig::at(l.square, 0.6, 1.0));
    assert_eq!(color(r.value), Color32::BLACK);
    r.click(Rig::at(l.square, 0.6, 0.2));
    let back = to_hsv(r.value);
    assert!((back[0] - 1.0 / 3.0).abs() < 0.02, "still green after black: {back:?}");
}

#[test]
fn the_previous_swatch_goes_back_and_out_of_range_values_survive_until_edited() {
    // A scene value above 1 (the Generator allows -4..4).
    let original = [2.5, 0.25, -0.5];
    let mut r = Rig::new(original);
    let l = r.open();
    r.frame(vec![]);
    assert_eq!(r.value, original, "looking at the colour does not clamp it");
    r.click(Rig::at(l.square, 0.5, 0.5));
    assert_ne!(r.value, original);
    assert!(r.value.iter().all(|v| (0.0..=1.0).contains(v)), "an edited colour is a display colour: {:?}", r.value);
    r.click(l.previous.center());
    assert_eq!(r.value, original, "the previous swatch restores the exact stored values");
}

#[test]
fn typing_a_hex_value_sets_the_colour() {
    let mut r = Rig::new([0.0, 0.0, 0.0]);
    let l = r.open();
    r.click(l.hex.center());
    let select_all = Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND };
    r.frame(vec![select_all]);
    r.frame(vec![Event::Text("#3366CC".to_owned())]);
    r.frame(vec![]);
    assert_eq!(color(r.value), Color32::from_rgb(0x33, 0x66, 0xCC));
    assert_eq!(hex(r.value), "#3366CC");
}
