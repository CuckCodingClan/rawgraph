//! Controls of a Group node. Normally they look like a node of their own: one collapsible section
//! per published node (exactly that node's Controls) and the single published parameters, in the
//! group's order. The pencil switches to edit mode: rename, reorder, unpublish, bypass, and expose
//! sliders as group intensity inputs. Section open/closed states and edit mode persist.
use eframe::egui::{self, Color32, RichText};
use rawgraph_core::{Mode, NodeId, NodeKind};

use crate::icons::{self, Icon};
use crate::inspector;
use crate::session::Session;

/// Persistent id of a section's open state: per group node and published entry (node + param).
pub fn section_id(group: NodeId, node: NodeId, param: Option<&str>) -> egui::Id {
    egui::Id::unique(("group-section", group.0, node.0, param.unwrap_or("")))
}

fn edit_id(group: NodeId) -> egui::Id {
    egui::Id::unique(("group-edit", group.0))
}

/// True while the group's Controls are in edit mode.
pub fn editing(ctx: &egui::Context, group: NodeId) -> bool {
    ctx.data_mut(|d| d.get_persisted::<bool>(edit_id(group))).unwrap_or(false)
}

pub fn show(ui: &mut egui::Ui, session: &mut Session, id: NodeId) {
    let Some(def) = session.project.graph.node(id).and_then(|n| n.group()).cloned() else { return };
    let edit = editing(ui.ctx(), id);
    header(ui, session, id, &def, edit);
    if session.node_sel.len() > 1 {
        ui.label(RichText::new(format!("{} nodes selected", session.node_sel.len())).color(Color32::from_rgb(255, 210, 90)));
    }
    ui.add_space(4.0);
    if def.published.is_empty() {
        ui.label(RichText::new("Nothing published yet. Click the pencil, then add nodes or sliders.").weak());
    }
    let mut action: Option<EditAction> = None;
    let image = session.current_image();
    for (i, p) in def.published.iter().enumerate() {
        let Some(kind) = session.project.graph.node(p.node).map(|n| n.kind) else { continue };
        match &p.param {
            None => node_section(ui, session, id, i, p, kind, edit, &mut action),
            Some(param) => {
                let Some(spec) = session.project.graph.node(p.node).and_then(|n| n.param_spec(param)) else { continue };
                if edit {
                    edit_row(ui, session, id, i, &p.label, p.node, Some(param), def.published.len(), &mut action, |ui, _| {
                        ui.label(RichText::new(kind.label()).weak().small());
                    });
                } else if p.is_mapped() {
                    mapped_widget(ui, session, p, image);
                } else {
                    inspector::param_widget_labeled(ui, session, p.node, spec, image, &p.label);
                }
            }
        }
    }
    if edit {
        add_menu(ui, session, id, &def);
        ports(ui, session, id, &def);
    }
    let error_id = egui::Id::unique(("group-error", id.0));
    if let Some(a) = action {
        let error = apply(session, id, a);
        ui.ctx().data_mut(|d| d.insert_temp(error_id, error));
    }
    if let Some(Some(error)) = ui.ctx().data(|d| d.get_temp::<Option<String>>(error_id)) {
        ui.label(RichText::new(error).color(Color32::from_rgb(235, 120, 110)));
    }
}

