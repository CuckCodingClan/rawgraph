//! Virtual Webcam in the Slint app: the Controls section of a selected Virtual Webcam node (Start /
//! Stop, install the camera driver, status) and the glue to the publisher. The runtime (rendering,
//! conversion, camera, shared memory) is `rawgraph-vcam`; it renders on its own thread from a
//! snapshot of the graph that a UI timer pushes, so the UI thread never waits for a frame.
//!
//! Nothing starts by itself: only the Start button creates the camera. The camera ends on Stop,
//! project switch, node removal and app exit.

use std::sync::Arc;

use rawgraph_core::{NodeId, NodeKind};
use rawgraph_vcam::Vcam;
use slint::ComponentHandle;

use crate::{Ctx, MainWindow, VcamState};

/// Runtime state of the Virtual Webcam (never saved).
#[derive(Default)]
pub struct VcamRuntime {
    pub vcam: Vcam,
    tick: u32,
}

/// The selected node when it is a Virtual Webcam node.
fn selected_vcam(c: &Ctx) -> Option<NodeId> {
    let (g, id) = (c.app.graph()?, c.app.node?);
    g.node(id).filter(|n| n.kind == NodeKind::VirtualWebcam).map(|n| n.id)
}

/// Fills the Virtual Webcam section of the Controls panel (hidden for other nodes).
pub fn refresh_panel(ui: &MainWindow, c: &mut Ctx) {
    let state = ui.global::<VcamState>();
    let Some(id) = selected_vcam(c) else {
        state.set_shown(false);
        return;
    };
    let bypassed = c.app.graph().and_then(|g| g.node(id)).is_some_and(|n| n.is_bypassed());
    let panel = c.vcam.vcam.panel(id, bypassed);
    state.set_shown(true);
    state.set_running(panel.running);
    state.set_can_start(panel.can_start);
    state.set_install_shown(panel.install_shown);
    state.set_install_label(panel.install_label.into());
    state.set_uninstall_shown(panel.uninstall_shown);
    state.set_elevated_busy(panel.elevated_busy);
    state.set_status(panel.status.into());
    state.set_rate(panel.rate.into());
    state.set_error(panel.error.into());
}

/// Wires the callbacks and the timer that pushes the graph to the running camera. The returned
/// timer must live as long as the window.
pub fn install(ui: &MainWindow, ctx: &crate::Shared) -> slint::Timer {
    let state = ui.global::<VcamState>();
    {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        // Start only ever runs from this explicit click.
        state.on_toggle(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            if let Some(id) = selected_vcam(&c) {
                if c.vcam.vcam.owner() == Some(id) {
                    c.vcam.vcam.stop();
                } else if let Some(g) = c.app.graph().cloned() {
                    let provider: Arc<crate::provider::Provider> = c.provider.clone();
                    let selected = c.app.image;
                    c.vcam.vcam.start(id, &g, provider, selected);
                }
            }
            refresh_panel(&ui, &mut c);
        });
    }
    {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        state.on_install(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            c.vcam.vcam.install_driver();
            refresh_panel(&ui, &mut c);
        });
    }
    {
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        state.on_uninstall(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut c = ctx.borrow_mut();
            c.vcam.vcam.uninstall_driver();
            refresh_panel(&ui, &mut c);
        });
    }
    let timer = slint::Timer::default();
    let (ctx, weak) = (ctx.clone(), ui.as_weak());
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(33), move || {
        let Some(ui) = weak.upgrade() else { return };
        // A tick that lands while the context is busy (a handler running) is skipped, never a panic.
        let Ok(mut c) = ctx.try_borrow_mut() else { return };
        step(&ui, &mut c);
    });
    timer
}

/// One timer tick: the running camera gets the newest graph and frame revision; about every
/// 200 ms the section is redrawn.
fn step(ui: &MainWindow, c: &mut Ctx) {
    let c = &mut *c;
    if let Some(g) = c.app.graph() {
        c.vcam.vcam.sync(g);
        c.vcam.vcam.update(g, c.app.image, &*c.provider);
    } else if c.vcam.vcam.is_running() {
        c.vcam.vcam.stop();
    }
    c.vcam.tick = c.vcam.tick.wrapping_add(1);
    if c.vcam.tick.is_multiple_of(6) {
        refresh_panel(ui, c);
    }
}

/// Project switch / new graph: ends the camera.
pub fn stop_all(c: &mut Ctx) {
    c.vcam.vcam.stop();
}
