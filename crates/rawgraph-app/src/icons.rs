//! Font-independent action icons, with accessible labels.
use eframe::egui::{self, pos2, vec2, Response, Sense, Stroke, Ui};

pub enum Icon { Reset, Delete, Pin, Unpin, Gallery, Scopes, Metadata, Controls, SortAscending, SortDescending, Home }

pub fn button(ui: &mut Ui, icon: Icon, label: &str, enabled: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(26.0, 24.0), if enabled { Sense::click() } else { Sense::hover() });
    #[cfg(test)]
    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("test-icon", label)), rect));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    let visuals = ui.style().interact(&response);
    let stroke = Stroke::new(1.6, if enabled { visuals.fg_stroke.color } else { ui.visuals().weak_text_color() });
    let p = ui.painter();
    p.rect_filled(rect, 3.0, visuals.bg_fill);
    if enabled && response.has_focus() {
        p.rect_stroke(rect.shrink(1.0), 3.0, Stroke::new(2.0, ui.visuals().selection.stroke.color), egui::StrokeKind::Inside);
    }
    draw(p, rect.center(), stroke, icon);
    response.on_hover_text(label)
}

/// The line drawing of an icon, centred on `c` (about 14 x 14 points).
fn draw(p: &egui::Painter, c: egui::Pos2, stroke: Stroke, icon: Icon) {
    let pt = |x: f32, y: f32| pos2(c.x + x, c.y + y);
    let line = |points: Vec<egui::Pos2>| { p.add(egui::Shape::line(points, stroke)); };
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| line(vec![pt(x0,y0),pt(x1,y0),pt(x1,y1),pt(x0,y1),pt(x0,y0)]);
    match icon {
        Icon::Home => {
            line(vec![pt(-7.0,0.0), pt(0.0,-6.5), pt(7.0,0.0)]);
            line(vec![pt(-5.0,-1.8), pt(-5.0,6.0), pt(-1.6,6.0), pt(-1.6,2.0), pt(1.6,2.0), pt(1.6,6.0), pt(5.0,6.0), pt(5.0,-1.8)]);
        }
        Icon::Reset => { line(vec![pt(-5.0,-3.0),pt(-2.0,-6.0),pt(3.0,-6.0),pt(6.0,-3.0),pt(6.0,2.0),pt(3.0,5.0),pt(-2.0,5.0),pt(-5.0,2.0)]); line(vec![pt(-6.0,-6.0),pt(-5.0,-3.0),pt(-2.0,-3.0)]); }
        Icon::Delete => { line(vec![pt(-6.0,-5.0),pt(6.0,-5.0)]); line(vec![pt(-3.0,-5.0),pt(-2.0,-7.0),pt(2.0,-7.0),pt(3.0,-5.0)]); line(vec![pt(-4.0,-3.0),pt(-3.0,6.0),pt(3.0,6.0),pt(4.0,-3.0)]); }
        Icon::Pin | Icon::Unpin => { line(vec![pt(-3.0,-6.0),pt(3.0,-6.0),pt(2.0,-1.0),pt(5.0,2.0),pt(-5.0,2.0),pt(-2.0,-1.0),pt(-3.0,-6.0)]); line(vec![pt(0.0,2.0),pt(0.0,7.0)]); if matches!(icon, Icon::Unpin) { line(vec![pt(-7.0,-7.0),pt(7.0,7.0)]); } }
        Icon::Gallery => { rect(-6.5,-6.0,-1.0,-1.0); rect(1.0,-6.0,6.5,-1.0); rect(-6.5,1.0,-1.0,6.0); rect(1.0,1.0,6.5,6.0); }
        Icon::Scopes => { rect(-7.0,-6.0,7.0,6.0); line(vec![pt(-5.0,3.0),pt(-2.5,-1.0),pt(0.0,2.0),pt(2.5,-3.5),pt(5.0,0.0)]); }
        Icon::Metadata => { line(vec![pt(-6.0,-4.0),pt(6.0,-4.0)]); line(vec![pt(-6.0,0.0),pt(6.0,0.0)]); line(vec![pt(-6.0,4.0),pt(1.0,4.0)]); }
        Icon::Controls => { line(vec![pt(-6.0,-4.0),pt(6.0,-4.0)]); line(vec![pt(-6.0,3.0),pt(6.0,3.0)]); rect(-3.5,-6.0,-1.0,-2.0); rect(1.0,1.0,3.5,5.0); }
        Icon::SortAscending | Icon::SortDescending => {
            let s = if matches!(icon, Icon::SortAscending) { -1.0 } else { 1.0 };
            line(vec![pt(-4.0,-6.0),pt(-4.0,6.0)]);
            line(vec![pt(-7.0,3.0*s),pt(-4.0,6.0*s),pt(-1.0,3.0*s)]);
            line(vec![pt(1.0,-4.0),pt(6.0,-4.0)]);
            line(vec![pt(1.0,0.0),pt(4.0,0.0)]);
            line(vec![pt(1.0,4.0),pt(2.0,4.0)]);
        }
    }
}