/// Title row: name (editable in edit mode), info icon, the pencil; below it All / Individual for
/// a top-level group.
fn header(ui: &mut egui::Ui, session: &mut Session, id: NodeId, def: &rawgraph_core::GroupDef, edit: bool) {
    ui.horizontal(|ui| {
        if edit {
            if let Some(name) = crate::node_ui::text_field(ui, ui.make_persistent_id(("group_name", id.0)), &def.label, (ui.available_width() - 64.0).max(80.0), "Group name") {
                let _ = session.project.graph.set_group_label(id, &name);
            }
        } else {
            ui.heading(&def.label);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let pencil = toggle_icon(ui, Icon::Edit, if edit { "Done editing" } else { "Edit the group's controls" }, edit);
            #[cfg(test)]
            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("group-edit-test", id.0)), pencil.rect));
            if pencil.clicked() {
                ui.ctx().data_mut(|d| d.insert_persisted(edit_id(id), !edit));
            }
            let inside = session.project.graph.leaves_of(id).len();
            let mut info = format!("Group {} · {inside} node{} inside\nDouble-click or Enter opens it.", id.0, if inside == 1 { "" } else { "s" });
            if let Some(origin) = &def.origin {
                info.push_str(&format!("\nInserted from the custom node \"{origin}\"; this copy is independent of the custom node file."));
            }
            icons::button(ui, Icon::Info, &info, true);
        });
    });
    if session.project.graph.parent_of(id).is_none() {
        let mut mode = session.project.graph.node(id).map_or(Mode::All, |n| n.mode);
        let before = mode;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut mode, Mode::All, "All").on_hover_text("One set of values for every image");
            ui.selectable_value(&mut mode, Mode::Individual, "Individual").on_hover_text("Values stored per image, for every node inside");
        });
        if mode != before {
            session.set_mode(id, mode);
        }
    }
}

/// An icon button that stays highlighted while `on`.
fn toggle_icon(ui: &mut egui::Ui, icon: Icon, label: &str, on: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(26.0, 24.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, label));
    let visuals = ui.style().interact_selectable(&response, on);
    if on || response.hovered() {
        ui.painter().rect_filled(rect, 3.0, if on { visuals.bg_fill } else { visuals.weak_bg_fill });
    }
    rawgraph_icons::paint(ui.painter(), icon, rect.center(), visuals.fg_stroke.color);
    response.on_hover_text(label)
}

enum EditAction {
    Move(usize, usize),
    Unpublish(usize),
    Rename(usize, String),
    Bypass(NodeId, bool),
    ExposeIntensity(NodeId, String, String),
    RemovePort(usize),
}

/// Applies an edit; returns the error to show, if any.
fn apply(session: &mut Session, group: NodeId, a: EditAction) -> Option<String> {
    let g = &mut session.project.graph;
    let result = match a {
        EditAction::Move(from, to) => g.move_published(group, from, to),
        EditAction::Unpublish(i) => g.unpublish_param(group, i),
        EditAction::Rename(i, label) => g.rename_published(group, i, &label),
        EditAction::Bypass(node, on) => {
            g.set_bypassed(node, on);
            Ok(())
        }
        EditAction::ExposeIntensity(node, param, label) => g.expose_param_intensity(group, node, &param, &label).map(|_| ()),
        EditAction::RemovePort(port) => g.remove_group_port(group, true, port),
    };
    result.err().map(|e| e.to_string())
}

/// A mapped published control (own range, fan-out): a slider over the control's range whose value
/// is read back from the targets and written to all of them through their maps.
fn mapped_widget(ui: &mut egui::Ui, session: &mut Session, p: &rawgraph_core::graph::Published, image: rawgraph_core::ImageId) {
    let g = &session.project.graph;
    let Some((lo, hi, _)) = g.published_range(p) else { return };
    let current = g.published_value(p, image).unwrap_or(0.0);
    let mut value = current;
    ui.add(egui::Slider::new(&mut value, lo..=hi).text(&p.label));
    if (value - current).abs() > f32::EPSILON {
        let targets = session.edit_targets(p.node, image);
        for t in targets {
            session.project.graph.set_published_value(p, t, value);
        }
    }
}

