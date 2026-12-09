//! Viewer navigation maths (pure; the Slint `ViewerLogic` global forwards to these).
//!
//! Units: `scale` is logical px per photo pixel; `dpr` is the window scale factor, so
//! `scale * dpr` is physical px per photo pixel and 100 % is `scale * dpr == 1`.
//! Pan is the offset of the photo centre from the viewport centre, in logical px.
//!
//! Also the viewer bar state: Pin viewer (`Pin`, kept in `App::pin`), the display exposure (preview and
//! scopes only, `render::set_display_exposure`) and the badges (Preview / Rendering… pill, centred notice).

use rawgraph_core::{ImageId, NodeId};
use slint::ComponentHandle;

/// Physical long-edge coverage of the drawn image.
pub fn detail_coverage(shown: f32, scale: f32, dpr: f32) -> f32 {
    (shown * scale * dpr).max(0.0)
}

/// Pick powers of two of the proxy limit, capped by native and GPU limits.
pub fn detail_step(proxy: u32, shown: u32, wanted: f32, full: u32, limit: u32) -> Option<u32> {
    let cap = full.min(limit);
    if shown == 0 || !wanted.is_finite() || wanted <= shown as f32 * 1.1 || cap <= shown { return None; }
    let mut size = proxy.max(1).min(cap);
    while (size as f32) < wanted && size < cap {
        size = size.saturating_mul(2).min(cap);
    }
    Some(size)
}

/// Highest magnification: 8 physical pixels per photo pixel.
pub const MAX_PHYSICAL: f32 = 8.0;

/// Keep the photo from leaving the viewport: when it is larger than the view its edge may
/// reach the view edge but not pass it; when smaller it stays centred.
///
/// `shift` is the extra offset the photo is drawn with (the fit-shift below the toolbar): the
/// photo's centre sits at `pan + shift`, so the limits move by `-shift`. A photo smaller than
/// the view stays at pan 0 (its shift is applied by the drawing).
pub fn clamp_pan(pan: f32, view: f32, img: f32, shift: f32) -> f32 {
    let limit = ((img - view) / 2.0).max(0.0);
    if limit <= 0.0 {
        return 0.0;
    }
    pan.clamp(-limit - shift, limit - shift)
}

/// Wheel distance (px) that makes one navigation step.
pub const NAV_STEP_PX: f32 = 30.0;

/// Wheel navigation: accumulates the dominant axis of a scroll,
/// resets on a direction change, and steps once `NAV_STEP_PX` is reached. Scrolling down
/// (negative) goes to the next photo (+1), up to the previous (-1).
/// Returns the new accumulator and the step (0 for none).
pub fn accumulate_navigation(accum: f32, dx: f32, dy: f32) -> (f32, i32) {
    let delta = if dx.abs() > dy.abs() { dx } else { dy };
    let mut accum = accum;
    if accum.signum() != delta.signum() && delta != 0.0 {
        accum = 0.0;
    }
    accum += delta;
    if accum.abs() >= NAV_STEP_PX {
        (0.0, if accum < 0.0 { 1 } else { -1 })
    } else {
        (accum, 0)
    }
}

/// Row to select after stepping `step` rows from `current` in a list of `len` (clamped to the
/// ends; with no current row the first is selected). `None` when there is nothing to select.
pub fn step_index(current: Option<usize>, step: i32, len: usize) -> Option<usize> {
    if len == 0 || step == 0 {
        return None;
    }
    let from = current.map_or(if step > 0 { -1 } else { len as i64 }, |c| c as i64);
    Some((from + i64::from(step)).clamp(0, len as i64 - 1) as usize)
}

/// New pan after the scale changes `old` -> `new` so the photo point under `cursor`
/// (measured from the viewport centre) stays under it.
pub fn zoom_pan(pan: f32, cursor: f32, old: f32, new: f32) -> f32 {
    if old <= 0.0 {
        return pan;
    }
    cursor - (cursor - pan) * (new / old)
}

/// Lower bound is Fit; allow at least 4× Fit even for small photos.
pub fn clamp_scale(scale: f32, fit: f32, dpr: f32) -> f32 {
    let max = (MAX_PHYSICAL / dpr.max(0.01)).max(fit * 4.0);
    scale.clamp(fit, max)
}

/// Smooth wheel factor: Slint reports a wheel notch as 60 logical px, which is about 1.22x;
/// touchpads send small deltas and get proportionally small steps.
pub fn wheel_factor(delta: f32) -> f32 {
    (delta / 300.0).clamp(-1.0, 1.0).exp()
}

// ---- Pin viewer ----

