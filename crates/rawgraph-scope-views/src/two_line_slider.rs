//! Fine slider: an explicit click-and-drag target, independent of the value editor.
use egui::{self, Pos2, Sense, Stroke, Vec2};

// Scope the gesture to one control: egui's pointer click count is shared
// across widgets, so a click on another control can continue that sequence.
fn double_click(ui: &egui::Ui, response: &egui::Response) -> bool {
    if !response.clicked() { return false; }
    let Some(pos) = response.interact_pointer_pos() else { return false; };
    let time = ui.input(|i| i.time);
    let id = response.id.with("reset-click");
    ui.data_mut(|data| {
        let previous = data.get_temp::<(f64, Pos2)>(id);
        let reset = previous.is_some_and(|(t, p)| time - t <= 0.35 && p.distance(pos) <= 6.0);
        if reset { data.remove::<(f64, Pos2)>(id); } else { data.insert_temp(id, (time, pos)); }
        reset
    })
}

#[doc(hidden)]
pub fn position(value: f32, min: f32, max: f32, log: bool) -> f32 {
    let v = value.clamp(min, max);
    if log && min > 0.0 { (v / min).ln() / (max / min).ln() }
    else if log && min == 0.0 { (v / max).cbrt() }
    else { (v - min) / (max - min) }
}

#[doc(hidden)]
pub fn value_at(t: f32, min: f32, max: f32, log: bool) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if log && min > 0.0 { min * (max / min).powf(t) }
    else if log && min == 0.0 { max * t.powi(3) }
    else { min + t * (max - min) }
}

/// Draw a slider and an independently editable numeric field. The caller draws the label.
#[allow(clippy::too_many_arguments)]
pub fn show(ui: &mut egui::Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, default: f32, log: bool, label: &egui::Response, width: f32, decimals: usize) -> egui::Response {
    show_with_editor_width(ui, value, range, default, log, label, width, decimals, None)
}

#[allow(clippy::too_many_arguments)]
pub fn show_with_editor_width(ui: &mut egui::Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, default: f32, log: bool, label: &egui::Response, width: f32, decimals: usize, editor_width: Option<f32>) -> egui::Response {
    show_impl(ui, value, range, default, log, label, width, decimals, editor_width, true)
}

#[allow(clippy::too_many_arguments)]
fn show_impl(ui: &mut egui::Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, default: f32, log: bool, label: &egui::Response, width: f32, decimals: usize, editor_width: Option<f32>, with_editor: bool) -> egui::Response {
    ui.horizontal(|ui| {
    let (min, max) = (*range.start(), *range.end());
    let original = *value;
    let mut track_response = ui.allocate_response(Vec2::new(width.max(20.0), ui.spacing().interact_size.y), Sense::click_and_drag());
    ui.ctx().data_mut(|d| d.insert_temp(track_response.id.with("fine-slider"), true));
    let rect = track_response.rect;
    let left = rect.left() + 6.0;
    let right = rect.right() - 6.0;
    let reset_track = double_click(ui, &track_response);
    let reset_label = double_click(ui, label);
    if reset_track || reset_label {
        *value = default.clamp(min, max);
    } else if track_response.clicked() || track_response.dragged() {
        if let Some(p) = track_response.interact_pointer_pos() {
            *value = value_at((p.x - left) / (right - left), min, max, log);
        }
    }
    if track_response.has_focus() {
        // Arrow keys adjust this slider rather than navigating to another widget.
        ui.memory_mut(|m| m.set_focus_lock_filter(track_response.id, egui::EventFilter {
            horizontal_arrows: true,
            vertical_arrows: true,
            ..Default::default()
        }));
        let delta = ui.input(|i| {
            (i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::ArrowUp)) as i32
                - (i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::ArrowDown)) as i32
        });
        if delta != 0 { *value = value_at(position(*value, min, max, log) + delta as f32 * 0.01, min, max, log); }
        if ui.input(|i| i.key_pressed(egui::Key::Home)) { *value = min; }
        if ui.input(|i| i.key_pressed(egui::Key::End)) { *value = max; }
    }
    let y = rect.center().y;
    let x = left + (right - left) * position(*value, min, max, log);
    let base = left + (right - left) * position(default, min, max, log);
    let painter = ui.painter();
    if track_response.has_focus() {
        painter.rect_stroke(rect.shrink(1.0), 3.0, Stroke::new(2.0, ui.visuals().selection.stroke.color), egui::StrokeKind::Inside);
    }
    painter.line_segment([Pos2::new(left, y), Pos2::new(right, y)], Stroke::new(4.0, ui.visuals().widgets.inactive.bg_fill));
    painter.line_segment([Pos2::new(base, y), Pos2::new(x, y)], Stroke::new(4.0, ui.visuals().selection.bg_fill));
    painter.circle_filled(Pos2::new(x, y), 6.0, ui.visuals().widgets.active.fg_stroke.color);
    track_response.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), *value as f64, ""));
    track_response = track_response.labelled_by(label.id);
    let edit = with_editor.then(|| {
        let editor = egui::DragValue::new(value).range(min..=max).speed((max - min) as f64 / 500.0).max_decimals(decimals);
        if let Some(width) = editor_width { ui.add_sized([width, ui.spacing().interact_size.y], editor) } else { ui.add(editor) }.labelled_by(label.id)
    });
    if *value != original { track_response.mark_changed(); }
    let track_response = track_response.on_hover_text("Drag or use arrow keys; double-click to reset");
    if let Some(edit) = edit { track_response | edit } else { track_response }
    }).inner
}

/// Label and editable value above a full-width track.
#[allow(clippy::too_many_arguments)]
pub fn two_line(ui: &mut egui::Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, default: f32, log: bool, label: &str, decimals: usize) -> egui::Response {
    let original = *value;
    let width = ui.available_width();
    let (label_resp, edit) = ui.horizontal(|ui| {
        ui.set_width(width);
        let label_resp = ui.add(egui::Label::new(label).sense(Sense::click())).on_hover_text("Double-click to reset to the default");
        let edit = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_sized([64.0, ui.spacing().interact_size.y], egui::DragValue::new(value).range(range.clone()).speed((*range.end() - *range.start()) as f64 / 500.0).max_decimals(decimals))
        }).inner.labelled_by(label_resp.id);
        (label_resp, edit)
    }).inner;
    let mut track = show_impl(ui, value, range, default, log, &label_resp, width, decimals, None, false);
    if *value != original { track.mark_changed(); }
    track | edit
}
