//! One colour picker for every colour control: a swatch button that opens a saturation / value
//! square, a hue strip, new / previous swatches, a hex field and R G B / H S V number fields.
//!
//! The picker works on display-encoded RGB in 0..1. Stored values outside that range (the
//! Generator allows scene values from -4 to 4) are shown clamped and are left exactly as they are
//! until the colour is edited.
use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2};
use egui::ecolor::Hsva;

#[derive(Clone)]
struct PickerState {
    previous: [f32; 3],
    /// Hue, saturation, value of the marker. Kept so that the marker does not jump when the
    /// colour loses its hue (grey) or its saturation (black).
    hsv: [f32; 3],
    hex: String,
}

/// Where the parts of the open picker are (tests click and drag on them).
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub button: Rect,
    pub square: Rect,
    pub strip: Rect,
    pub previous: Rect,
    pub hex: Rect,
}

#[cfg(test)]
pub fn layout(ctx: &egui::Context, id: egui::Id) -> Option<Layout> {
    ctx.data(|d| d.get_temp(id.with("picker_layout")))
}

fn color(rgb: [f32; 3]) -> Color32 {
    let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgb(c(rgb[0]), c(rgb[1]), c(rgb[2]))
}

fn from_hsv(hsv: [f32; 3]) -> [f32; 3] {
    // HSV arithmetic on the display-encoded components, as in other editors.
    Hsva::new(hsv[0], hsv[1], hsv[2], 1.0).to_rgb()
}

fn to_hsv(rgb: [f32; 3]) -> [f32; 3] {
    let h = Hsva::from_rgb(rgb);
    [h.h, h.s, h.v]
}

fn hex(rgb: [f32; 3]) -> String {
    let c = color(rgb);
    format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b())
}

fn parse_hex(text: &str) -> Option<[f32; 3]> {
    let text = text.trim();
    let text = text.strip_prefix('#').unwrap_or(text);
    if text.len() != 6 || !text.is_ascii() {
        return None;
    }
    let n = u32::from_str_radix(text, 16).ok()?;
    Some([((n >> 16) & 255) as f32 / 255.0, ((n >> 8) & 255) as f32 / 255.0, (n & 255) as f32 / 255.0])
}

fn swatch(ui: &mut egui::Ui, rgb: [f32; 3], size: Vec2, tip: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
    ui.painter().rect_filled(rect, 3.0, color(rgb));
    let stroke = if response.hovered() || response.has_focus() { ui.visuals().selection.stroke } else { Stroke::new(1.0, ui.visuals().widgets.inactive.bg_stroke.color) };
    ui.painter().rect_stroke(rect, 3.0, stroke, egui::StrokeKind::Inside);
    response.on_hover_text(tip)
}

