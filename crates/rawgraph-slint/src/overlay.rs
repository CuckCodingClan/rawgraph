//! Viewer overlay layer, pure parts: where the photo sits in the viewer (image space <-> viewer
//! points, following zoom / pan / fit) and the red mask tint. The Slint side (`ui/viewer.slint`,
//! `ui/viewer_overlay.slint`) binds the same placement formula and reports the drawn rectangle with
//! every pointer event, so a tool never has to know about zoom, pan or the fit shift.

use std::cell::Cell;

use rawgraph_core::{Graph, NodeId};
use slint::ComponentHandle;

/// The rectangle the photo is drawn in, in viewer points (the viewer's own coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl ImageRect {
    /// The placement the viewer gives the photo (`img-x` / `img-y` of `viewer.slint`): centred in the
    /// view, moved by `pan` and the vertical fit `shift`. `img`: drawn size (photo size * scale).
    #[cfg(test)]
    pub fn placed(view: [f32; 2], img: [f32; 2], pan: [f32; 2], shift: f32) -> Self {
        Self { x: (view[0] - img[0]) / 2.0 + pan[0], y: (view[1] - img[1]) / 2.0 + pan[1] + shift, w: img[0], h: img[1] }
    }

    /// Viewer point -> fractions of the photo (outside 0..1 beyond its edges). `None` for an empty photo.
    pub fn to_frac(self, p: [f32; 2]) -> Option<[f32; 2]> {
        (self.w > 0.0 && self.h > 0.0).then(|| [(p[0] - self.x) / self.w, (p[1] - self.y) / self.h])
    }

    /// Fractions of the photo -> viewer point.
    pub fn to_screen(self, f: [f32; 2]) -> [f32; 2] {
        [self.x + f[0] * self.w, self.y + f[1] * self.h]
    }

    /// A rectangle `[left, top, right, bottom]` in photo fractions -> `[x0, y0, x1, y1]` in viewer points.
    pub fn rect_to_screen(self, r: [f32; 4]) -> [f32; 4] {
        let a = self.to_screen([r[0], r[1]]);
        let b = self.to_screen([r[2], r[3]]);
        [a[0], a[1], b[0], b[1]]
    }
}

thread_local! {
    static MASK: Cell<bool> = const { Cell::new(false) };
}

/// View > Show mask overlay (UI thread only; remembered across restarts, src/ui_prefs.rs).
pub fn mask_enabled() -> bool {
    MASK.with(Cell::get)
}

/// Restores the remembered toggle at start-up (before the first frame) and shows it.
pub fn set_mask(ui: &crate::MainWindow, on: bool) {
    MASK.with(|m| m.set(on));
    ui.set_mask_on(on);
}

/// Flips the toggle and returns the new state.
pub fn toggle_mask() -> bool {
    MASK.with(|m| {
        m.set(!m.get());
        m.get()
    })
}

/// View > Show mask overlay / key M: flips the toggle, shows it in the menu and renders again (the
/// mask is a part of the frame; `Renderer::request` has the port in its key).
pub fn toggle(ui: &crate::MainWindow, c: &mut crate::Ctx) {
    let on = toggle_mask();
    ui.set_mask_on(on);
    if !on {
        ui.set_mask_overlay(slint::Image::default());
    }
    crate::request_render(c);
}

/// The mask port to tint for the selected node, when the toggle is on.
pub fn request_port(graph: &Graph, node: NodeId) -> Option<usize> {
    if mask_enabled() { mask_port(graph, node) } else { None }
}

/// Routes the viewer's M key to the toggle.
pub fn wire(ui: &crate::MainWindow, ctx: &crate::Shared) {
    let (ctx, weak) = (ctx.clone(), ui.as_weak());
    ui.on_toggle_mask(move || {
        if let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) {
            toggle(&ui, &mut c);
        }
    });
}

/// The input port of `node` that carries a mask: the first connected control input that is not a
/// direction. `None`: nothing to overlay.
pub fn mask_port(graph: &Graph, node: NodeId) -> Option<usize> {
    let n = graph.node(node)?;
    n.exposed_inputs().iter().enumerate().find_map(|(i, input)| {
        let input = input.as_ref()?;
        let port = n.builtin_input_len() + i;
        (input.parameter != "direction" && graph.input_of(node, port).is_some()).then_some(port)
    })
}

