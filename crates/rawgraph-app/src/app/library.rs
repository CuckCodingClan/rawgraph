//! The project manager: create, open/switch, rename, duplicate and delete projects of the local
//! library. Switching goes through `guard`, so unsaved changes are asked about first.

use super::*;

fn manager_panes(area: egui::Rect, gap: f32) -> (egui::Rect, egui::Rect) {
    if area.width() < 500.0 {
        let split = area.top() + area.height() * 0.58;
        (egui::Rect::from_min_max(area.min, egui::pos2(area.right(), split - gap * 0.5)),
         egui::Rect::from_min_max(egui::pos2(area.left(), split + gap * 0.5), area.max))
    } else {
        let split = area.left() + area.width() * 0.68;
        (egui::Rect::from_min_max(area.min, egui::pos2(split - gap * 0.5, area.bottom())),
         egui::Rect::from_min_max(egui::pos2(split + gap * 0.5, area.top()), area.max))
    }
}

impl App {
    fn library_ready(&mut self) -> Option<&mut rawgraph_project::library::Library> {
        if self.library.is_none() {
            self.status.error("Project library unavailable");
        }
        self.library.as_mut()
    }

    /// Queues an action that replaces the document; asks about unsaved changes first.
    pub(super) fn request_library_action(&mut self, action: LibraryAction, ctx: &egui::Context) {
        self.library_pending = Some(action);
        self.guard(Pending::LibraryAction, ctx);
    }

    pub(super) fn execute_library_action(&mut self, ctx: &egui::Context) {
        let Some(action) = self.library_pending.take() else { return };
        let loaded = match action {
            LibraryAction::Create(name) => {
                let Some(lib) = self.library_ready() else { return };
                lib.create_from(&name, crate::session::fresh_project()).map(|p| (p, name.trim().to_owned()))
            }
            LibraryAction::Open(id) => {
                let Some(lib) = self.library_ready() else { return };
                lib.load(&id).and_then(|p| {
                    let name = lib.list()?.into_iter().find(|i| i.id == id).map(|i| i.name).unwrap_or_default();
                    Ok((p, name))
                })
            }
        };
        match loaded {
            Ok((project, name)) => {
                let id = project.uuid().to_owned();
                if let Some(lib) = self.library.as_mut() {
                    if let Err(e) = lib.set_last_opened(&id) {
                        self.status.error(format!("Cannot remember the open project: {e}"));
                    }
                }
                self.cancel_scan();
                self.discard_own_recovery();
                self.session.replace_project(project, None);
                self.session.library_label = Some(name.clone());
                self.library_active = Some(id.clone());
                self.library_selected = Some(id);
                self.after_document_change();
                self.start_capture_refresh(ctx);
                self.start_missing_check(ctx);
                self.status.clear_notes();
                self.status.info(format!("Opened {name}"));
            }
            Err(e) => self.status.error(format!("Cannot open the project: {e}")),
        }
    }

    /// Import Project: the package becomes a new library entry with its own identity and history.
    /// The package file is only read; the open project does not change.
    pub(super) fn library_import_package(&mut self, path: &std::path::Path) {
        let project = match rawgraph_project::Project::load(path) {
            Ok(p) => p,
            Err(e) => return self.status.error(format!("Cannot import {}: {e}", path.display())),
        };
        let name = path.file_stem().map(|s| s.to_string_lossy().trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| "Imported project".to_owned());
        let Some(lib) = self.library_ready() else { return };
        match lib.create_from(&name, project) {
            Ok(copy) => {
                self.library_selected = Some(copy.uuid().to_owned());
                self.status.info(format!("Imported {name} into the library"));
            }
            Err(e) => self.status.error(format!("Cannot import {}: {e}", path.display())),
        }
    }

    /// Export Project: writes a copy of the project (including unsaved edits of the open one) to
    /// `path`. Nothing in the library, the open project or the Live Save target changes.
    pub(super) fn library_export_package(&mut self, id: &str, path: PathBuf) {
        let path = if path.extension().is_some_and(|e| e == "rawgraph") { path } else { let mut s = path.into_os_string(); s.push(".rawgraph"); PathBuf::from(s) };
        let project = if self.library_active.as_deref() == Some(id) {
            Ok(self.session.saveable_project())
        } else {
            self.library.as_ref().ok_or_else(|| "Project library unavailable".to_owned()).and_then(|l| l.load(id).map_err(|e| e.to_string()))
        };
        match project.and_then(|p| p.save(&path).map_err(|e| e.to_string())) {
            Ok(()) => self.status.info(format!("Exported a copy to {}", path.display())),
            Err(e) => self.status.error(format!("Cannot export: {e}")),
        }
    }

    pub(super) fn library_rename(&mut self, id: &str, name: &str) {
        let Some(lib) = self.library_ready() else { return };
        match lib.rename(id, name) {
            Ok(()) => {
                if self.library_active.as_deref() == Some(id) {
                    self.session.library_label = Some(name.trim().to_owned());
                }
                self.status.info(format!("Renamed to {}", name.trim()));
            }
            Err(e) => self.status.error(format!("Cannot rename: {e}")),
        }
    }

    /// Copies the saved state of a project (unsaved edits of the open one are not included).
    pub(super) fn library_duplicate(&mut self, id: &str) {
        let Some(lib) = self.library_ready() else { return };
        let result = lib.list().and_then(|list| {
            let name = list.into_iter().find(|i| i.id == id).map(|i| i.name).unwrap_or_default();
            lib.duplicate(id, &format!("{name} copy"))
        });
        match result {
            Ok(copy) => {
                self.library_selected = Some(copy.uuid().to_owned());
                self.status.info("Duplicated the saved state of the project");
            }
            Err(e) => self.status.error(format!("Cannot duplicate: {e}")),
        }
    }