/// One published node: a collapsible section with the node's own Controls. The header carries the
/// bypass switch; in edit mode also the drag handle, the name field and unpublish.
#[allow(clippy::too_many_arguments)]
fn node_section(ui: &mut egui::Ui, session: &mut Session, group: NodeId, index: usize, p: &rawgraph_core::graph::Published, kind: NodeKind, edit: bool, action: &mut Option<EditAction>) {
    let id = section_id(group, p.node, None);
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true);
    let bypassed = session.project.graph.is_bypassed(p.node);
    ui.add_space(2.0);
    let count = session.project.graph.node(group).and_then(|n| n.group()).map_or(0, |g| g.published.len());
    let header = ui.horizontal(|ui| {
        if edit {
            drag_handle(ui, group, index, count, action);
            if let Some(label) = crate::node_ui::text_field(ui, ui.make_persistent_id(("section_name", group.0, index)), &p.label, (ui.available_width() - 64.0).max(60.0), kind.label()) {
                *action = Some(EditAction::Rename(index, label));
            }
        } else {
            let title = RichText::new(&p.label).strong();
            let title = if bypassed { title.weak() } else { title };
            let r = ui.add(egui::Label::new(title).sense(egui::Sense::click()));
            if r.clicked() {
                state.toggle(ui);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if edit && icons::button(ui, Icon::Delete, "Remove this section from the group", true).clicked() {
                *action = Some(EditAction::Unpublish(index));
            }
            let power = toggle_icon(ui, Icon::Power, if bypassed { "Enable this node" } else { "Bypass this node" }, !bypassed);
            #[cfg(test)]
            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("group-power-test", p.node.0)), power.rect));
            if power.clicked() {
                *action = Some(EditAction::Bypass(p.node, !bypassed));
            }
        });
    });
    let _ = header;
    state.show_body_unindented(ui, |ui| {
        ui.add_space(2.0);
        if edit {
            intensity_rows(ui, session, group, p.node, kind, action);
        } else {
            ui.add_enabled_ui(!bypassed, |ui| inspector::node_body(ui, session, p.node, true));
        }
    });
    state.store(ui.ctx());
    ui.separator();
}

/// The drag handle of an entry in edit mode: drag it onto another entry to move it there.
fn drag_handle(ui: &mut egui::Ui, group: NodeId, index: usize, count: usize, action: &mut Option<EditAction>) {
    let id = egui::Id::unique(("group-drag", group.0, index));
    let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 24.0), egui::Sense::hover());
    let response = ui.interact(rect, id, egui::Sense::drag()).on_hover_cursor(egui::CursorIcon::Grab);
    rawgraph_icons::paint(ui.painter(), Icon::Drag, rect.center(), ui.visuals().weak_text_color());
    if response.drag_started() {
        response.dnd_set_drag_payload(index);
    }
    // Every row is a drop target for the rows above and below it.
    let row = ui.max_rect().intersect(egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), rect.y_range()));
    let hover = ui.ctx().pointer_hover_pos().is_some_and(|p| row.contains(p));
    if hover {
        if let Some(from) = egui::DragAndDrop::payload::<usize>(ui.ctx()) {
            if *from != index {
                ui.painter().hline(row.x_range(), if *from < index { row.bottom() } else { row.top() }, egui::Stroke::new(2.0, ui.visuals().selection.stroke.color));
                if ui.input(|i| i.pointer.any_released()) && index < count {
                    *action = Some(EditAction::Move(*from, index));
                    egui::DragAndDrop::clear_payload(ui.ctx());
                }
            }
        }
    }
}

/// One single published parameter in edit mode: handle, label field, node name, intensity and
/// unpublish.
#[allow(clippy::too_many_arguments)]
fn edit_row(ui: &mut egui::Ui, session: &mut Session, group: NodeId, index: usize, label: &str, node: NodeId, param: Option<&str>, count: usize, action: &mut Option<EditAction>, extra: impl FnOnce(&mut egui::Ui, &mut Session)) {
    ui.horizontal(|ui| {
        drag_handle(ui, group, index, count, action);
        if let Some(l) = crate::node_ui::text_field(ui, ui.make_persistent_id(("published_label", group.0, index)), label, (ui.available_width() - 64.0).max(60.0), "Label") {
            *action = Some(EditAction::Rename(index, l));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if icons::button(ui, Icon::Delete, "Remove from the group", true).clicked() {
                *action = Some(EditAction::Unpublish(index));
            }
            if let Some(param) = param {
                intensity_button(ui, session, group, node, param, label, action);
            }
        });
    });
    ui.horizontal(|ui| {
        ui.add_space(22.0);
        extra(ui, session);
    });
    ui.separator();
}