/// Red where the mask is above 0, stronger where it is higher (rubylith): unmultiplied RGBA8.
pub fn mask_rgba(mask: &[f32]) -> Vec<u8> {
    let mut rgba8 = Vec::with_capacity(mask.len() * 4);
    for v in mask {
        let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        let alpha = if v > 0.002 { (40.0 + 110.0 * v).round() as u8 } else { 0 };
        rgba8.extend_from_slice(&[255, 36, 36, alpha]);
    }
    rgba8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::zoom_pan;
    use rawgraph_core::{NodeKind, PortType};

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn a_fitted_photo_is_centred_and_the_mapping_round_trips() {
        let r = ImageRect::placed([800.0, 600.0], [400.0, 200.0], [0.0, 0.0], 0.0);
        assert_eq!((r.x, r.y), (200.0, 200.0));
        assert_eq!(r.to_frac([200.0, 200.0]), Some([0.0, 0.0]));
        assert_eq!(r.to_frac([600.0, 400.0]), Some([1.0, 1.0]));
        assert_eq!(r.to_frac([400.0, 300.0]), Some([0.5, 0.5]));
        let p = r.to_screen([0.25, 0.75]);
        let f = r.to_frac(p).unwrap();
        assert!(close(f[0], 0.25) && close(f[1], 0.75));
        assert_eq!(r.rect_to_screen([0.0, 0.0, 1.0, 1.0]), [200.0, 200.0, 600.0, 400.0]);
        assert_eq!(r.rect_to_screen([0.5, 0.5, 1.0, 1.0]), [400.0, 300.0, 600.0, 400.0]);
        assert_eq!(ImageRect { x: 0.0, y: 0.0, w: 0.0, h: 10.0 }.to_frac([1.0, 1.0]), None);
    }

    #[test]
    fn pan_and_fit_shift_move_the_photo() {
        let r = ImageRect::placed([800.0, 600.0], [400.0, 200.0], [30.0, -10.0], 8.0);
        assert_eq!((r.x, r.y), (230.0, 198.0));
        // The photo's centre sits at the view centre + pan + shift.
        let c = r.to_screen([0.5, 0.5]);
        assert_eq!(c, [430.0, 298.0]);
    }

    #[test]
    fn zooming_at_the_cursor_keeps_the_photo_point_under_it() {
        // The viewer zooms with `zoom_pan`; the mapping must give the same photo point afterwards.
        let (view, photo) = ([800.0f32, 600.0], [1000.0f32, 500.0]);
        let (old, new) = (0.5f32, 1.75f32);
        let pan = [12.0f32, -7.0];
        let cursor = [90.0f32, -40.0]; // from the view centre
        let before = ImageRect::placed(view, [photo[0] * old, photo[1] * old], pan, 0.0);
        let at = [view[0] / 2.0 + cursor[0], view[1] / 2.0 + cursor[1]];
        let want = before.to_frac(at).unwrap();
        let pan2 = [zoom_pan(pan[0], cursor[0], old, new), zoom_pan(pan[1], cursor[1], old, new)];
        let after = ImageRect::placed(view, [photo[0] * new, photo[1] * new], pan2, 0.0);
        let got = after.to_frac(at).unwrap();
        assert!(close(want[0], got[0]) && close(want[1], got[1]), "{want:?} vs {got:?}");
    }

    #[test]
    fn handles_follow_the_photo_when_the_view_resizes() {
        // A crop edge at 25 % stays at 25 % of the drawn photo whatever the zoom.
        for scale in [0.2f32, 0.5, 1.0, 4.0] {
            let r = ImageRect::placed([800.0, 600.0], [1000.0 * scale, 500.0 * scale], [0.0, 0.0], 0.0);
            let s = r.rect_to_screen([0.25, 0.25, 0.75, 0.75]);
            assert!(close((s[0] - r.x) / r.w, 0.25) && close((s[3] - r.y) / r.h, 0.75));
        }
    }

    #[test]
    fn the_mask_tint_is_red_and_scales_with_the_mask() {
        let px = mask_rgba(&[0.0, 1.0, 0.5, f32::NAN, 2.0, -1.0, 0.001]);
        let alpha: Vec<u8> = px.chunks(4).map(|p| p[3]).collect();
        assert_eq!(alpha, vec![0, 150, 95, 0, 150, 0, 0]);
        assert_eq!(&px[0..3], &[255, 36, 36]);
        assert_eq!(px.len(), 7 * 4);
    }

    #[test]
    fn the_mask_port_is_the_connected_control_input() {
        let mut g = Graph::new();
        let e = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let m = g.add_node(NodeKind::Generator, [0.0, 0.0]);
        assert_eq!(mask_port(&g, e), None, "nothing exposed");
        let port = g.expose_parameter(e, "ev", PortType::Images).unwrap();
        assert_eq!(mask_port(&g, e), None, "exposed but not connected");
        g.connect(m, e, port).unwrap();
        assert_eq!(mask_port(&g, e), Some(port));
        assert_eq!(mask_port(&g, m), None, "the mask node itself has no mask input");
        assert_eq!(mask_port(&g, NodeId(9999)), None);
    }

    #[test]
    fn the_toggle_flips() {
        let start = mask_enabled();
        assert_eq!(toggle_mask(), !start);
        assert_eq!(mask_enabled(), !start);
        assert_eq!(toggle_mask(), start);
    }
}