    /// Deletes a project after the user confirmed. Deleting the open one leaves a new untitled project.
    pub(super) fn library_delete_confirmed(&mut self, id: &str) {
        let Some(lib) = self.library_ready() else { return };
        if let Err(e) = lib.delete(id) {
            self.status.error(format!("Cannot delete: {e}"));
            return;
        }
        if self.library_selected.as_deref() == Some(id) {
            self.library_selected = None;
        }
        if self.library_active.as_deref() == Some(id) {
            self.library_active = None;
            self.cancel_scan();
            self.discard_own_recovery();
            self.session.new_project();
            self.after_document_change();
        }
        self.status.info("Project deleted");
    }

    fn save_untitled_named(&mut self, name: &str, then: Option<Pending>, ctx: &egui::Context) -> bool {
        let project = self.session.saveable_project();
        let result = self.library.as_mut().ok_or_else(|| "Project library unavailable".to_owned())
            .and_then(|lib| lib.create_from(name, project).map_err(|e| e.to_string()));
        match result {
            Ok(project) => {
                let id = project.uuid().to_owned();
                self.session.library_saved(project);
                self.session.library_label = Some(name.trim().to_owned());
                self.library_active = Some(id.clone());
                self.library_selected = Some(id.clone());
                if let Some(lib) = self.library.as_mut() {
                    if let Err(e) = lib.set_last_opened(&id) { self.status.error(format!("Cannot remember the open project: {e}")); }
                }
                self.discard_own_recovery();
                self.live.saved();
                self.status.info(format!("Saved {} in the library", name.trim()));
                if let Some(next) = then { self.execute(next, ctx); }
                true
            }
            Err(e) => { self.status.error(format!("Save failed; changes remain open: {e}")); false }
        }
    }

    pub(super) fn live_token(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (self.session.edit_gen, self.live_bumps, self.session.selected_node, self.session.selected).hash(&mut hash);
        hash.finish()
    }

    /// Writes pending edits of the open library project now (project switch, close). True when
    /// nothing is left unsaved; on failure the edits stay and the error is shown.
    pub(super) fn flush_live(&mut self) -> bool {
        if (!self.live.enabled && self.session.dirty) || self.session.demo || self.library_active.is_none() || self.rename_job.is_some() {
            return !self.session.dirty;
        }
        if self.session.dirty {
            return self.write_library_revision();
        }
        self.write_resume_only()
    }

    /// Stores a changed image/node selection alone: no revision, no history entry. True when
    /// nothing is left unsaved.
    pub(super) fn write_resume_only(&mut self) -> bool {
        let Some(id) = self.library_active.clone() else { return true };
        if !self.session.resume_changed() { return true; }
        let (node, image) = self.session.resume_target();
        match self.library.as_mut().map(|lib| lib.set_resume(&id, node, image)) {
            Some(Ok(())) => { self.session.resume_saved(node, image); true }
            Some(Err(e)) => { self.status.error(format!("Cannot remember the selection: {e}")); false }
            None => false,
        }
    }

    /// Live Save, once per frame: debounced, never during a gesture, never twice for one failure.
    pub(super) fn live_save_step(&mut self, now: Instant, gesture: bool, ctx: &egui::Context) {
        let eligible = !self.session.demo && self.shot.is_none() && self.bench.is_none() && self.first_frame.is_none() && self.rename_job.is_none();
        let dirty = (self.session.dirty || (self.library_active.is_some() && self.session.resume_changed())) && eligible;
        if !self.live.due(now, dirty, self.live_token(), gesture) {
            if let (true, Some(wait)) = (dirty, self.live.wake_in(now)) {
                ctx.request_repaint_after(wait);
            }
            return;
        }
        if self.library_active.is_some() {
            if self.session.dirty {
                self.write_library_revision();
            } else if self.write_resume_only() {
                self.live.saved();
            } else {
                self.live.failed(self.live_token(), "selection not saved".into());
            }
        } else if !self.live.declined && self.library.is_some() && self.library_save_name.is_none() {
            // Untitled work: one question for a name before the first save.
            self.library_save_name = Some((String::new(), None));
        }
    }

