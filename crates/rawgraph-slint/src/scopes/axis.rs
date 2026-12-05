//! Placement of the axis labels of the scope plots (Slint-free, so it can be tested). The
//! labels live in a gutter beside / below the plot, never on the trace.

/// Highest 10-bit code.
pub const CODE_MAX: f32 = 1023.0;
/// Label height in pixels (font size of the axis labels).
pub const LABEL_PX: f32 = 9.0;
/// Width of the left gutter of waveform and parade.
#[allow(dead_code)] // documents the gutter the Slint plot reserves
pub const GUTTER_PX: f32 = 28.0;

const FULL: [i32; 9] = [0, 128, 256, 384, 512, 640, 768, 896, 1023];
const SPARSE: [i32; 5] = [0, 256, 512, 768, 1023];
/// Plot heights from which every 128 codes / every 256 codes get a label (about 14 px apart).
const FULL_MIN_H: f32 = 130.0;
const SPARSE_MIN_H: f32 = 56.0;

/// Codes that get a label on a vertical axis `height` pixels tall: every 128 when there is
/// room, every 256 when tight, only the ends when tiny.
pub fn axis_codes(height: f32) -> Vec<i32> {
    if height >= FULL_MIN_H {
        FULL.to_vec()
    } else if height >= SPARSE_MIN_H {
        SPARSE.to_vec()
    } else {
        vec![0, 1023]
    }
}

/// Top of the label of `code` on a vertical axis (code 0 at the bottom): centred on its
/// level and kept inside the axis so the end labels are not cut off.
pub fn label_y(code: i32, height: f32, font: f32) -> f32 {
    let top = (1.0 - code.clamp(0, 1023) as f32 / CODE_MAX) * height - font / 2.0;
    top.clamp(0.0, (height - font).max(0.0))
}

/// Left edge of the label of `code` on a horizontal axis `width` pixels wide: centred on its
/// position, kept inside so the first and last label do not leave the plot.
pub fn label_x(code: i32, width: f32, label_w: f32) -> f32 {
    let left = code.clamp(0, 1023) as f32 / CODE_MAX * width - label_w / 2.0;
    left.clamp(0.0, (width - label_w).max(0.0))
}

/// Text for a code tick in either display scale.
pub fn tick_text(code: i32, scale: rawgraph_scope_prep::ScaleKind) -> String {
    match scale {
        rawgraph_scope_prep::ScaleKind::TenBit => code.to_string(),
        rawgraph_scope_prep::ScaleKind::Percent => format!("{} %", (code as f32 * 100.0 / CODE_MAX).round() as i32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_thin_out_when_the_plot_is_short() {
        assert_eq!(axis_codes(300.0).len(), 9);
        assert_eq!(axis_codes(100.0), [0, 256, 512, 768, 1023]);
        assert_eq!(axis_codes(30.0), [0, 1023]);
        // Neighbouring labels never overlap at the thresholds.
        for h in [FULL_MIN_H, SPARSE_MIN_H.max(100.0), 300.0] {
            let codes = axis_codes(h);
            let ys: Vec<f32> = codes.iter().map(|&c| label_y(c, h, LABEL_PX)).collect();
            assert!(ys.windows(2).all(|w| w[0] - w[1] >= LABEL_PX), "{h}: {ys:?}");
        }
    }

    #[test]
    fn quarter_tick_labels_cover_both_scales() {
        use rawgraph_scope_prep::ScaleKind;
        let ticks = axis_codes(100.0);
        assert_eq!(ticks.iter().map(|&c| tick_text(c, ScaleKind::TenBit)).collect::<Vec<_>>(), ["0", "256", "512", "768", "1023"]);
        assert_eq!(ticks.iter().map(|&c| tick_text(c, ScaleKind::Percent)).collect::<Vec<_>>(), ["0 %", "25 %", "50 %", "75 %", "100 %"]);
    }

    #[test]
    fn vertical_labels_stay_inside_the_axis() {
        assert_eq!(label_y(1023, 200.0, 8.0), 0.0, "top label is not cut off");
        assert_eq!(label_y(0, 200.0, 8.0), 192.0, "bottom label sits above the edge");
        assert!((label_y(512, 200.0, 8.0) - 95.9).abs() < 0.2, "middle label is centred");
        assert_eq!(label_y(0, 4.0, 8.0), 0.0, "tiny axis does not go negative");
        assert_eq!(label_y(5000, 200.0, 8.0), 0.0);
    }

    #[test]
    fn horizontal_labels_stay_inside_the_plot() {
        assert_eq!(label_x(0, 200.0, 20.0), 0.0);
        assert_eq!(label_x(1023, 200.0, 20.0), 180.0);
        assert!((label_x(512, 200.0, 20.0) - 90.0).abs() < 0.5);
        assert_eq!(label_x(512, 10.0, 20.0), 0.0);
    }
}
