//! egui inspector section of the Virtual Webcam node. The runtime (render thread, conversion,
//! camera, shared memory) lives in `rawgraph-vcam`; nothing starts before the user presses Start.

use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Color32, RichText};
use rawgraph_core::{NodeId, NodeKind};

use crate::session::Session;

/// Once per frame: ends the camera of a removed node and feeds the running one the newest graph
/// and picture revision. Keeps the UI ticking while the camera runs so live frames flow.
pub fn step(session: &mut Session, ctx: &egui::Context) {
    session.vcam.sync(&session.project.graph);
    if session.vcam.is_running() {
        session.vcam.update(&session.project.graph, session.selected, &*session.provider);
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

/// Inspector section of a Virtual Webcam node (the Fit / Mirror rows follow below it).
pub fn section(ui: &mut egui::Ui, session: &mut Session, id: NodeId) {
    let bypassed = session.project.graph.node(id).is_some_and(|n| n.is_bypassed());
    ui.add_space(4.0);
    ui.label(RichText::new("Publishes this node's picture as the camera \"RawGraph\" (Windows 11, up to 1920 x 1080) once you press Start. Nothing is sent or saved.").weak());
    ui.add_space(4.0);
    let panel = session.vcam.panel(id, bypassed);
    if panel.install_shown
        && ui
            .add_enabled(!panel.elevated_busy, egui::Button::new(panel.install_label.as_str()))
            .on_hover_text("Copies the camera driver to Program Files and registers it; Windows asks you to confirm")
            .clicked()
    {
        session.vcam.install_driver();
    }
    let label = if panel.running { "Stop" } else { "Start" };
    if ui.add_enabled(panel.running || panel.can_start, egui::Button::new(label)).clicked() {
        if panel.running {
            session.vcam.stop();
        } else if session.project.graph.node(id).is_some_and(|n| n.kind == NodeKind::VirtualWebcam) {
            let graph = session.project.graph.clone();
            let provider: Arc<crate::provider::FileProvider> = session.provider.clone();
            session.vcam.start(id, &graph, provider, session.selected);
        }
    }
    if panel.uninstall_shown
        && ui.add_enabled(!panel.elevated_busy, egui::Button::new("Uninstall camera driver")).on_hover_text("Unregisters the camera and removes its copy from Program Files; Windows asks you to confirm").clicked()
    {
        session.vcam.uninstall_driver();
    }
    ui.label(panel.status);
    if !panel.rate.is_empty() {
        ui.label(RichText::new(panel.rate).small().weak());
    }
    if !panel.error.is_empty() {
        ui.label(RichText::new(panel.error).color(Color32::from_rgb(255, 120, 110)));
    }
    ui.ctx().request_repaint_after(Duration::from_millis(500));
    ui.add_space(6.0);
}