/// What the viewer (or the Current pane of Compare) keeps while the selection changes. Each dimension
/// that is `None` follows the selection; Pin viewer pins both, Compare can pin them one by one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pin {
    pub node: Option<NodeId>,
    pub image: Option<ImageId>,
}

impl Pin {
    pub fn is_pinned(&self) -> bool {
        self.node.is_some() || self.image.is_some()
    }

    /// Pin viewer / Unpin: pins the selected node and image, or follows the selection again. Nothing to pin
    /// without a selected node.
    pub fn toggle(self, node: Option<NodeId>, image: Option<ImageId>) -> Pin {
        if self.is_pinned() || node.is_none() {
            Pin::default()
        } else {
            Pin { node, image }
        }
    }

    /// Compare "Pin image": pins the selected image or follows it again.
    pub fn toggle_image(self, image: Option<ImageId>) -> Pin {
        Pin { image: if self.image.is_some() { None } else { image }, ..self }
    }

    /// Compare "Pin node".
    pub fn toggle_node(self, node: Option<NodeId>) -> Pin {
        Pin { node: if self.node.is_some() { None } else { node }, ..self }
    }

    /// The node and image shown for the selected `node` / `image`. A pinned node that no longer exists
    /// (`exists` false) is followed by the selection again.
    pub fn target(self, node: NodeId, image: ImageId, exists: impl Fn(NodeId) -> bool) -> (NodeId, ImageId) {
        (self.node.filter(|n| exists(*n)).unwrap_or(node), self.image.unwrap_or(image))
    }
}

thread_local! {
    /// The App's pin as the renderer sees it (`publish` after every change of `App::pin`).
    static PIN: std::cell::Cell<Pin> = const { std::cell::Cell::new(Pin { node: None, image: None }) };
}

/// Makes `pin` the one the renderer follows (UI thread).
pub fn publish(pin: Pin) {
    PIN.with(|p| p.set(pin));
}

pub fn pin() -> Pin {
    PIN.with(std::cell::Cell::get)
}

/// The viewed node and image when the viewer is pinned to something other than the selection.
pub fn pinned_target(graph: &rawgraph_core::Graph, node: NodeId, image: ImageId) -> Option<(NodeId, ImageId)> {
    let p = pin();
    let target = p.target(node, image, |n| graph.node(n).is_some());
    (p.is_pinned() && target != (node, image)).then_some(target)
}

/// The node and image the viewer shows for the App's selection (pin applied).
pub fn viewed(app: &crate::app::App) -> Option<(NodeId, ImageId)> {
    let (node, image) = (app.node?, app.image?);
    let g = app.graph()?;
    Some(app.pin.target(node, image, |n| g.node(n).is_some()))
}

// ---- Display exposure ----

/// Range of the viewer's display exposure (EV); preview and scopes only, never exports.
pub const EXPOSURE_RANGE: f32 = 6.0;

/// Clamps a display exposure to -6..+6 EV (anything not finite is 0).
pub fn clamp_exposure(ev: f32) -> f32 {
    if ev.is_finite() { ev.clamp(-EXPOSURE_RANGE, EXPOSURE_RANGE) } else { 0.0 }
}

/// Exposure for a position `frac` (0..1) along the slider track, in steps of 0.1 EV; the middle snaps to 0.
pub fn exposure_from_track(frac: f32) -> f32 {
    let ev = clamp_exposure((frac.clamp(0.0, 1.0) * 2.0 - 1.0) * EXPOSURE_RANGE);
    let stepped = (ev * 10.0).round() / 10.0;
    if stepped.abs() < 0.15 { 0.0 } else { stepped }
}

/// "+1.3 EV", "0 EV".
pub fn exposure_label(ev: f32) -> String {
    let ev = clamp_exposure(ev);
    if ev.abs() < 0.05 { "0 EV".to_owned() } else { format!("{ev:+.1} EV") }
}

// ---- Badges ----

pub const BADGE_PREVIEW: &str = "Preview";
pub const BADGE_RENDERING: &str = "Rendering\u{2026}";

/// A render of another picture started: progress pill on, any notice off.
pub fn new_target(ui: &crate::MainWindow) {
    let s = ui.global::<crate::ViewerState>();
    s.set_badge(BADGE_RENDERING.into());
    s.set_notice(slint::SharedString::default());
}

/// The fast preview stage of the wanted picture is shown.
pub fn preview_shown(ui: &crate::MainWindow) {
    ui.global::<crate::ViewerState>().set_badge(BADGE_PREVIEW.into());
}

