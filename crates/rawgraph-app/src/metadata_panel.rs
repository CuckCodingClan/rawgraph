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
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for group in ["Image", "Sensor", "Capture", "Camera", "Lens", "File", "GPS", "Description", "EXIF (RAW decoder)", "EXIF: Image", "EXIF: Photo", "EXIF: GPS", "EXIF: Interop", "EXIF: Thumbnail", "Embedded XMP", "Sidecar XMP", "IPTC"] {
                let fields: Vec<_> = visible.iter().filter(|f| f.group == group).collect();
                if !fields.is_empty() {
                    let raw = group.starts_with("EXIF:") || group == "EXIF (RAW decoder)" || group.contains("XMP") || group == "IPTC";
                    egui::CollapsingHeader::new(group).default_open(!raw).open(if query.is_empty() { None } else { Some(true) }).show(ui, |ui| {
                        for field in fields {
                            ui.horizontal_top(|ui| {
                                let width = ui.available_width();
                                let spacing = ui.spacing().item_spacing.x;
                                let name_width = (width - spacing).max(0.0) * 0.3;
                                ui.add_sized([name_width, 0.0], egui::Label::new(&field.name).wrap());
                                let response = ui.add_sized([ui.available_width(), 0.0], egui::Label::new(&field.value).wrap().selectable(true));
                                #[cfg(test)]
                                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("test-metadata-value-rect"), response.rect));
                                response.context_menu(|ui| {
                                    if ui.button("Copy value").clicked() {
                                        ui.ctx().copy_text(field.value.clone());
                                        ui.close();
                                    }
                                });
                            });
                        }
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
    #[test]
    fn metadata_values_use_available_width() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session::new(crate::session::tests::png_project(dir.path(), 1), crate::session::tests::provider());
        let path = session.entry(session.visible()[0]).unwrap().path.clone();
        let mut panel = MetadataPanel {
            path: Some(path),
            result: Some(rawgraph_io::InspectedMetadata {
                fields: vec![rawgraph_io::MetadataField { group: "Camera".into(), name: "Model".into(), value: "EOS R5".into() }],
                notices: vec![],
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        for width in [400.0, 800.0] {
            for _ in 0..3 {
                let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 600.0))), ..Default::default() };
                ctx.run_ui(raw, |ui| { egui::CentralPanel::default().show(ui, |ui| panel.show(ui, &session, Some(session.visible()[0]))); }).drop_without_applying_deltas();
            }
            let rect: egui::Rect = ctx.data(|d| d.get_temp(egui::Id::unique("test-metadata-value-rect"))).unwrap();
            assert!(rect.width() > width * 0.5, "value width {} of {width}", rect.width());
        }
    }
    #[test] fn search_matches_names_and_values_case_insensitively() {
        assert!(matches_query("Camera Model", "Sony", "camera"));
        assert!(matches_query("Model", "Sony", "sony"));
        assert!(!matches_query("Model", "Sony", "lens"));
    }
}