/// In edit mode a published node lists the sliders that can take an image: each gets the input
/// button.
fn intensity_rows(ui: &mut egui::Ui, session: &mut Session, group: NodeId, node: NodeId, kind: NodeKind, action: &mut Option<EditAction>) {
    let params = rawgraph_core::Graph::supported_parameter_inputs(kind);
    if params.is_empty() {
        ui.label(RichText::new("No slider of this node takes an image.").weak().small());
        return;
    }
    for param in params {
        let Some(spec) = kind.param_spec(param) else { continue };
        ui.horizontal(|ui| {
            ui.add_space(22.0);
            ui.label(spec.label);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                intensity_button(ui, session, group, node, param, spec.label, action);
            });
        });
    }
}

/// The input icon: highlighted while the slider has a group input; click adds or removes it.
fn intensity_button(ui: &mut egui::Ui, session: &Session, group: NodeId, node: NodeId, param: &str, label: &str, action: &mut Option<EditAction>) {
    if !session.project.graph.node(node).is_some_and(|n| rawgraph_core::Graph::supported_parameter_inputs(n.kind).contains(&param)) {
        return;
    }
    let port = session.project.graph.param_intensity_port(group, node, param);
    let tip = match port {
        Some(_) => "Remove the group input of this slider (and its wire)",
        None => "Add a group input for this slider: black is neutral, white is the slider value",
    };
    let r = toggle_icon(ui, Icon::Input, tip, port.is_some());
    #[cfg(test)]
    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("group-input-test", node.0, param.to_owned())), r.rect));
    if r.clicked() {
        *action = Some(match port {
            Some(p) => EditAction::RemovePort(p),
            None => EditAction::ExposeIntensity(node, param.to_owned(), label.to_owned()),
        });
    }
}

/// Edit mode: add a whole node that is not published yet.
fn add_menu(ui: &mut egui::Ui, session: &mut Session, group: NodeId, def: &rawgraph_core::GroupDef) {
    let missing: Vec<NodeId> = session.project.graph.leaves_of(group).into_iter()
        .filter(|n| !def.published.iter().any(|p| p.node == *n && p.param.is_none()))
        .collect();
    ui.add_space(4.0);
    ui.add_enabled_ui(!missing.is_empty(), |ui| {
        ui.menu_button("Add node section", |ui| {
            for n in missing {
                let Some(label) = session.project.graph.node(n).map(|x| x.kind.label()) else { continue };
                if ui.button(label).clicked() {
                    let _ = session.project.graph.publish_node(group, n, None);
                    ui.close();
                }
            }
        });
    })
    .response
    .on_hover_text("Single sliders: open the group, right-click a slider and choose \"Publish to group\".");
}