/// The full picture is shown (or the viewer was cleared): no pill, no notice.
pub fn frame_shown(ui: &crate::MainWindow) {
    let s = ui.global::<crate::ViewerState>();
    s.set_badge(slint::SharedString::default());
    s.set_notice(slint::SharedString::default());
}

/// A centred notice instead of the picture: an error (red) or an image left out of the node's collection.
pub fn show_notice(ui: &crate::MainWindow, text: &str, error: bool) {
    let s = ui.global::<crate::ViewerState>();
    s.set_badge(slint::SharedString::default());
    s.set_notice(text.into());
    s.set_notice_error(error);
}

/// Pushes the pin state to the viewer bar (and the Current pane's pins of Compare).
pub fn push(ui: &crate::MainWindow, app: &crate::app::App) {
    let s = ui.global::<crate::ViewerState>();
    s.set_bar(true);
    s.set_pinned(app.pin.is_pinned());
    s.set_can_pin(app.pin.is_pinned() || app.node.is_some());
    s.set_cur_pin_image(app.pin.image.is_some());
    s.set_cur_pin_node(app.pin.node.is_some());
}

/// Sets the App's pin, tells the renderer and renders the new view.
pub fn set_pin(ui: &crate::MainWindow, c: &mut crate::Ctx, pin: Pin) {
    if c.app.pin == pin {
        return;
    }
    c.app.pin = pin;
    publish(pin);
    push(ui, &c.app);
    crate::request_render(c);
    crate::source_controls::refresh(ui, &c.app);
    crate::handles::refresh(ui, &c.app);
}

/// Pin button, display exposure slider and Compare pins (called from `handles::wire`, which has the context).
pub fn wire_state(ui: &crate::MainWindow, ctx: &crate::Shared) {
    let s = ui.global::<crate::ViewerState>();
    s.set_bar(true);
    s.on_toggle_pin({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move || {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            let pin = c.app.pin.toggle(c.app.node, c.app.image);
            set_pin(&ui, &mut c, pin);
        }
    });
    s.on_exposure_changed({
        let weak = ui.as_weak();
        move |ev| {
            let ev = clamp_exposure(ev);
            if let Some(ui) = weak.upgrade() {
                ui.global::<crate::ViewerState>().set_exposure_text(exposure_label(ev).into());
            }
            crate::render::set_display_exposure(ev);
        }
    });
    s.set_exposure_text(exposure_label(0.0).into());
    s.on_compare_pin({
        let (ctx, weak) = (ctx.clone(), ui.as_weak());
        move |pane, what| {
            let (Some(ui), Ok(mut c)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
            if pane == 0 {
                crate::compare::toggle_reference_pin(&ui, &c, what == 1);
            } else {
                let pin = if what == 1 { c.app.pin.toggle_node(c.app.node) } else { c.app.pin.toggle_image(c.app.image) };
                set_pin(&ui, &mut c, pin);
            }
        }
    });
}

/// Hooks the pure maths into the Slint `ViewerLogic` global and keeps its display scale current.
pub fn wire(ui: &crate::MainWindow) {
    Box::leak(Box::new(wire_logic(ui)));
}

/// Same for any window that holds a `Viewer` (the detached viewer has its own `ViewerLogic`). The returned timer
/// follows the display scale of the window; drop it with the window.
pub fn wire_logic<C: slint::ComponentHandle + 'static>(ui: &C) -> slint::Timer
where
    for<'a> crate::ViewerLogic<'a>: slint::Global<'a, C>,
{
    let logic = ui.global::<crate::ViewerLogic>();
    logic.set_dpr(ui.window().scale_factor());
    logic.on_clamp_pan(clamp_pan);
    logic.on_zoom_pan(zoom_pan);
    logic.on_clamp_scale(clamp_scale);
    logic.on_wheel_scale(wheel_scale);
    logic.on_nav_accum(|a, dx, dy| accumulate_navigation(a, dx, dy).0);
    logic.on_nav_step(|a, dx, dy| accumulate_navigation(a, dx, dy).1);
    logic.on_readout(|fitted, scale, dpr, fit, percent| readout(fitted, scale, dpr, fit, percent).into());
    // The window can move to another display; follow its scale factor.
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(1000), move || {
        if let Some(ui) = weak.upgrade() {
            let f = ui.window().scale_factor();
            let logic = ui.global::<crate::ViewerLogic>();
            if (logic.get_dpr() - f).abs() > 1e-3 {
                logic.set_dpr(f);
            }
        }
    });
    timer
}