/// The swatch button and, while open, the picker. Returns true only when the colour was edited
/// this frame; `value` is then the new colour in 0..1.
pub fn show(ui: &mut egui::Ui, id: egui::Id, value: &mut [f32; 3]) -> bool {
    let mut shown = value.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
    let button = swatch(ui, shown, Vec2::new(44.0, ui.spacing().interact_size.y), "Choose colour");
    let state_id = id.with("picker_state");
    if button.clicked() {
        ui.data_mut(|d| d.insert_temp(state_id, PickerState { previous: *value, hsv: to_hsv(shown), hex: hex(shown) }));
    }
    let mut changed = false;
    // Its own popup id: the default one of a response is shared with its context menu.
    egui::Popup::from_toggle_button_response(&button).id(id.with("colour_picker_popup")).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        let mut state = ui.data(|d| d.get_temp::<PickerState>(state_id)).unwrap_or_else(|| PickerState { previous: shown, hsv: to_hsv(shown), hex: hex(shown) });
        // Follow the colour when it was changed elsewhere; otherwise keep the marker where it is.
        if color(from_hsv(state.hsv)) != color(shown) {
            let fresh = to_hsv(shown);
            state.hsv = [if fresh[1] == 0.0 { state.hsv[0] } else { fresh[0] }, fresh[1], fresh[2]];
        }
        let mut hsv = state.hsv;
        let mut moved = false;
        #[cfg(test)]
        let mut rects = [Rect::NOTHING; 4];
        ui.horizontal(|ui| {
            let size = Vec2::splat(180.0);
            let (square, painter) = ui.allocate_painter(size, Sense::click_and_drag());
            const N: usize = 30;
            let cell = size / N as f32;
            for y in 0..N {
                for x in 0..N {
                    let c = color(from_hsv([hsv[0], (x as f32 + 0.5) / N as f32, 1.0 - (y as f32 + 0.5) / N as f32]));
                    painter.rect_filled(Rect::from_min_size(square.rect.min + Vec2::new(x as f32 * cell.x, y as f32 * cell.y), cell + Vec2::splat(0.5)), 0.0, c);
                }
            }
            if let Some(p) = square.interact_pointer_pos().filter(|_| square.dragged() || square.clicked() || square.is_pointer_button_down_on()) {
                hsv[1] = ((p.x - square.rect.left()) / size.x).clamp(0.0, 1.0);
                hsv[2] = ((square.rect.bottom() - p.y) / size.y).clamp(0.0, 1.0);
                moved = true;
            }
            let marker = Pos2::new(square.rect.left() + hsv[1] * size.x, square.rect.bottom() - hsv[2] * size.y);
            painter.circle_stroke(marker, 5.0, Stroke::new(2.0, Color32::BLACK));
            painter.circle_stroke(marker, 4.0, Stroke::new(1.5, Color32::WHITE));
            let (strip, painter) = ui.allocate_painter(Vec2::new(18.0, size.y), Sense::click_and_drag());
            const H: usize = 60;
            for y in 0..H {
                let rect = Rect::from_min_size(strip.rect.min + Vec2::new(0.0, y as f32 * size.y / H as f32), Vec2::new(18.0, size.y / H as f32 + 0.5));
                painter.rect_filled(rect, 0.0, color(from_hsv([(y as f32 + 0.5) / H as f32, 1.0, 1.0])));
            }
            if let Some(p) = strip.interact_pointer_pos().filter(|_| strip.dragged() || strip.clicked() || strip.is_pointer_button_down_on()) {
                // Just below 1 so the top and the bottom of the strip stay two positions.
                hsv[0] = ((p.y - strip.rect.top()) / size.y).clamp(0.0, 0.9999);
                moved = true;
            }
            let y = strip.rect.top() + hsv[0] * size.y;
            painter.line_segment([Pos2::new(strip.rect.left(), y), Pos2::new(strip.rect.right(), y)], Stroke::new(2.0, Color32::WHITE));
            #[cfg(test)]
            {
                rects[0] = square.rect;
                rects[1] = strip.rect;
            }
        });
        if moved {
            shown = from_hsv(hsv);
            changed = true;
        }
        ui.horizontal(|ui| {
            let half = Vec2::new(60.0, 22.0);
            swatch(ui, shown, half, "New colour");
            let previous = swatch(ui, state.previous, half, "Previous colour: click to go back");
            if previous.clicked() {
                shown = state.previous;
                hsv = to_hsv(shown.map(|v| v.clamp(0.0, 1.0)));
                changed = true;
            }
            let response = ui.add(egui::TextEdit::singleline(&mut state.hex).desired_width(72.0).hint_text("#RRGGBB"));
            if let Some(parsed) = parse_hex(&state.hex).filter(|_| response.changed()) {
                shown = parsed;
                hsv = to_hsv(shown);
                changed = true;
            } else if !response.has_focus() {
                state.hex = hex(shown);
            }
            #[cfg(test)]
            {
                rects[2] = previous.rect;
                rects[3] = response.rect;
            }
        });
        ui.horizontal(|ui| {
            let mut rgb = shown.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as i32);
            let mut edited = false;
            for (n, label) in rgb.iter_mut().zip(["R ", "G ", "B "]) {
                edited |= ui.add(egui::DragValue::new(n).range(0..=255).prefix(label)).changed();
            }
            if edited {
                shown = rgb.map(|n| n as f32 / 255.0);
                hsv = to_hsv(shown);
                changed = true;
            }
        });
        ui.horizontal(|ui| {
            let mut values = [hsv[0] * 360.0, hsv[1] * 100.0, hsv[2] * 100.0];
            let mut edited = false;
            for (i, (v, label)) in values.iter_mut().zip(["H ", "S ", "V "]).enumerate() {
                edited |= ui.add(egui::DragValue::new(v).range(0.0..=if i == 0 { 360.0 } else { 100.0 }).max_decimals(0).prefix(label)).changed();
            }
            if edited {
                hsv = [(values[0] / 360.0).clamp(0.0, 0.9999), values[1] / 100.0, values[2] / 100.0];
                shown = from_hsv(hsv);
                changed = true;
            }
        });
        state.hsv = hsv;
        ui.data_mut(|d| d.insert_temp(state_id, state));
        #[cfg(test)]
        ui.data_mut(|d| d.insert_temp(id.with("picker_layout"), Layout { button: button.rect, square: rects[0], strip: rects[1], previous: rects[2], hex: rects[3] }));
    });
    if changed {
        *value = shown;
    }
    changed
}

#[cfg(test)]
mod tests;
