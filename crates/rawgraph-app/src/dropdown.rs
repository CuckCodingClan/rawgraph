//! Keyboard navigation shared by choice menus in the Controls panel.

use eframe::egui::{self, Event, Key, Modifiers, Ui};

/// An open menu takes precedence over app and graph shortcuts, which run before
/// the popup is drawn. Escape stays available to egui's popup dismissal.
pub fn menu_has_keyboard(ctx: &egui::Context) -> bool {
    egui::Popup::is_any_open(ctx)
}

/// Draw the contents of an open combo. Type-ahead moves the highlight; Enter commits it.
pub fn choices(ui: &mut Ui, current: usize, options: &[&str], disabled: &dyn Fn(usize) -> Option<String>) -> Option<usize> {
    let state_id = ui.scope_id().with("typeahead-state");
    let focus_id = ui.scope_id().with("typeahead-focus");
    let (mut active, mut query, mut last): (usize, String, f64) = ui.ctx().data_mut(|d| d.get_temp(state_id).unwrap_or((current, String::new(), 0.0)));
    ui.interact(egui::Rect::NOTHING, focus_id, egui::Sense::focusable_noninteractive());
    // The popup owns keyboard input, not a text field elsewhere in the application.
    if ui.ctx().memory(|m| m.focused()).is_none_or(|id| id != focus_id) {
        active = current;
        query.clear();
        ui.memory_mut(|m| m.request_focus(focus_id));
    }
    // Arrow keys move the highlight instead of egui's focus navigation.
    ui.memory_mut(|m| m.set_focus_lock_filter(focus_id, egui::EventFilter { vertical_arrows: true, horizontal_arrows: true, tab: false, escape: false }));
    let now = ui.input(|i| i.time);
    let mut picked = None;
    let previous = active;
    ui.input_mut(|input| {
        let mut text = String::new();
        input.events.retain(|event| match event {
            Event::Text(s) if !input.modifiers.ctrl && !input.modifiers.command && !input.modifiers.alt => {
                text.push_str(s);
                false
            }
            Event::Key { key, pressed: true, modifiers, .. } if !modifiers.ctrl && !modifiers.command && !modifiers.alt && matches!(key, Key::A | Key::B | Key::C | Key::D | Key::E | Key::F | Key::G | Key::H | Key::I | Key::J | Key::K | Key::L | Key::M | Key::N | Key::O | Key::P | Key::Q | Key::R | Key::S | Key::T | Key::U | Key::V | Key::W | Key::X | Key::Y | Key::Z) => false,
            _ => true,
        });
        if !text.is_empty() {
            if now - last > 1.0 { query.clear(); }
            query.push_str(&text.to_lowercase());
            last = now;
            if let Some(i) = options.iter().enumerate().find_map(|(i, label)| (disabled(i).is_none() && label.to_lowercase().starts_with(&query)).then_some(i)) { active = i; }
        }
        let direction = if input.consume_key(Modifiers::NONE, Key::ArrowDown) { 1 } else if input.consume_key(Modifiers::NONE, Key::ArrowUp) { -1 } else { 0 };
        if direction != 0 && !options.is_empty() {
            for step in 1..=options.len() {
                let i = (active as isize + direction * step as isize).rem_euclid(options.len() as isize) as usize;
                if disabled(i).is_none() { active = i; break; }
            }
        }
        if input.consume_key(Modifiers::NONE, Key::Enter) && active < options.len() && disabled(active).is_none() { picked = Some(active); }
    });
    for (i, label) in options.iter().enumerate() {
        if let Some(why) = disabled(i) {
            ui.add_enabled(false, egui::Button::selectable(i == active, *label)).on_disabled_hover_text(why);
        } else {
            let response = ui.selectable_label(i == active, *label);
            if i == active && active != previous { response.scroll_to_me(None); }
            if response.clicked() { picked = Some(i); }
        }
    }
    if picked.is_some() { ui.close(); }
    ui.ctx().data_mut(|d| d.insert_temp(state_id, (active, query, last)));
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_choice_and_arrows_skip_disabled_items() {
        let ctx = egui::Context::default();
        let options = ["Normal", "Multiply", "Muted"];
        let mut picked = None;
        let mut frame = |events| {
            let input = egui::RawInput { events, ..Default::default() };
            ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    picked = choices(ui, 0, &options, &|i| (i == 2).then(|| "disabled".to_owned()));
                });
            }).drop_without_applying_deltas();
        };
        frame(vec![]);
        frame(vec![Event::Text("m".into())]);
        frame(vec![Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert_eq!(picked, Some(1));
    }
}