/// Scale after a wheel event (positive delta zooms in).
pub fn wheel_scale(scale: f32, delta: f32, fit: f32, dpr: f32) -> f32 {
    clamp_scale(scale * wheel_factor(delta), fit, dpr)
}

/// Readout in physical pixels (%) or multiples of Fit (×).
pub fn readout(fitted: bool, scale: f32, dpr: f32, fit: f32, percent: bool) -> String {
    if !percent {
        if fitted { return "Fit".to_owned(); }
        let zoom = scale / fit.max(f32::MIN_POSITIVE);
        return if (zoom - zoom.round()).abs() < 0.005 {
            format!("{zoom:.0}×")
        } else {
            format!("{zoom:.1}×")
        };
    }
    let pct = (scale * dpr * 100.0).round() as i32;
    if fitted { format!("Fit · {pct}%") } else { format!("{pct}%") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_demand_steps_and_threshold() {
        assert_eq!(detail_coverage(2500.0, 0.8, 2.0), 4000.0);
        assert_eq!(detail_step(2560, 2560, 5000.0, 6000, 8192), Some(5120));
        assert_eq!(detail_step(2560, 2560, 7000.0, 6000, 8192), Some(6000));
        assert_eq!(detail_step(2560, 2000, 2200.0, 6000, 8192), None);
        assert_eq!(detail_step(2560, 6000, 9000.0, 6000, 8192), None);
    }

    #[test]
    fn pan_is_zero_when_photo_fits() {
        assert_eq!(clamp_pan(50.0, 800.0, 600.0, 0.0), 0.0);
        assert_eq!(clamp_pan(50.0, 800.0, 600.0, 10.0), 0.0);
    }

    #[test]
    fn pan_stops_at_the_edges() {
        assert_eq!(clamp_pan(1000.0, 800.0, 1200.0, 0.0), 200.0);
        assert_eq!(clamp_pan(-1000.0, 800.0, 1200.0, 0.0), -200.0);
        assert_eq!(clamp_pan(30.0, 800.0, 1200.0, 0.0), 30.0);
    }

    #[test]
    fn pan_limits_follow_the_fit_shift() {
        // Drawn centre = pan + shift must stay within +-200.
        assert_eq!(clamp_pan(1000.0, 800.0, 1200.0, 10.0), 190.0);
        assert_eq!(clamp_pan(-1000.0, 800.0, 1200.0, 10.0), -210.0);
    }

    #[test]
    fn navigation_steps_every_thirty_px() {
        assert_eq!(accumulate_navigation(0.0, 0.0, -20.0), (-20.0, 0));
        assert_eq!(accumulate_navigation(-20.0, 0.0, -10.0), (0.0, 1));
        assert_eq!(accumulate_navigation(0.0, 0.0, -60.0), (0.0, 1), "a wheel notch steps once");
        assert_eq!(accumulate_navigation(0.0, 0.0, 45.0), (0.0, -1), "scroll up is previous");
    }

    #[test]
    fn navigation_resets_on_direction_change() {
        // -20 accumulated, then up by 20: reset, so 20 (no step) rather than 0.
        assert_eq!(accumulate_navigation(-20.0, 0.0, 20.0), (20.0, 0));
        // A zero delta keeps the accumulator.
        assert_eq!(accumulate_navigation(-20.0, 0.0, 0.0), (-20.0, 0));
    }

    #[test]
    fn navigation_uses_the_dominant_axis() {
        assert_eq!(accumulate_navigation(0.0, -40.0, 5.0), (0.0, 1));
        assert_eq!(accumulate_navigation(0.0, 10.0, -12.0), (-12.0, 0));
        assert_eq!(accumulate_navigation(0.0, 35.0, -34.0), (0.0, -1));
    }

    #[test]
    fn step_index_clamps_to_the_list() {
        assert_eq!(step_index(Some(3), 1, 10), Some(4));
        assert_eq!(step_index(Some(3), -1, 10), Some(2));
        assert_eq!(step_index(Some(9), 1, 10), Some(9));
        assert_eq!(step_index(Some(0), -1, 10), Some(0));
        assert_eq!(step_index(None, 1, 10), Some(0));
        assert_eq!(step_index(None, -1, 10), Some(9));
        assert_eq!(step_index(Some(0), 1, 0), None);
        assert_eq!(step_index(Some(0), 0, 5), None);
    }

    #[test]
    fn zoom_keeps_the_point_under_the_cursor() {
        // Photo point under the cursor before: (cursor - pan) / old.
        let (pan, cursor, old, new) = (12.0, 100.0, 0.5, 1.5);
        let p = zoom_pan(pan, cursor, old, new);
        assert!(((cursor - pan) / old - (cursor - p) / new).abs() < 1e-4);
        // Zooming at the centre of a centred photo leaves it centred.
        assert_eq!(zoom_pan(0.0, 0.0, 1.0, 3.0), 0.0);
    }

    #[test]
    fn scale_is_bounded_by_fit_and_eight_physical_pixels() {
        assert_eq!(clamp_scale(0.01, 0.2, 1.0), 0.2);
        assert_eq!(clamp_scale(100.0, 0.2, 1.0), 8.0);
        assert_eq!(clamp_scale(100.0, 0.2, 2.0), 4.0);
        assert_eq!(clamp_scale(100.0, 9.0, 1.0), 36.0, "small photos still reach 4× Fit");
    }

    #[test]
    fn wheel_zooms_in_and_out_symmetrically() {
        let up = wheel_scale(1.0, 120.0, 0.1, 1.0);
        assert!(up > 1.0 && up < 1.5);
        let back = wheel_scale(up, -120.0, 0.1, 1.0);
        assert!((back - 1.0).abs() < 1e-4);
        assert_eq!(wheel_scale(0.1, -500.0, 0.1, 1.0), 0.1, "never below Fit");
    }

    #[test]
    fn pin_viewer_pins_both_and_unpins_to_follow_the_selection() {
        let (a, b) = (NodeId(1), NodeId(2));
        let (x, y) = (ImageId(10), ImageId(11));
        let exists = |_: NodeId| true;
        let none = Pin::default();
        assert!(!none.is_pinned());
        assert_eq!(none.target(a, x, exists), (a, x), "following the selection");
        assert_eq!(none.toggle(None, Some(x)), none, "nothing to pin without a node");
        let pinned = none.toggle(Some(a), Some(x));
        assert_eq!(pinned, Pin { node: Some(a), image: Some(x) });
        assert_eq!(pinned.target(b, y, exists), (a, x), "selection changes, the viewer stays");
        assert_eq!(pinned.target(b, y, |n| n != a), (b, x), "a deleted pinned node follows the selection");
        assert_eq!(pinned.toggle(Some(b), Some(y)), none, "Unpin");
    }

    #[test]
    fn compare_pins_are_independent_per_dimension() {
        let (a, b) = (NodeId(1), NodeId(2));
        let (x, y) = (ImageId(10), ImageId(11));
        let p = Pin::default().toggle_image(Some(x));
        assert_eq!(p.target(b, y, |_| true), (b, x), "image pinned, node follows");
        let p = p.toggle_node(Some(a));
        assert_eq!(p.target(b, y, |_| true), (a, x));
        let p = p.toggle_image(Some(y));
        assert_eq!(p.target(b, y, |_| true), (a, y), "image unpinned, node stays");
        assert_eq!(Pin::default().toggle_image(None), Pin::default(), "no selection pins nothing");
    }

    #[test]
    fn display_exposure_is_clamped_stepped_and_labelled() {
        assert_eq!(clamp_exposure(9.0), 6.0);
        assert_eq!(clamp_exposure(-9.0), -6.0);
        assert_eq!(clamp_exposure(f32::NAN), 0.0);
        assert_eq!(clamp_exposure(1.25), 1.25);
        assert_eq!(exposure_from_track(0.0), -6.0);
        assert_eq!(exposure_from_track(1.0), 6.0);
        assert_eq!(exposure_from_track(0.505), 0.0, "the middle snaps to 0");
        assert!((exposure_from_track(0.75) - 3.0).abs() < 1e-4);
        assert!((exposure_from_track(2.0) - 6.0).abs() < 1e-6, "beyond the track stays at the end");
        assert_eq!(exposure_label(0.0), "0 EV");
        assert_eq!(exposure_label(1.26), "+1.3 EV");
        assert_eq!(exposure_label(-2.0), "-2.0 EV");
        assert_eq!(exposure_label(40.0), "+6.0 EV");
    }

    #[test]
    fn readout_text() {
        assert_eq!(readout(true, 0.23, 1.0, 0.23, true), "Fit · 23%");
        assert_eq!(readout(false, 0.5, 2.0, 0.23, true), "100%");
        assert_eq!(readout(false, 1.0, 1.5, 0.23, true), "150%");
        assert_eq!(readout(true, 0.23, 1.0, 0.23, false), "Fit");
        assert_eq!(readout(false, 0.4, 1.0, 0.2, false), "2×");
        assert_eq!(readout(false, 0.54, 1.0, 0.2, false), "2.7×");
        assert_eq!(readout(false, 0.4006, 1.0, 0.2, false), "2×");
    }
}
