//! A dial for angles that go all the way round: drag around the centre to turn it. Past the end
//! of the range it carries on at the other end instead of stopping, so there is no jump to fight.
use eframe::egui::{self, Pos2, Sense, Stroke, Vec2};

/// `v` wrapped into `min..max` (a full turn; the upper end is the lower end).
pub fn wrap(v: f32, min: f32, max: f32) -> f32 {
    let turn = max - min;
    if !v.is_finite() || turn <= 0.0 {
        return min;
    }
    min + (v - min).rem_euclid(turn)
}

#[cfg(test)]
pub fn rect(ctx: &egui::Context, id: egui::Id) -> Option<egui::Rect> {
    ctx.data(|d| d.get_temp(id.with("dial_rect")))
}

/// The number field and the dial, in that order (callers lay the row out from the right, so the
/// number sits on the right edge like every other value). The angle is measured like the picture
/// shows it: 0 points right, 90 points down. Returns true when the value changed. `label` resets on a double-click
/// like the dial itself.
pub fn show(ui: &mut egui::Ui, id: egui::Id, value: &mut f32, range: std::ops::RangeInclusive<f32>, default: f32, label: &egui::Response, editor_width: f32) -> bool {
    let (min, max) = (*range.start(), *range.end());
    let before = *value;
    // The number: typing or dragging past an end carries on at the other end.
    let mut typed = *value;
    let editor = ui.add_sized([editor_width, ui.spacing().interact_size.y], egui::DragValue::new(&mut typed).speed(0.5).max_decimals(1).suffix("\u{b0}"));
    if editor.changed() {
        *value = wrap(typed, min, max);
    }
    let side = ui.spacing().interact_size.y + 8.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click_and_drag());
    let response = response.on_hover_text("Drag around the centre to turn. Double-click to reset.");
    response.widget_info(|| egui::WidgetInfo::slider(true, f64::from(*value), "Angle"));
    // Tests find the dial through this; it is one rectangle per dial.
    ui.data_mut(|d| d.insert_temp(id.with("dial_rect"), rect));
    let centre = rect.center();
    if response.double_clicked() || label.double_clicked() {
        *value = default;
    } else if response.dragged() || response.is_pointer_button_down_on() {
        if let Some(p) = response.interact_pointer_pos() {
            let v = p - centre;
            // Too close to the centre the direction is noise: wait until the pointer has left it.
            if v.length() > 3.0 {
                *value = wrap(v.y.atan2(v.x).to_degrees(), min, max);
            }
        }
    }
    if response.clicked() {
        response.request_focus();
    }
    if response.has_focus() {
        let step = ui.input(|i| {
            let size = if i.modifiers.shift { 10.0 } else { 1.0 };
            let forward = i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::ArrowUp);
            let back = i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::ArrowDown);
            (forward as i32 - back as i32) as f32 * size
        });
        if step != 0.0 {
            *value = wrap(*value + step, min, max);
        }
    }
    let visuals = ui.style().interact(&response);
    let painter = ui.painter();
    let radius = side * 0.5 - 1.5;
    painter.circle(centre, radius, visuals.bg_fill, Stroke::new(1.0, visuals.fg_stroke.color.gamma_multiply(0.6)));
    if response.has_focus() {
        painter.circle_stroke(centre, radius + 1.0, Stroke::new(1.5, ui.visuals().selection.stroke.color));
    }
    let a = value.to_radians();
    let tip = centre + Vec2::new(a.cos(), a.sin()) * (radius - 2.0);
    painter.line_segment([centre, tip], Stroke::new(2.0, ui.visuals().selection.stroke.color));
    painter.circle_filled(tip, 2.5, ui.visuals().selection.stroke.color);
    painter.circle_filled(Pos2::new(centre.x, centre.y), 1.5, visuals.fg_stroke.color);

    (*value - before).abs() > f32::EPSILON
}

#[cfg(test)]
mod tests {
    use super::wrap;

    #[test]
    fn angles_wrap_into_the_range_in_both_directions() {
        assert_eq!(wrap(190.0, -180.0, 180.0), -170.0);
        assert_eq!(wrap(-190.0, -180.0, 180.0), 170.0);
        assert_eq!(wrap(370.0, 0.0, 360.0), 10.0);
        assert_eq!(wrap(-10.0, 0.0, 360.0), 350.0);
        assert_eq!(wrap(45.0, 0.0, 360.0), 45.0);
        assert_eq!(wrap(f32::NAN, 0.0, 360.0), 0.0);
    }
}
