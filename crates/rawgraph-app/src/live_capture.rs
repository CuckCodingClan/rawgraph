//! egui inspector section of the Live Capture node. The runtime lives in `rawgraph-capture`.

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use rawgraph_capture::{mode_label, norm_point, rates_line, LiveNode, Mode, Notify, Region, Status};
use rawgraph_core::NodeId;

/// Repaint callback handed to the capture threads.
fn notify_of(ctx: &egui::Context) -> Notify {
    let ctx = ctx.clone();
    std::sync::Arc::new(move || ctx.request_repaint())
}

/// Inspector section of a Live Capture node.
pub fn section(ui: &mut egui::Ui, session: &mut crate::session::Session, id: NodeId) {
    let provider = session.provider.clone();
    let bypassed = session.project.graph.node(id).is_some_and(|n| n.is_bypassed());
    let live = &mut session.live;
    let node = live.node_mut(id);
    ui.add_space(4.0);
    ui.label(RichText::new("Captures only the device you choose, only after you press Start. Frames stay in memory: nothing is saved or sent.").weak());
    ui.add_space(4.0);
    let running = node.is_running() || matches!(node.status(), Status::Opening);

    if node.poll_listing() {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }

    ui.horizontal(|ui| {
        ui.label("Source");
        ui.add_enabled_ui(!running, |ui| {
            for mode in [Mode::Webcam, Mode::Monitor] {
                if ui.selectable_label(node.mode == mode, mode_label(mode)).clicked() {
                    node.set_mode(mode);
                }
            }
        });
    });
    ui.horizontal(|ui| {
        let busy = node.is_listing();
        if ui.add_enabled(!running && !busy, egui::Button::new(if node.devices.is_empty() { "Find devices" } else { "Refresh devices" })).clicked() {
            node.find_devices(notify_of(ui.ctx()));
        }
        if busy { ui.label(RichText::new("Searching...").weak()); }
    });
    if !node.devices.is_empty() {
        let current = node.selected.and_then(|i| node.devices.get(i)).map_or("Choose a device", |d| d.label.as_str()).to_owned();
        ui.add_enabled_ui(!running, |ui| {
            egui::ComboBox::from_id_salt(("live-device", id.0)).width(ui.available_width() - 8.0).selected_text(current).show_ui(ui, |ui| {
                for (i, d) in node.devices.iter().enumerate() {
                    ui.selectable_value(&mut node.selected, Some(i), &d.label);
                }
            });
        });
    }
    ui.add_space(4.0);
    let device = node.device();
    ui.horizontal(|ui| {
        if running {
            if ui.button("Stop").clicked() {
                live.stop(id, provider.as_ref());
            }
        } else if ui.add_enabled(device.is_some(), egui::Button::new("Start")).on_hover_text("Open the selected device and show its newest frame").clicked() {
            if let Some(device) = device {
                live.start(id, device, notify_of(ui.ctx()), provider.clone());
            }
        }
    });
    let (view_fps, scope_fps) = live.view_scope_fps(Instant::now());
    let node = live.node_mut(id);
    match node.status() {
        Status::Idle => { ui.label(RichText::new("Stopped. Nothing is captured.").weak()); }
        Status::Opening => { ui.label("Opening device..."); }
        Status::Running if bypassed => { ui.label(RichText::new("Bypassed: paused, no frames are read.").color(Color32::from_rgb(255, 196, 120))); }
        Status::Running => {
            ui.label(RichText::new("Live").color(Color32::from_rgb(120, 220, 140)));
            ui.label(RichText::new(rates_line(node.capture_fps(), view_fps, scope_fps)).small().weak());
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        Status::Failed(e) => { ui.label(RichText::new(e).color(Color32::from_rgb(255, 120, 110))); }
    }
    if let Some(e) = &node.error {
        ui.label(RichText::new(e).color(Color32::from_rgb(255, 120, 110)));
    }
    if node.mode == Mode::Monitor {
        region_ui(ui, node);
    }
}

/// Drag a region over the fitted (uncropped) monitor preview; Clear crop removes it.
fn region_ui(ui: &mut egui::Ui, node: &mut LiveNode) {
    ui.add_space(6.0);
    ui.label(RichText::new("Region").strong());
    let thumb = node.thumb();
    let Some(thumb) = thumb else {
        ui.label(RichText::new("Start the monitor to drag a region over its preview.").weak());
        return;
    };
    if node.tex.as_ref().is_none_or(|(g, _)| *g != thumb.generation) {
        let image = egui::ColorImage::from_rgba_unmultiplied([thumb.width as usize, thumb.height as usize], &thumb.rgba);
        let tex = ui.ctx().load_texture("live capture region preview", image, egui::TextureOptions::LINEAR);
        node.tex = Some((thumb.generation, Box::new(tex)));
    }
    let avail = (ui.available_width() - 8.0).max(32.0);
    let aspect = thumb.height as f32 / thumb.width.max(1) as f32;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(avail, avail * aspect), egui::Sense::click_and_drag());
    if let Some(tex) = node.tex.as_ref().and_then(|(_, t)| t.downcast_ref::<egui::TextureHandle>()) {
        ui.painter().image(tex.id(), rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
    }
    let norm = |p: egui::Pos2| norm_point([p.x, p.y], [rect.min.x, rect.min.y], [rect.width(), rect.height()]);
    if resp.drag_started() {
        node.drag_anchor = ui.input(|i| i.pointer.press_origin()).or_else(|| resp.interact_pointer_pos()).map(norm);
    }
    if let Some(anchor) = node.drag_anchor.filter(|_| resp.dragged() || resp.drag_stopped()) {
        if let Some(pos) = resp.interact_pointer_pos() {
            if let Some(r) = Region::from_drag(anchor, norm(pos)) {
                node.set_region(Some(r));
            }
        }
    }
    if resp.drag_stopped() {
        node.drag_anchor = None;
    }
    if let Some(r) = node.region() {
        let sel = egui::Rect::from_min_max(
            egui::pos2(rect.min.x + r.x0 * rect.width(), rect.min.y + r.y0 * rect.height()),
            egui::pos2(rect.min.x + r.x1 * rect.width(), rect.min.y + r.y1 * rect.height()),
        );
        ui.painter().rect_stroke(sel, 0.0, egui::Stroke::new(2.0, Color32::from_rgb(255, 210, 90)), egui::StrokeKind::Inside);
        ui.label(RichText::new(format!("{:.0}% x {:.0}% of the screen", (r.x1 - r.x0) * 100.0, (r.y1 - r.y0) * 100.0)).weak());
    } else {
        ui.label(RichText::new("Whole screen. Drag on the preview to crop.").weak());
    }
    if ui.add_enabled(node.region().is_some(), egui::Button::new("Clear crop")).clicked() {
        node.set_region(None);
    }
}