/// The widget id of the top-bar toggle with this label.
pub fn toggle_id(label: &str) -> egui::Id {
    egui::Id::NULL.with(("panel-toggle", label))
}

/// A panel toggle for the top bar: icon and label, bright while the panel is open. The size depends
/// only on the label, so the bar does not move when a panel opens or closes.
pub fn panel_toggle(ui: &mut Ui, id: egui::Id, icon: Icon, label: &str, open: bool) -> Response {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let color = if open { ui.visuals().strong_text_color() } else { ui.visuals().weak_text_color() };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, color);
    let (rect, _) = ui.allocate_exact_size(vec2(26.0 + galley.size().x + 8.0, 24.0), Sense::hover());
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, open, label));
    let visuals = ui.style().interact_selectable(&response, open);
    let p = ui.painter();
    if open || response.hovered() {
        p.rect_filled(rect, 3.0, if open { visuals.bg_fill } else { visuals.weak_bg_fill });
    }
    draw(p, pos2(rect.left() + 13.0, rect.center().y), Stroke::new(1.6, color), icon);
    p.galley(pos2(rect.left() + 26.0, rect.center().y - galley.size().y / 2.0), galley, color);
    response.on_hover_text(if open { format!("Hide {label}") } else { format!("Show {label}") })
}

/// How a choice option looks as a swatch: brightness 0..1 at (u, v) in 0..1 of the swatch.
pub type Swatch = fn(option: usize, u: f32, v: f32) -> f32;

/// The swatch drawing for a choice parameter shown as a row of picture buttons, if it has one.
pub fn swatch_for(kind: rawgraph_core::NodeKind, param: &str) -> Option<Swatch> {
    use rawgraph_core::NodeKind;
    match (kind, param) {
        (NodeKind::Generator, "type") => Some(generator_type),
        (NodeKind::Generator, "gradient_style") => Some(gradient_style),
        _ => None,
    }
}

fn generator_type(option: usize, u: f32, v: f32) -> f32 {
    match option {
        0 => u,
        1 => {
            // A fixed hash: the noise swatch must not flicker between frames.
            let h = ((u * 97.0).floor() as u32).wrapping_mul(73_856_093) ^ ((v * 89.0).floor() as u32).wrapping_mul(19_349_663);
            (h.wrapping_mul(2_654_435_761) >> 24) as f32 / 255.0
        }
        2 => if ((u * 4.0).floor() as i32 + (v * 3.0).floor() as i32) % 2 == 0 { 0.9 } else { 0.15 },
        _ => 0.65,
    }
}

fn gradient_style(option: usize, u: f32, v: f32) -> f32 {
    let (x, y) = (u * 2.0 - 1.0, v * 2.0 - 1.0);
    match option {
        0 => u,
        1 => 1.0 - (x * x + y * y).sqrt().min(1.0),
        2 => y.atan2(x) / std::f32::consts::TAU + 0.5,
        3 => 1.0 - x.abs(),
        _ => 1.0 - (x.abs() + y.abs()).min(1.0),
    }
}

