//! Read-only metadata for the effective primary image.
use std::{path::PathBuf, sync::mpsc::{self, Receiver}, time::{Duration, SystemTime}};
type CacheKey = (PathBuf, Option<SystemTime>, u64);
use rawgraph_core::ImageId;
use eframe::egui;
use crate::session::Session;

#[derive(Default)]
pub(crate) struct MetadataPanel {
    path: Option<PathBuf>,
    key: Option<CacheKey>,
    cache: Vec<(CacheKey, rawgraph_io::InspectedMetadata)>,
    receiver: Option<Receiver<rawgraph_io::InspectedMetadata>>,
    result: Option<rawgraph_io::InspectedMetadata>,
    search: String,
}

impl MetadataPanel {
    fn load(&mut self, path: Option<PathBuf>, ctx: &egui::Context) {
        self.path = path.clone();
        self.key = path.as_ref().map(|p| {
            let metadata = std::fs::metadata(p).ok();
            (p.clone(), metadata.as_ref().and_then(|m| m.modified().ok()), metadata.as_ref().map_or(0, |m| m.len()))
        });
        self.receiver = None;
        self.result = None;
        if let Some(index) = self.key.as_ref().and_then(|key| self.cache.iter().position(|(k, _)| k == key)) {
            let entry = self.cache.remove(index);
            self.result = Some(entry.1.clone());
            self.cache.push(entry);
            return;
        }
        if let Some(path) = path {
            let (tx, rx) = mpsc::sync_channel(1);
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = rawgraph_io::inspect_metadata(&path);
                let _ = tx.send(result);
                ctx.request_repaint();
            });
            self.receiver = Some(rx);
        }
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, session: &Session, image: Option<ImageId>) {
        let path = image.and_then(|id| session.entry(id)).map(|entry| entry.path.clone());
        if self.path != path { self.load(path, ui.ctx()); }
        ui.horizontal(|ui| {
            ui.label("Search");
            ui.text_edit_singleline(&mut self.search);
            if ui.button("Reload").clicked() {
                if let Some(key) = &self.key { self.cache.retain(|(k, _)| k != key); }
                self.load(self.path.clone(), ui.ctx());
            }
        });
        if let Some(rx) = &self.receiver {
            match rx.try_recv() {
                Ok(result) => {
                    if let Some(key) = &self.key {
                        self.cache.push((key.clone(), result.clone()));
                        if self.cache.len() > 8 { self.cache.remove(0); }
                    }
                    self.result = Some(result);
                    self.receiver = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => { self.receiver = None; ui.label("Metadata reader stopped unexpectedly."); }
                Err(mpsc::TryRecvError::Empty) => { ui.label("Reading metadata…"); ui.ctx().request_repaint_after(Duration::from_millis(200)); }
            }
        }
        if self.path.is_none() { ui.label("Select a photo to inspect metadata."); return; }
        let Some(data) = &self.result else { return };
        let query = self.search.trim().to_lowercase();
        let visible: Vec<_> = data.fields.iter().filter(|f| matches_query(&f.name, &f.value, &query) || (!query.is_empty() && f.group.to_lowercase().contains(&query))).collect();
        ui.horizontal(|ui| {
            ui.label(format!("{} matches", visible.len()));
            if ui.button("Copy").clicked() {
                let text = visible.iter().map(|f| format!("{}\t{}\t{}", f.group, f.name, f.value)).collect::<Vec<_>>().join("\n");
                ui.ctx().copy_text(text);
            }
        });
        egui::ScrollArea::vertical().show(ui, |ui| {
            for group in ["Capture", "Camera", "Lens", "File", "GPS", "Description", "EXIF: Image", "EXIF: Photo", "EXIF: GPS", "EXIF: Interop", "EXIF: Thumbnail", "Embedded XMP", "Sidecar XMP", "IPTC"] {
                let fields: Vec<_> = visible.iter().filter(|f| f.group == group).collect();
                if !fields.is_empty() {
                    let raw = group.starts_with("EXIF:") || group.contains("XMP") || group == "IPTC";
                    egui::CollapsingHeader::new(group).default_open(!raw).open(if query.is_empty() { None } else { Some(true) }).show(ui, |ui| {
                        egui::Grid::new(("metadata", group)).striped(true).show(ui, |ui| {
                            for field in fields {
                                ui.label(&field.name);
                                let response = ui.add(egui::Label::new(&field.value).wrap().selectable(true));
                                response.context_menu(|ui| {
                                    if ui.button("Copy value").clicked() {
                                        ui.ctx().copy_text(field.value.clone());
                                        ui.close();
                                    }
                                });
                                ui.end_row();
                            }
                        });
                    });
                }
            }
            for notice in &data.notices { if matches_query("", notice, &query) { ui.label(notice); } }
        });
    }
}
fn matches_query(name: &str, value: &str, query: &str) -> bool {
    query.is_empty() || name.to_lowercase().contains(query) || value.to_lowercase().contains(query)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn search_matches_names_and_values_case_insensitively() {
        assert!(matches_query("Camera Model", "Sony", "camera"));
        assert!(matches_query("Model", "Sony", "sony"));
        assert!(!matches_query("Model", "Sony", "lens"));
    }
}