/// Edit mode: the names of the group's ports.
fn ports(ui: &mut egui::Ui, session: &mut Session, id: NodeId, def: &rawgraph_core::GroupDef) {
    for (title, list, input) in [("Inputs", &def.inputs, true), ("Outputs", &def.outputs, false)] {
        if list.is_empty() {
            continue;
        }
        ui.add_space(6.0);
        ui.label(RichText::new(title).strong());
        for (k, port) in list.iter().enumerate() {
            if let Some(label) = crate::node_ui::text_field(ui, ui.make_persistent_id(("group_port", id.0, input, k)), &port.label, 220.0, "Port name") {
                let _ = session.project.graph.set_group_port_label(id, input, k, &label);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::{Graph, ImageId};

    struct Rig {
        s: Session,
        ctx: egui::Context,
        group: NodeId,
        exp: NodeId,
        con: NodeId,
    }

    fn rig() -> Rig {
        let mut s = crate::session::tests::demo_session();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [260.0, 0.0]);
        let con = g.add_node(NodeKind::Contrast, [520.0, 0.0]);
        g.connect(src, exp, 0).unwrap();
        g.connect(exp, con, 0).unwrap();
        let group = g.group_nodes(&[exp, con], "Look").unwrap();
        g.publish_node(group, exp, None).unwrap();
        g.publish_node(group, con, Some("Punch")).unwrap();
        s.project.graph = g;
        s.set_node_selection(crate::selection::NodeSelection::single(group));
        Rig { s, ctx: egui::Context::default(), group, exp, con }
    }

    impl Rig {
        /// One frame of the group's Controls; returns all painted text.
        fn frame(&mut self, events: Vec<egui::Event>) -> String {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 900.0))), events, ..Default::default() };
            let (s, group) = (&mut self.s, self.group);
            let out = self.ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| show(ui, s, group));
            });
            let text = out.shapes.iter().filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            }).collect::<Vec<_>>().join("\n");
            out.drop_without_applying_deltas();
            text
        }

        fn click(&mut self, rect_key: egui::Id) {
            for _ in 0..2 { self.frame(vec![]); }
            let pos = self.ctx.data(|d| d.get_temp::<egui::Rect>(rect_key)).expect("control was drawn").center();
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
            }
            self.frame(vec![]);
        }
    }

    #[test]
    fn normal_mode_shows_each_node_like_its_own_controls_without_editing_clutter() {
        let mut r = rig();
        let text = r.frame(vec![]);
        for want in ["Look", "Exposure", "Punch", "Amount"] {
            assert!(text.contains(want), "missing {want}: {text}");
        }
        for clutter in ["Unpublish", "(node", "Published parameters", "Inserted from", "Name", "Inputs"] {
            assert!(!text.contains(clutter), "unexpected {clutter}: {text}");
        }
    }

    #[test]
    fn the_pencil_toggles_edit_mode_and_edit_mode_is_remembered() {
        let mut r = rig();
        assert!(!editing(&r.ctx, r.group));
        r.click(egui::Id::unique(("group-edit-test", r.group.0)));
        assert!(editing(&r.ctx, r.group));
        let text = r.frame(vec![]);
        assert!(text.contains("Add node section"), "{text}");
        r.click(egui::Id::unique(("group-edit-test", r.group.0)));
        assert!(!editing(&r.ctx, r.group));
    }

    #[test]
    fn sections_are_open_by_default_and_their_state_is_kept() {
        let r = rig();
        let id = section_id(r.group, r.exp, None);
        let state = egui::collapsing_header::CollapsingState::load_with_default_open(&r.ctx, id, true);
        assert!(state.is_open());
        let mut closed = state;
        closed.set_open(false);
        closed.store(&r.ctx);
        let again = egui::collapsing_header::CollapsingState::load_with_default_open(&r.ctx, id, true);
        assert!(!again.is_open(), "a closed section stays closed");
    }

    #[test]
    fn the_power_icon_bypasses_the_node_and_the_input_icon_adds_a_group_input() {
        let mut r = rig();
        r.click(egui::Id::unique(("group-power-test", r.con.0)));
        assert!(r.s.project.graph.is_bypassed(r.con));
        assert!(!r.s.project.graph.is_bypassed(r.exp));
        r.click(egui::Id::unique(("group-power-test", r.con.0)));
        assert!(!r.s.project.graph.is_bypassed(r.con));
        r.ctx.data_mut(|d| d.insert_persisted(edit_id(r.group), true));
        r.click(egui::Id::unique(("group-input-test", r.exp.0, "ev".to_owned())));
        let port = r.s.project.graph.param_intensity_port(r.group, r.exp, "ev").expect("a group input");
        assert_eq!(r.s.project.graph.resolve_input(r.group, port).0, r.exp);
        r.click(egui::Id::unique(("group-input-test", r.exp.0, "ev".to_owned())));
        assert!(r.s.project.graph.param_intensity_port(r.group, r.exp, "ev").is_none());
        let _ = ImageId(0);
    }
}
