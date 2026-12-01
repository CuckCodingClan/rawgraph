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
                self.status.info(format!("Saved {} in the library", name.trim()));
                if let Some(next) = then { self.execute(next, ctx); }
                true
            }
            Err(e) => { self.status.error(format!("Save failed; changes remain open: {e}")); false }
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
                Some(false) => self.status.info("Not saved; the project still has unsaved changes"),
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
        if !self.library_window { return; }
        let list = self.library.as_ref().map(|l| l.list()).transpose().unwrap_or_else(|e| { self.status.error(format!("Cannot list projects: {e}")); None }).unwrap_or_default();
        let mut open = true;
        let mut create = None;
        let mut act: Option<(&str, String)> = None;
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
            if list.is_empty() { ui.label("No projects yet."); }
            for info in &list {
                let active = self.library_active.as_deref() == Some(info.id.as_str());
                let text = format!("{}{}  (revision {})", info.name, if active { "  - open" } else { "" }, info.revision);
                let selected = self.library_selected.as_deref() == Some(info.id.as_str());
                if ui.selectable_label(selected, text).clicked() { self.library_selected = Some(info.id.clone()); }
            }
            ui.separator();
            let sel = self.library_selected.clone().filter(|id| list.iter().any(|i| &i.id == id));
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

        // Project A gets a Contrast node, project B a Blur node, both saved.
        app.request_library_action(LibraryAction::Create("A".into()), &ctx);
        assert_eq!(app.session.project_name(), "A");
        app.session.project.graph.add_node(NodeKind::Contrast, [10.0, 10.0]);
        app.session.touch();
        app.save_project(None, &ctx);
        assert!(!app.session.dirty);
        app.request_library_action(LibraryAction::Create("B".into()), &ctx);
        let (a_contrast, b_contrast) = (1, count(&app, NodeKind::Contrast));
        assert_eq!(b_contrast, 0, "B must not inherit A's node");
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
        assert_eq!(count(&app, NodeKind::Contrast), a_contrast);
        assert_eq!(count(&app, NodeKind::Blur), b_blur_before, "A must not see B's blur nodes");

        // Reopen the whole library from disk in a fresh app: last opened is A, B kept both edits.
        drop(app);
        let mut app2 = App::new(&eframe::CreationContext::_new_kittest(egui::Context::default()), Cli { data_dir: Some(dir.path().to_owned()), ..Default::default() });
        assert_eq!(app2.library_active.as_deref(), Some(a_id.as_str()));
        assert_eq!(app2.session.project_name(), "A");
        assert_eq!(count(&app2, NodeKind::Contrast), a_contrast);
        assert_eq!(count(&app2, NodeKind::Blur), b_blur_before);
        app2.request_library_action(LibraryAction::Open(b_id.clone()), &ctx);
        assert_eq!(app2.session.project_name(), "B");
        assert_eq!(count(&app2, NodeKind::Contrast), 0);
        assert_eq!(count(&app2, NodeKind::Blur), b_blur_before + 2);
    }

    #[test]
    fn discard_rename_duplicate_and_confirmed_delete() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = app(dir.path());
        app.request_library_action(LibraryAction::Create("One".into()), &ctx);
        let one = id_of(&app, "One");
        app.session.project.graph.add_node(NodeKind::Contrast, [1.0, 1.0]);
        app.session.touch();
        app.request_library_action(LibraryAction::Create("Two".into()), &ctx);
        // Discard from the prompt: the edit of One is dropped, Two opens.
        let pending = app.prompt.take().unwrap();
        app.execute(pending, &ctx);
        assert_eq!(app.session.project_name(), "Two");
        app.request_library_action(LibraryAction::Open(one.clone()), &ctx);
        assert_eq!(count(&app, NodeKind::Contrast), 0, "discarded edit must not persist");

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
}