/// A choice as a row of picture buttons (one per option, the name as tooltip and accessible label).
/// Returns whether the selection changed and the response of every button.
pub fn swatch_row(ui: &mut Ui, options: &[&str], selected: &mut usize, swatch: Swatch) -> (bool, Vec<Response>) {
    let mut changed = false;
    let mut responses = Vec::with_capacity(options.len());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        for (i, name) in options.iter().enumerate() {
            let (rect, response) = ui.allocate_exact_size(vec2(32.0, 24.0), Sense::click());
            let on = *selected == i;
            response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, *name));
            let visuals = ui.style().interact_selectable(&response, on);
            let p = ui.painter();
            p.rect_filled(rect, 3.0, visuals.bg_fill);
            let inner = rect.shrink2(vec2(5.0, 4.0));
            const CX: usize = 12;
            const CY: usize = 8;
            let cell = vec2(inner.width() / CX as f32, inner.height() / CY as f32);
            for cy in 0..CY {
                for cx in 0..CX {
                    let (u, v) = ((cx as f32 + 0.5) / CX as f32, (cy as f32 + 0.5) / CY as f32);
                    let g = (swatch(i, u, v).clamp(0.0, 1.0) * if on { 235.0 } else { 175.0 }) as u8 + 10;
                    let min = inner.min + vec2(cx as f32 * cell.x, cy as f32 * cell.y);
                    p.rect_filled(egui::Rect::from_min_size(min, cell + vec2(0.4, 0.4)), 0.0, egui::Color32::from_gray(g));
                }
            }
            let stroke = if on { Stroke::new(1.5, ui.visuals().selection.stroke.color) } else { Stroke::new(1.0, visuals.bg_stroke.color) };
            p.rect_stroke(rect.shrink(0.5), 3.0, stroke, egui::StrokeKind::Inside);
            let response = response.on_hover_text(*name);
            if response.clicked() && !on {
                *selected = i;
                changed = true;
            }
            responses.push(response);
        }
    });
    (changed, responses)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, Modifiers, PointerButton, Pos2, Rect};

    #[test]
    fn clicking_a_swatch_selects_its_option_and_every_style_has_a_distinct_picture() {
        let ctx = egui::Context::default();
        let names = ["Linear", "Radial", "Angle", "Reflected", "Diamond"];
        let mut selected = 0;
        let mut rects = Vec::new();
        let mut changed = false;
        let run = |t: f64, events: Vec<Event>, selected: &mut usize, rects: &mut Vec<Rect>, changed: &mut bool| {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0))), time: Some(t), events, ..Default::default() };
            let out = ctx.run_ui(input, |ui| {
                let (c, r) = swatch_row(ui, &names, selected, gradient_style);
                *changed |= c;
                *rects = r.iter().map(|r| r.rect).collect();
            });
            out.drop_without_applying_deltas();
        };
        run(0.0, vec![], &mut selected, &mut rects, &mut changed);
        let p = rects[3].center();
        run(0.1, vec![Event::PointerMoved(p)], &mut selected, &mut rects, &mut changed);
        run(0.2, vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }], &mut selected, &mut rects, &mut changed);
        run(0.3, vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }], &mut selected, &mut rects, &mut changed);
        assert!(changed);
        assert_eq!(selected, 3, "Reflected");
        let pictures: Vec<Vec<u8>> = (0..5).map(|i| (0..64).map(|k| (gradient_style(i, (k % 8) as f32 / 7.0, (k / 8) as f32 / 7.0) * 20.0) as u8).collect()).collect();
        for a in 0..5 { for b in a + 1..5 { assert_ne!(pictures[a], pictures[b], "{} and {} look alike", names[a], names[b]); } }
    }
}