    /// A modal-style name question: Some(true) = confirmed, Some(false) = cancelled, None = open.
    fn name_prompt(ctx: &egui::Context, title: &str, name: &mut String) -> Option<bool> {
        let mut action = None;
        egui::Window::new(title).collapsible(false).resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label("Project name");
                let edit = ui.text_edit_singleline(name);
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.horizontal(|ui| {
                    let ok = !name.trim().is_empty();
                    if ui.add_enabled(ok, egui::Button::new("Save")).clicked() || (enter && ok) { action = Some(true); }
                    if ui.button("Cancel").clicked() { action = Some(false); }
                });
            });
        action
    }

    pub(super) fn library_windows(&mut self, ctx: &egui::Context) {
        if let Some((mut name, then)) = self.library_save_name.take() {
            match Self::name_prompt(ctx, "Save project in library", &mut name) {
                Some(true) if self.save_untitled_named(&name, then, ctx) => {}
                Some(false) => {
                    self.live.declined = true;
                    self.status.info("Not saved; the project still has unsaved changes");
                }
                _ => self.library_save_name = Some((name, then)),
            }
        }
        if let Some(mut name) = self.library_new_name.take() {
            match Self::name_prompt(ctx, "New project", &mut name) {
                Some(true) => self.request_library_action(LibraryAction::Create(name.trim().to_owned()), ctx),
                Some(false) => {}
                None => self.library_new_name = Some(name),
            }
        }
        if let Some(id) = self.library_delete.clone() {
            let name = self.library.as_ref().and_then(|l| l.list().ok()).and_then(|l| l.into_iter().find(|i| i.id == id)).map_or_else(String::new, |i| i.name);
            let mut choice = None;
            egui::Window::new("Delete project").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
                ui.label(format!("Delete \"{name}\" and all its saved revisions? This cannot be undone."));
                if self.library_active.as_deref() == Some(id.as_str()) {
                    ui.label("It is open now; any unsaved changes are lost.");
                }
                ui.horizontal(|ui| {
                    if ui.button("Delete").clicked() { choice = Some(true); }
                    if ui.button("Cancel").clicked() { choice = Some(false); }
                });
            });
            if let Some(yes) = choice {
                self.library_delete = None;
                if yes { self.library_delete_confirmed(&id); }
            }
        }
        if !self.library_window {
            ctx.data_mut(|d| d.remove::<bool>(egui::Id::unique("project-manager-was-open")));
            return;
        }
        let first_frame = !ctx.data(|d| d.get_temp::<bool>(egui::Id::unique("project-manager-was-open"))).unwrap_or(false);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("project-manager-was-open"), true));
        let list = self.library.as_ref().map(|l| l.list()).transpose().unwrap_or_else(|e| { self.status.error(format!("Cannot list projects: {e}")); None }).unwrap_or_default();
        let mut open = true;
        let mut create = None;
        let mut act: Option<(&str, String)> = None;
        let search_id = egui::Id::unique("project-manager-search");
        let mut search = ctx.data(|d| d.get_temp::<String>(search_id)).unwrap_or_default();
        let blocked = self.prompt.is_some() || self.library_save_name.is_some() || self.library_new_name.is_some() || self.library_delete.is_some()
            || ctx.data(|d| d.get_temp::<u8>(egui::Id::unique("library-preview"))).unwrap_or(0) != 0;
        egui::Window::new("Project Manager").open(&mut open).default_width(700.0).default_height(420.0)
            .pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).show(ctx, |ui| {
            let available = ui.available_size();
            let (area, _) = ui.allocate_exact_size(available, egui::Sense::hover());
            let gap = ui.spacing().item_spacing.x;
            let (projects, sidebar) = manager_panes(area, gap);
            #[cfg(test)]
            ui.ctx().data_mut(|d| { d.insert_temp(egui::Id::unique("projects-rect"), projects); d.insert_temp(egui::Id::unique("library-sidebar-rect"), sidebar); });
            ui.scope_builder(egui::UiBuilder::new().max_rect(projects), |ui| {
            ui.set_clip_rect(projects.intersect(ui.clip_rect()));
            egui::ScrollArea::both().id_salt("project-pane").auto_shrink([false, false]).show(ui, |ui| {
            ui.heading("Projects");
            if self.library.is_none() {
                ui.label("The project library is unavailable (see the status bar).");
                return;
            }
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.library_input).desired_width(ui.available_width() * 0.5));
                if ui.add_enabled(!self.library_input.trim().is_empty(), egui::Button::new("New project")).clicked() {
                    create = Some(self.library_input.trim().to_owned());
                }
            });
            ui.separator();
            let search_focused = ui.memory(|m| m.has_focus(search_id));
            let enter = !blocked && search_focused && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
            let search_response = ui.add_enabled(!blocked, egui::TextEdit::singleline(&mut search).id(search_id).hint_text("Search projects").desired_width(ui.available_width()));
            if first_frame && !blocked { search_response.request_focus(); }
            let query = search.trim().to_lowercase();
            let visible: Vec<_> = list.iter().filter(|info| info.name.to_lowercase().contains(&query)).collect();
            if !blocked && search_response.has_focus() && self.library_rename.is_none() {
                let down = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown));
                let up = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp));
                if (down || up) && !visible.is_empty() {
                    let current = visible.iter().position(|i| self.library_selected.as_deref() == Some(i.id.as_str()));
                    let index = match (current, down) {
                        (Some(i), true) => (i + 1).min(visible.len() - 1),
                        (Some(i), false) => i.saturating_sub(1),
                        (None, true) => 0,
                        (None, false) => visible.len() - 1,
                    };
                    self.library_selected = Some(visible[index].id.clone());
                }
                if enter {
                    act = self.library_selected.as_ref().filter(|id| visible.iter().any(|i| &i.id == *id)).map(|id| ("open", id.clone()));
                }
            }
            if list.is_empty() { ui.label("No projects yet."); }
            else if visible.is_empty() { ui.label("No matching projects."); }
            for info in visible {
                let active = self.library_active.as_deref() == Some(info.id.as_str());
                let text = format!("{}{}  (revision {})", info.name, if active { "  - open" } else { "" }, info.revision);
                let selected = self.library_selected.as_deref() == Some(info.id.as_str());
                if ui.selectable_label(selected, text).clicked() { self.library_selected = Some(info.id.clone()); }
            }
            ui.separator();
            let sel = self.library_selected.clone().filter(|id| list.iter().any(|i| &i.id == id && i.name.to_lowercase().contains(&query)));
            if let (Some(id), Some(new_name)) = (&sel, &mut self.library_rename) {
                let id = id.clone();
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(new_name);
                    if ui.button("Apply").clicked() { act = Some(("rename", id)); }
                    if ui.button("Cancel").clicked() { act = Some(("cancel-rename", String::new())); }
                });
            }
            ui.horizontal(|ui| {
                let on = sel.is_some();
                if ui.add_enabled(on, egui::Button::new("Open")).clicked() { act = sel.clone().map(|id| ("open", id)); }
                if ui.add_enabled(on, egui::Button::new("Rename")).clicked() { act = sel.clone().map(|id| ("start-rename", id)); }
                if ui.add_enabled(on, egui::Button::new("Duplicate")).clicked() { act = sel.clone().map(|id| ("duplicate", id)); }
                if ui.add_enabled(on, egui::Button::new("Delete...")).clicked() { act = sel.clone().map(|id| ("delete", id)); }
            });
            ui.horizontal(|ui| {
                if ui.add_enabled(self.library.is_some(), egui::Button::new("Import project...")).on_hover_text("Adds a project package as a new, independent library project; the package file is not changed").clicked() { act = Some(("import", String::new())); }
                if ui.add_enabled(sel.is_some(), egui::Button::new("Export project...")).on_hover_text("Writes a copy to a package file; the project stays in the library and Live Save keeps targeting it").clicked() { act = sel.clone().map(|id| ("export", id)); }
            });
                });
            });
            ui.scope_builder(egui::UiBuilder::new().max_rect(sidebar), |ui| {
                    ui.set_clip_rect(sidebar.intersect(ui.clip_rect()));
                    egui::ScrollArea::both().id_salt("library-pane").auto_shrink([false, false]).show(ui, |ui| {
                    ui.heading("Libraries");
                    ui.separator();
                    ui.add_enabled(self.library.is_some(), egui::Button::selectable(true, "Local library"));
                    ui.small(if self.library.is_some() { "Current library" } else { "Unavailable" });
                    ui.separator();
                    if ui.button("+ Add local library...").clicked() { ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("library-preview"), 1_u8)); }
                    if ui.button("+ Connect remote library...").clicked() { ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("library-preview"), 2_u8)); }
                    ui.small("Adding and connecting libraries is not implemented yet.");
                });
            });
        });
        ctx.data_mut(|d| d.insert_temp(search_id, search));
        self.library_window = open;
        let preview = ctx.data(|d| d.get_temp::<u8>(egui::Id::unique("library-preview"))).unwrap_or(0);
        if open && preview != 0 {
            let mut shown = true;
            let title = if preview == 1 { "Add local library" } else { "Connect remote library" };
            egui::Window::new(title).open(&mut shown).collapsible(false).show(ctx, |ui| {
                ui.label("Preview only — not implemented.");
                ui.add_enabled_ui(false, |ui| {
                    let mut name = String::new();
                    let mut location = String::new();
                    ui.label("Library name");
                    ui.text_edit_singleline(&mut name);
                    ui.label(if preview == 1 { "Local location" } else { "Server address" });
                    ui.text_edit_singleline(&mut location);
                    let _ = ui.button(if preview == 1 { "Add library" } else { "Connect" });
                });
            });
            if !shown { ctx.data_mut(|d| d.remove::<u8>(egui::Id::unique("library-preview"))); }
        } else if !open {
            ctx.data_mut(|d| d.remove::<u8>(egui::Id::unique("library-preview")));
        }
        if let Some(name) = create {
            self.library_input.clear();
            self.request_library_action(LibraryAction::Create(name), ctx);
        }
        if let Some((what, id)) = act {
            match what {
                "open" => self.request_library_action(LibraryAction::Open(id), ctx),
                "start-rename" => self.library_rename = list.iter().find(|i| i.id == id).map(|i| i.name.clone()),
                "cancel-rename" => self.library_rename = None,
                "rename" => {
                    if let Some(name) = self.library_rename.take() { self.library_rename(&id, &name); }
                }
                "duplicate" => self.library_duplicate(&id),
                "import" => self.open_dialog(DialogKind::ImportProject),
                "export" => self.open_dialog(DialogKind::ExportProject(id)),
                "delete" => self.library_delete = Some(id),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::NodeKind;

    #[test]
    fn untitled_save_creates_library_entry_and_keeps_graph() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        app.session.new_project();
        app.session.project.graph.add_node(NodeKind::Contrast, [1.0, 2.0]);
        app.session.touch();
        app.save_project(None, &ctx);
        assert!(app.library_save_name.is_some());
        assert!(app.dialog.is_none());
        assert!(app.save_untitled_named("Work", None, &ctx));
        let id = app.library_active.clone().unwrap();
        let saved = app.library.as_ref().unwrap().load(&id).unwrap();
        assert!(saved.graph.nodes().any(|n| n.kind == NodeKind::Contrast));
        app.session.touch();
        app.save_project(None, &ctx);
        assert_eq!(app.library.as_ref().unwrap().load(&id).unwrap().revision(), 1);
    }

    #[test]
    fn unavailable_library_never_opens_file_dialog() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        app.session.new_project();
        app.library = None;
        app.session.touch();
        app.save_project(Some(Pending::Quit), &ctx);
        assert!(app.dialog.is_none());
        assert!(app.library_save_name.is_none());
        assert!(app.session.dirty);
        assert!(!app.allow_close);
    }

    fn app(dir: &std::path::Path) -> App {
        let ctx = egui::Context::default();
        App::new(&eframe::CreationContext::_new_kittest(ctx), Cli { demo: true, data_dir: Some(dir.to_owned()), ..Default::default() })
    }

    fn count(app: &App, kind: NodeKind) -> usize {
        app.session.project.graph.nodes().filter(|n| n.kind == kind).count()
    }

    fn ids(app: &App) -> Vec<(String, String)> {
        app.library.as_ref().unwrap().list().unwrap().into_iter().map(|i| (i.name, i.id)).collect()
    }

    fn id_of(app: &App, name: &str) -> String {
        ids(app).into_iter().find(|(n, _)| n == name).unwrap().1
    }

    #[test]
    fn manager_search_keyboard_opens_through_save_guard() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        let ctx = egui::Context::default();
        app.request_library_action(LibraryAction::Create("Alpha".into()), &ctx);
        app.request_library_action(LibraryAction::Create("Beta".into()), &ctx);
        let alpha = id_of(&app, "Alpha");
        app.session.touch();
        app.live.enabled = false;
        app.library_window = true;
        let frame = |app: &mut App, events| {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 700.0))), events, ..Default::default() };
            ctx.run_ui(input, |ui| app.library_windows(ui.ctx())).drop_without_applying_deltas();
        };
        let key = |key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        frame(&mut app, vec![egui::Event::Text("aLpH".into())]);
        frame(&mut app, vec![key(egui::Key::ArrowDown)]);
        assert_eq!(app.library_selected.as_deref(), Some(alpha.as_str()));
        frame(&mut app, vec![key(egui::Key::Enter)]);
        assert!(app.prompt.is_some());
        assert_ne!(app.library_active.as_deref(), Some(alpha.as_str()));
        frame(&mut app, vec![key(egui::Key::Enter)]);
        assert!(app.prompt.is_some());
    }

    #[test]
    fn manager_panes_stack_when_narrow() {
        let area = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 400.0));
        let (projects, libraries) = manager_panes(area, 8.0);
        assert!(projects.bottom() <= libraries.top());
        assert_eq!(projects.width(), area.width());
        assert_eq!(libraries.width(), area.width());
    }

    #[test]
    fn manager_sidebar_is_right_of_projects() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(dir.path());
        app.library_window = true;
        for width in [800.0, 1200.0] {
            let ctx = egui::Context::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 700.0));
            for _ in 0..3 {
                let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                ctx.run_ui(input, |ui| app.library_windows(ui.ctx())).drop_without_applying_deltas();
            }
            let projects: egui::Rect = ctx.data(|d| d.get_temp(egui::Id::unique("projects-rect"))).unwrap();
            let sidebar: egui::Rect = ctx.data(|d| d.get_temp(egui::Id::unique("library-sidebar-rect"))).unwrap();
            assert!(sidebar.left() >= projects.right(), "{projects:?} {sidebar:?}");
            let center = projects.union(sidebar).center();
            assert!(center.distance(screen.center()) < 24.0, "content centered at {center:?}, viewport {screen:?}");
        }
    }

    #[test]
    fn two_projects_stay_isolated_through_edit_switch_save_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        assert!(app.library.is_some(), "library must open in {:?}", dir.path());
        app.live.enabled = false; // the prompt path (Live Save off)

        // Project A gets a Pixel Sort node (not part of the Develop group a new project starts with),
        // project B a Blur node, both saved.
        app.request_library_action(LibraryAction::Create("A".into()), &ctx);
        assert_eq!(app.session.project_name(), "A");
        app.session.project.graph.add_node(NodeKind::PixelSort, [10.0, 10.0]);
        app.session.touch();
        app.save_project(None, &ctx);
        assert!(!app.session.dirty);
        app.request_library_action(LibraryAction::Create("B".into()), &ctx);
        let (a_vig, b_vig) = (1, count(&app, NodeKind::PixelSort));
        assert_eq!(b_vig, 0, "B must not inherit A's node");
        let b_blur_before = count(&app, NodeKind::Blur);
        app.session.project.graph.add_node(NodeKind::Blur, [20.0, 20.0]);
        app.session.touch();
        app.save_project(None, &ctx);
        let (a_id, b_id) = (id_of(&app, "A"), id_of(&app, "B"));

        // Edit B (unsaved), then ask to switch to A: the prompt appears and nothing switches yet.
        app.session.project.graph.add_node(NodeKind::Blur, [30.0, 30.0]);
        app.session.touch();
        app.request_library_action(LibraryAction::Open(a_id.clone()), &ctx);
        assert!(app.prompt.is_some(), "unsaved change must ask first");
        assert_eq!(app.session.project_name(), "B");
        // "Save" in the prompt: save then carry out the pending switch.
        let pending = app.prompt.take().unwrap();
        app.save_project(Some(pending), &ctx);
        assert_eq!(app.session.project_name(), "A");
        assert_eq!(count(&app, NodeKind::PixelSort), a_vig);
        assert_eq!(count(&app, NodeKind::Blur), b_blur_before, "A must not see B's blur nodes");

        // Reopen the whole library from disk in a fresh app: last opened is A, B kept both edits.
        drop(app);
        let mut app2 = App::new(&eframe::CreationContext::_new_kittest(egui::Context::default()), Cli { data_dir: Some(dir.path().to_owned()), ..Default::default() });
        assert_eq!(app2.library_active.as_deref(), Some(a_id.as_str()));
        assert_eq!(app2.session.project_name(), "A");
        assert_eq!(count(&app2, NodeKind::PixelSort), a_vig);
        assert_eq!(count(&app2, NodeKind::Blur), b_blur_before);
        app2.request_library_action(LibraryAction::Open(b_id.clone()), &ctx);
        assert_eq!(app2.session.project_name(), "B");
        assert_eq!(count(&app2, NodeKind::PixelSort), 0);
        assert_eq!(count(&app2, NodeKind::Blur), b_blur_before + 2);
    }

    #[test]
    fn discard_rename_duplicate_and_confirmed_delete() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        app.live.enabled = false; // the prompt path (Live Save off)
        app.request_library_action(LibraryAction::Create("One".into()), &ctx);
        let one = id_of(&app, "One");
        app.session.project.graph.add_node(NodeKind::PixelSort, [1.0, 1.0]);
        app.session.touch();
        app.request_library_action(LibraryAction::Create("Two".into()), &ctx);
        // Discard from the prompt: the edit of One is dropped, Two opens.
        let pending = app.prompt.take().unwrap();
        app.execute(pending, &ctx);
        assert_eq!(app.session.project_name(), "Two");
        app.request_library_action(LibraryAction::Open(one.clone()), &ctx);
        assert_eq!(count(&app, NodeKind::PixelSort), 0, "discarded edit must not persist");

        app.library_rename(&one, "Uno");
        assert_eq!(app.session.project_name(), "Uno");
        assert!(app.library.as_mut().unwrap().rename(&one, "  ").is_err());
        app.library_duplicate(&one);
        let names: Vec<String> = ids(&app).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["Two", "Uno", "Uno copy"]);

        // Delete is only done by the confirmed path; deleting the open project leaves an untitled one.
        app.library_delete = Some(one.clone());
        assert_eq!(ids(&app).len(), 3);
        app.library_delete_confirmed(&one);
        assert_eq!(ids(&app).len(), 2);
        assert_eq!(app.library_active, None);
        assert_eq!(app.session.project_name(), "Untitled project");
        assert!(app.library.as_ref().unwrap().load(&one).is_err());
    }

    #[test]
    fn new_project_asks_a_name_and_creates_a_library_project() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        app.run(Command::NewProject, &ctx);
        assert!(app.library_new_name.is_some() && app.dialog.is_none());
        app.request_library_action(LibraryAction::Create("Fresh".into()), &ctx);
        assert_eq!(app.session.project_name(), "Fresh");
        assert!(app.library_active.is_some());
    }

    #[test]
    fn closing_untitled_work_with_save_asks_a_name_not_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        app.session.new_project();
        app.session.touch();
        app.save_project(Some(Pending::Quit), &ctx);
        assert!(app.library_save_name.is_some() && app.dialog.is_none() && !app.allow_close);
        assert!(app.save_untitled_named("Closing", Some(Pending::Quit), &ctx));
        assert!(app.allow_close && !app.session.dirty);
    }

    #[test]
    fn recovery_copy_of_unsaved_work_is_loaded_and_saved_into_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        app.session.new_project();
        app.session.project.graph.add_node(NodeKind::Contrast, [1.0, 2.0]);
        app.session.touch();
        let file = app.session.project.save_recovery(&app.dirs.recovery(), None, "crash").unwrap();
        app.session.new_project();
        app.recover(&file, &ctx);
        assert!(app.session.dirty && app.library_active.is_none());
        assert!(app.session.project.graph.nodes().any(|n| n.kind == NodeKind::Contrast));
        assert!(app.save_untitled_named("Recovered", None, &ctx));
        assert!(app.library.as_ref().unwrap().list().unwrap().iter().any(|p| p.name == "Recovered"));
    }

    fn active_project(app: &mut App, ctx: &egui::Context, name: &str) -> String {
        app.request_library_action(LibraryAction::Create(name.into()), ctx);
        app.library_active.clone().unwrap()
    }

    fn stored_nodes(app: &App, id: &str) -> usize {
        app.library.as_ref().unwrap().load(id).unwrap().graph.nodes().count()
    }

    fn edit(app: &mut App) {
        app.session.project.graph.add_node(NodeKind::Contrast, [1.0, 2.0]);
        app.session.touch();
    }

    fn image(id: u64) -> rawgraph_project::ImageEntry {
        rawgraph_project::ImageEntry {
            id: rawgraph_core::ImageId(id), uuid: format!("image-{id}"),
            path: PathBuf::from(format!("/photos/{id}.raw")), content_hash: id.to_string(),
            file_size: 1, modified_unix_ms: None, capture: Default::default(), rating: 0,
            flag: rawgraph_project::Flag::None, color_label: None, keywords: vec![], missing: false,
        }
    }

    #[test]
    fn resume_selection_survives_live_save_switch_close_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        let a = active_project(&mut app, &ctx, "A");
        app.session.project.merge_found(&[image(1), image(2)]);
        let node = app.session.project.graph.add_node(NodeKind::Contrast, [1.0, 2.0]);
        let pin = app.session.project.graph.nodes().next().unwrap().id;
        app.session.touch();
        app.save_project(None, &ctx);
        app.session.refresh_visible();
        app.session.selected_node = Some(node);
        app.session.selected = Some(rawgraph_core::ImageId(2));
        app.session.viewed_node = Some(pin);
        let t = Instant::now();
        app.live_save_step(t, false, &ctx);
        app.live_save_step(t + Duration::from_secs(2), false, &ctx);
        assert!(!app.session.dirty);
        let saved = app.library.as_ref().unwrap().load(&a).unwrap();
        assert_eq!((saved.resume_node, saved.resume_image), (Some(node), Some(rawgraph_core::ImageId(2))));
        assert_eq!(app.session.viewed_node, Some(pin));
        let b = active_project(&mut app, &ctx, "B");
        let bnode = app.session.project.graph.nodes().last().unwrap().id;
        app.session.selected_node = Some(bnode);
        app.request_library_action(LibraryAction::Open(a.clone()), &ctx);
        assert_eq!((app.session.selected_node, app.session.selected), (Some(node), Some(rawgraph_core::ImageId(2))));
        assert_eq!(app.session.viewed_node, None);
        app.session.selected = Some(rawgraph_core::ImageId(1));
        app.run(Command::Quit, &ctx);
        assert!(app.allow_close);
        drop(app);
        let mut app = App::new(&eframe::CreationContext::_new_kittest(egui::Context::default()), Cli { data_dir: Some(dir.path().to_owned()), ..Default::default() });
        assert_eq!((app.session.selected_node, app.session.selected), (Some(node), Some(rawgraph_core::ImageId(1))));
        app.request_library_action(LibraryAction::Open(b), &ctx);
        assert_eq!(app.session.selected_node, Some(bnode));
    }

    #[test]
    fn selection_alone_is_saved_on_close_and_makes_no_revision() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        let id = active_project(&mut app, &ctx, "Sel");
        app.session.project.merge_found(&[image(1), image(2)]);
        app.session.touch();
        app.save_project(None, &ctx);
        app.session.refresh_visible();
        let revision = app.library.as_ref().unwrap().load(&id).unwrap().revision();
        let node = app.session.project.graph.nodes().last().unwrap().id;
        app.session.selected_node = Some(node);
        app.session.selected = Some(rawgraph_core::ImageId(2));
        assert!(!app.session.dirty && app.session.resume_changed());
        // The window closes before Live Save's debounce has elapsed.
        app.shutdown();
        let saved = app.library.as_ref().unwrap().load(&id).unwrap();
        assert_eq!((saved.resume_node, saved.resume_image), (Some(node), Some(rawgraph_core::ImageId(2))));
        assert_eq!(saved.revision(), revision, "a selection is not a revision");
        drop(app);
        let app = App::new(&eframe::CreationContext::_new_kittest(egui::Context::default()), Cli { data_dir: Some(dir.path().to_owned()), ..Default::default() });
        assert_eq!((app.session.selected_node, app.session.selected), (Some(node), Some(rawgraph_core::ImageId(2))));
        assert_eq!(app.session.target_node(), Some(node));
    }

    #[test]
    fn resume_selection_rejects_stale_ids_and_survives_scan_save() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        let id = active_project(&mut app, &ctx, "Scan");
        let mut stale = app.library.as_ref().unwrap().load(&id).unwrap();
        stale.resume_node = Some(rawgraph_core::NodeId(u64::MAX));
        stale.resume_image = Some(rawgraph_core::ImageId(u64::MAX));
        app.library.as_mut().unwrap().save(&mut stale, "stale").unwrap();
        app.request_library_action(LibraryAction::Open(id.clone()), &ctx);
        assert_eq!(app.session.selected_node, None);
        assert_eq!(app.session.selected, None);
        app.session.begin_scan();
        let mut finished = app.session.project.clone();
        finished.merge_found(&[image(1), image(2)]);
        app.session.scan_catalog(vec![image(1), image(2)]);
        app.session.selected = Some(rawgraph_core::ImageId(2));
        app.save_project(None, &ctx);
        app.session.finish_scan(finished, false);
        assert_eq!(app.session.selected, Some(rawgraph_core::ImageId(2)));
        app.request_library_action(LibraryAction::Create("Other".into()), &ctx);
        app.request_library_action(LibraryAction::Open(id), &ctx);
        assert_eq!(app.session.selected, Some(rawgraph_core::ImageId(2)));
    }

    #[test]
    fn live_save_persists_edits_without_ctrl_s_and_coalesces() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        let id = active_project(&mut app, &ctx, "Live");
        let before = stored_nodes(&app, &id);
        let t0 = Instant::now();
        // Many frames of edits: nothing is written while they continue.
        for i in 0..50u64 {
            edit(&mut app);
            app.live_save_step(t0 + Duration::from_millis(i * 16), false, &ctx);
        }
        assert_eq!(stored_nodes(&app, &id), before);
        assert!(app.session.dirty && app.dialog.is_none());
        app.live_save_step(t0 + Duration::from_millis(49 * 16 + 1600), false, &ctx);
        assert!(!app.session.dirty);
        assert_eq!(stored_nodes(&app, &id), before + 50);
        assert_eq!(app.library.as_ref().unwrap().load(&id).unwrap().revision(), 1, "50 edits, one revision");
        // A reopened library sees the edits (no Ctrl+S anywhere).
        let reopened = rawgraph_project::library::Library::open(&app.dirs.library()).unwrap();
        assert_eq!(reopened.load(&id).unwrap().graph.nodes().count(), before + 50);
    }

    #[test]
    fn live_save_waits_for_a_gesture_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        let id = active_project(&mut app, &ctx, "Drag");
        let before = stored_nodes(&app, &id);
        let t0 = Instant::now();
        edit(&mut app);
        app.live_save_step(t0, true, &ctx);
        app.live_save_step(t0 + Duration::from_secs(60), true, &ctx);
        assert_eq!(stored_nodes(&app, &id), before);
        app.live_save_step(t0 + Duration::from_secs(61), false, &ctx);
        assert_eq!(stored_nodes(&app, &id), before + 1);
    }

    #[test]
    fn switching_projects_flushes_pending_edits_without_asking() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        let a = active_project(&mut app, &ctx, "A");
        let before = stored_nodes(&app, &a);
        edit(&mut app);
        app.request_library_action(LibraryAction::Create("B".into()), &ctx);
        assert!(app.prompt.is_none(), "live save makes the question unnecessary");
        assert_eq!(app.session.project_name(), "B");
        assert_eq!(stored_nodes(&app, &a), before + 1);
    }

    #[test]
    fn closing_flushes_pending_edits_and_closes() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        let id = active_project(&mut app, &ctx, "Closing");
        let before = stored_nodes(&app, &id);
        edit(&mut app);
        app.run(Command::Quit, &ctx);
        assert!(app.prompt.is_none() && app.allow_close);
        assert_eq!(stored_nodes(&app, &id), before + 1);
    }

    #[test]
    fn retry_after_transient_library_failure_saves_the_same_edits() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        let id = active_project(&mut app, &ctx, "Retry");
        let before = stored_nodes(&app, &id);
        edit(&mut app);
        let library = app.library.take();
        assert!(!app.write_library_revision());
        assert!(app.session.dirty && app.live.error.is_some());
        app.library = library;
        assert!(app.write_library_revision());
        assert!(!app.session.dirty && app.live.error.is_none());
        assert_eq!(stored_nodes(&app, &id), before + 1);
        assert_eq!(app.library.as_ref().unwrap().load(&id).unwrap().revision(), 1);
    }

    #[test]
    fn a_failed_save_keeps_the_edits_and_the_dirty_state() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        let id = active_project(&mut app, &ctx, "Fails");
        let before = stored_nodes(&app, &id);
        edit(&mut app);
        // Somebody else saved the project first: the write conflicts.
        let mut other = app.library.as_ref().unwrap().load(&id).unwrap();
        app.library.as_mut().unwrap().save(&mut other, "other").unwrap();
        let t0 = Instant::now();
        app.live_save_step(t0, false, &ctx);
        app.live_save_step(t0 + Duration::from_secs(2), false, &ctx);
        assert!(app.session.dirty && app.live.error.is_some());
        assert!(app.session.project.graph.nodes().count() > before);
        // Not retried every frame ...
        let revision = app.library.as_ref().unwrap().load(&id).unwrap().revision();
        app.live_save_step(t0 + Duration::from_secs(30), false, &ctx);
        assert_eq!(app.library.as_ref().unwrap().load(&id).unwrap().revision(), revision);
        // ... and closing does not discard the edits.
        app.run(Command::Quit, &ctx);
        assert!(app.prompt.is_some() && !app.allow_close);
    }

    #[test]
    fn untitled_work_asks_a_name_once_and_cancelling_keeps_the_edits() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        app.session.new_project();
        edit(&mut app);
        let t0 = Instant::now();
        app.live_save_step(t0, false, &ctx);
        app.live_save_step(t0 + Duration::from_secs(2), false, &ctx);
        assert!(app.library_save_name.is_some() && app.dialog.is_none());
        // Cancel: edits stay, and the question does not come back every frame.
        app.library_save_name = None;
        app.live.declined = true;
        app.live_save_step(t0 + Duration::from_secs(10), false, &ctx);
        assert!(app.library_save_name.is_none() && app.session.dirty);
        assert!(app.library.as_ref().unwrap().list().unwrap().is_empty());
        // Naming it saves it; later edits save without a question.
        assert!(app.save_untitled_named("Named", None, &ctx));
        let id = app.library_active.clone().unwrap();
        let before = stored_nodes(&app, &id);
        edit(&mut app);
        app.live_save_step(t0 + Duration::from_secs(20), false, &ctx);
        app.live_save_step(t0 + Duration::from_secs(22), false, &ctx);
        assert!(app.library_save_name.is_none());
        assert_eq!(stored_nodes(&app, &id), before + 1);
    }

    #[test]
    fn live_save_off_leaves_edits_unsaved() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        let id = active_project(&mut app, &ctx, "Off");
        let before = stored_nodes(&app, &id);
        app.live.enabled = false;
        edit(&mut app);
        let t0 = Instant::now();
        app.live_save_step(t0, false, &ctx);
        app.live_save_step(t0 + Duration::from_secs(60), false, &ctx);
        assert_eq!(stored_nodes(&app, &id), before);
        assert!(app.session.dirty);
    }

    #[test]
    fn export_writes_a_copy_and_import_makes_an_independent_entry() {
        let dir = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        let id = active_project(&mut app, &ctx, "Src");
        edit(&mut app);
        let target = out.path().join("copy.rawgraph");
        let nodes = app.session.project.graph.nodes().count();
        app.library_export_package(&id, target.clone());
        // Export changes neither the open project nor the save target.
        assert_eq!(app.library_active.as_deref(), Some(id.as_str()));
        assert!(app.session.dirty && app.dialog.is_none());
        let bytes = std::fs::read(&target).unwrap();
        // Import: a new entry, the package file is untouched.
        app.library_import_package(&target);
        assert_eq!(std::fs::read(&target).unwrap(), bytes, "the package is not modified");
        let list = app.library.as_ref().unwrap().list().unwrap();
        let imported = list.iter().find(|p| p.name == "copy").expect("imported entry");
        assert_ne!(imported.id, id);
        assert_eq!(app.library_active.as_deref(), Some(id.as_str()), "the open project stays");
        assert_eq!(app.library.as_ref().unwrap().load(&imported.id).unwrap().graph.nodes().count(), nodes);
        // Editing and saving the open project never touches the package or the import.
        edit(&mut app);
        app.save_project(None, &ctx);
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        assert_eq!(app.library.as_ref().unwrap().load(&imported.id).unwrap().graph.nodes().count(), nodes);
        assert!(app.dialog.is_none());
    }

    #[test]
    fn importing_a_broken_package_reports_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let _ = &ctx;
        let mut app = app(dir.path());
        let bad = dir.path().join("bad.rawgraph");
        std::fs::write(&bad, b"not a project").unwrap();
        app.library_import_package(&bad);
        assert!(app.library.as_ref().unwrap().list().unwrap().is_empty());
    }
}
