//! Viewer navigation maths (pure; the Slint `ViewerLogic` global forwards to these).
//!
//! Units: `scale` is logical px per photo pixel; `dpr` is the window scale factor, so
//! `scale * dpr` is physical px per photo pixel and 100 % is `scale * dpr == 1`.
//! Pan is the offset of the photo centre from the viewport centre, in logical px.

/// Highest magnification: 8 physical pixels per photo pixel.
pub const MAX_PHYSICAL: f32 = 8.0;

/// Keep the photo from leaving the viewport: when it is larger than the view its edge may
/// reach the view edge but not pass it; when smaller it stays centred.
pub fn clamp_pan(pan: f32, view: f32, img: f32) -> f32 {
    let limit = ((img - view) / 2.0).max(0.0);
    pan.clamp(-limit, limit)
}

/// New pan after the scale changes `old` -> `new` so the photo point under `cursor`
/// (measured from the viewport centre) stays under it.
pub fn zoom_pan(pan: f32, cursor: f32, old: f32, new: f32) -> f32 {
    if old <= 0.0 {
        return pan;
    }
    cursor - (cursor - pan) * (new / old)
}

/// Lower bound is Fit, upper bound 800 % of the physical pixels (never below Fit).
pub fn clamp_scale(scale: f32, fit: f32, dpr: f32) -> f32 {
    let max = (MAX_PHYSICAL / dpr.max(0.01)).max(fit);
    scale.clamp(fit, max)
}

/// Smooth wheel factor: Slint reports a wheel notch as 60 logical px, which is about 1.22x;
/// touchpads send small deltas and get proportionally small steps.
pub fn wheel_factor(delta: f32) -> f32 {
    (delta / 300.0).clamp(-1.0, 1.0).exp()
}

/// Hooks the pure maths into the Slint `ViewerLogic` global and keeps its display scale current.
pub fn wire(ui: &crate::MainWindow) {
    use slint::ComponentHandle;
    let logic = ui.global::<crate::ViewerLogic>();
    logic.set_dpr(ui.window().scale_factor());
    logic.on_clamp_pan(clamp_pan);
    logic.on_zoom_pan(zoom_pan);
    logic.on_clamp_scale(clamp_scale);
    logic.on_wheel_scale(wheel_scale);
    logic.on_readout(|fitted, scale, dpr| readout(fitted, scale, dpr).into());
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
    Box::leak(Box::new(timer));
}

/// Scale after a wheel event (positive delta zooms in).
pub fn wheel_scale(scale: f32, delta: f32, fit: f32, dpr: f32) -> f32 {
    clamp_scale(scale * wheel_factor(delta), fit, dpr)
}

/// Readout: "Fit · 23 %" while fitted, otherwise "100 %".
pub fn readout(fitted: bool, scale: f32, dpr: f32) -> String {
    let pct = (scale * dpr * 100.0).round() as i32;
    if fitted {
        format!("Fit · {pct} %")
    } else {
        format!("{pct} %")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pan_is_zero_when_photo_fits() {
        assert_eq!(clamp_pan(50.0, 800.0, 600.0), 0.0);
    }

    #[test]
    fn pan_stops_at_the_edges() {
        assert_eq!(clamp_pan(1000.0, 800.0, 1200.0), 200.0);
        assert_eq!(clamp_pan(-1000.0, 800.0, 1200.0), -200.0);
        assert_eq!(clamp_pan(30.0, 800.0, 1200.0), 30.0);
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
        assert_eq!(clamp_scale(1.0, 9.0, 1.0), 9.0, "a tiny photo fitted above the cap stays at Fit");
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
    fn readout_text() {
        assert_eq!(readout(true, 0.23, 1.0), "Fit · 23 %");
        assert_eq!(readout(false, 0.5, 2.0), "100 %");
        assert_eq!(readout(false, 1.0, 1.5), "150 %");
    }
}
