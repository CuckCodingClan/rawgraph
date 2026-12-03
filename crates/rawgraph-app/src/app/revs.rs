//! Revisions in the window: the outcome of a save, the questions of a conflict, the History
//! window and the project line of the status bar. The decisions themselves are in
//! `save_flow.rs` and `revisions.rs`; this only draws them and carries out their results.

use super::*;

use crate::revisions;

/// State of the History window.
#[derive(Default)]
pub(super) struct HistoryUi {
    pub open: bool,
    pub selected: Option<u64>,
    /// (revision, graph changes seen, lines): the comparison, made again only when one of them changes.
    cache: Option<(u64, u64, Vec<String>)>,
}

impl App {
    /// Project name, revision and "unsaved" at the left end of the status bar.
    pub(super) fn project_status(&mut self, ui: &mut egui::Ui) {
        if self.session.demo {
            return;
        }
        ui.label(RichText::new(self.session.project_name()).strong());
        let rev = self.session.project.revision();
        ui.label(RichText::new(format!("rev {rev}")).weak()).on_hover_text(if rev == 0 { "Not saved as a revision yet" } else { "The revision this copy is based on" });
        let warn = egui::Color32::from_rgb(255, 190, 90);
        if let Some(e) = &self.live.error {
            ui.label(RichText::new("Save failed").color(egui::Color32::from_rgb(255, 110, 110))).on_hover_text(format!("{e}\nYour edits remain open and unsaved. Fix the problem, then retry. If another copy saved a newer revision, export your edits as a project copy before switching projects."));
            if ui.button("Retry save").on_hover_text("Retry the library write without discarding edits").clicked() {
                self.write_library_revision();
            }
        } else if self.session.dirty && self.live.enabled && self.library_active.is_some() {
            ui.label(RichText::new("Saving...").color(warn)).on_hover_text("Live Save writes a moment after you stop editing");
        } else if self.session.dirty {
            ui.label(RichText::new("unsaved").color(warn));
        } else if self.library_active.is_some() {
            ui.label(RichText::new("Saved").weak());
        }
        ui.separator();
    }

    /// File > History...
    pub(super) fn history_window(&mut self, ctx: &egui::Context) {
        if !self.history_ui.open {
            return;
        }
        let rows = revisions::rows(&self.session.project);
        let selected_row = self.history_ui.selected.and_then(|r| rows.iter().find(|row| row.revision == r)).cloned();
        if selected_row.is_none() {
            self.history_ui.selected = None;
        }
        // The comparison is read from the project only when the selection or the graph changed.
        let changes = self.history.changes();
        let wanted = selected_row.as_ref().filter(|r| r.has_graph).map(|r| r.revision);
        if let Some(rev) = wanted {
            let stale = self.history_ui.cache.as_ref().is_none_or(|(r, c, _)| *r != rev || *c != changes);
            if stale {
                let ids: Vec<ImageId> = self.session.project.images().iter().map(|e| e.id).collect();
                let lines = match self.session.project.graph_at(rev) {
                    Some(g) => revisions::compare_lines(&self.session.project.graph, &g, &ids),
                    None => vec!["The graph of this revision could not be read.".to_owned()],
                };
                self.history_ui.cache = Some((rev, changes, lines));
            }
        }
        let lines: Vec<String> = match (wanted, &self.history_ui.cache) {
            (Some(rev), Some((r, _, l))) if *r == rev => l.clone(),
            _ => Vec::new(),
        };
        let mut open = true;
        let mut clicked: Option<u64> = None;
        let mut restore = false;
        let area = self.window_area;
        let window = egui::Window::new("History").open(&mut open).default_width(800.0).collapsible(false);
        let window = if area.is_positive() { window.constrain_to(area).default_pos(area.center() - egui::vec2(400.0, 230.0)) } else { window };
        window.show(ctx, |ui| {
            if rows.is_empty() {
                ui.label("No revisions yet. Every Save adds one to the project file.");
                return;
            }
            egui::ScrollArea::vertical().max_height(230.0).auto_shrink([false, true]).show(ui, |ui| {
                egui::Grid::new("history_grid").num_columns(5).spacing([14.0, 4.0]).striped(true).show(ui, |ui| {
                    for h in ["Revision", "Date", "Author", "Device", "Summary"] {
                        ui.label(RichText::new(h).weak());
                    }
                    ui.end_row();
                    for row in &rows {
                        let sel = self.history_ui.selected == Some(row.revision);
                        if ui.selectable_label(sel, row.revision.to_string()).clicked() {
                            clicked = Some(row.revision);
                        }
                        ui.label(&row.when);
                        ui.label(&row.author);
                        ui.label(&row.device);
                        if ui.selectable_label(sel, row.summary_text()).clicked() {
                            clicked = Some(row.revision);
                        }
                        ui.end_row();
                    }
                });
            });
            ui.separator();
            match &selected_row {
                None => {
                    ui.label(RichText::new("Select a revision to compare it with the current graph.").weak());
                }
                Some(row) => {
                    ui.label(RichText::new(format!("Revision {} compared with the current graph", row.revision)).strong());
                    if row.has_graph {
                        for l in &lines {
                            ui.label(l);
                        }
                    } else {
                        ui.label("The graph of this revision was not kept, so it cannot be restored.");
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(row.has_graph, egui::Button::new("Restore this graph")).on_hover_text("Replaces the current graph; Undo brings the previous one back. Ratings, flags, labels and the image list are not touched.").clicked() {
                            restore = true;
                        }
                    });
                }
            }
        });
        if let Some(r) = clicked {
            self.history_ui.selected = Some(r);
        }
        if restore {
            if let Some(row) = &selected_row {
                match revisions::restore_graph_notes(&mut self.session, &mut self.history, row.revision) {
                    Ok((true, notes)) => {
                        self.editor.request_frame_all();
                        self.status.clear_notes();
                        self.status.info(format!("Restored the graph of revision {}; Undo brings the previous graph back", row.revision));
                        self.status.migration("Restore", notes);
                    }
                    Ok((false, _)) => self.status.info("That graph is the same as the current one"),
                    Err(e) => self.status.error(e),
                }
            }
        }
        if !open {
            self.history_ui.open = false;
        }
    }
}
