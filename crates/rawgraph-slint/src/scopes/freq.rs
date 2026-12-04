//! Pure mapping and text of the frequency scope (same numbers and wording as the egui
//! `freq_view`): log amplitude axis 0.1..1000 codes, x = share of Nyquist.

/// Lowest and highest amplitude of the plot, in 10-bit codes.
pub const AMP_MIN: f32 = 0.1;
pub const AMP_MAX: f32 = 1000.0;

/// Position (0 = bottom, 1 = top) of an amplitude on the log axis.
pub fn amp_to_t(amp: f32) -> f32 {
    let a = if amp.is_finite() { amp } else { 0.0 };
    ((a.max(AMP_MIN) / AMP_MIN).ln() / (AMP_MAX / AMP_MIN).ln()).clamp(0.0, 1.0)
}

/// x position (0..1 of Nyquist) of the centre of ring `i` of `bins`.
pub fn ring_x(i: usize, bins: usize) -> f32 {
    (i as f32 + 0.5) / bins.max(1) as f32
}

/// Ring under the x position `t` (0..1 of the plot width).
pub fn ring_at(t: f32, bins: usize) -> usize {
    ((t.clamp(0.0, 1.0) * bins as f32) as usize).min(bins.saturating_sub(1))
}

pub fn cycles_per_pixel(share: f32) -> f32 {
    share * 0.5
}

/// Line pairs across the long side of the picture for a share of Nyquist.
pub fn line_pairs(share: f32, width: u32, height: u32) -> f32 {
    share * 0.5 * width.max(height) as f32
}

/// Polyline of a radial spectrum in a plot of `w` x `h` pixels (y down): ring centres over
/// the share of Nyquist, amplitudes on the log axis.
pub fn curve_points(values: &[f32], w: f32, h: f32) -> Vec<(f32, f32)> {
    values.iter().enumerate().map(|(i, &v)| (ring_x(i, values.len()) * w, (1.0 - amp_to_t(v)) * h)).collect()
}

/// The polyline as SVG path commands.
pub fn curve_commands(values: &[f32], w: f32, h: f32) -> String {
    let mut s = String::new();
    for (i, (x, y)) in curve_points(values, w, h).into_iter().enumerate() {
        s.push_str(&format!("{} {x:.1} {y:.1} ", if i == 0 { "M" } else { "L" }));
    }
    s.trim_end().to_owned()
}

fn one_decimal(v: Option<f32>) -> String {
    v.map_or("–".to_owned(), |v| format!("{v:.1}"))
}

/// "Noise Y 2.1 · Cb 0.8 · Cr 0.9 codes".
pub fn noise_text(noise: [Option<f32>; 3]) -> String {
    format!("Noise Y {} · Cb {} · Cr {} codes", one_decimal(noise[0]), one_decimal(noise[1]), one_decimal(noise[2]))
}

/// "Resolution 72 % of Nyquist · measured at 2560×1707".
pub fn resolution_text(resolution: Option<f32>, width: u32, height: u32) -> String {
    let r = match resolution {
        Some(r) => format!("Resolution {:.0} % of Nyquist", r * 100.0),
        None => "Resolution –".to_owned(),
    };
    format!("{r} · measured at {width}×{height}")
}

/// Label at the right end of the x axis ("100 % · 1280 lp").
pub fn axis_end_label(width: u32, height: u32) -> String {
    if width == 0 { "100 %".to_owned() } else { format!("100 % · {:.0} lp", line_pairs(1.0, width, height)) }
}

/// Hover text on the curve.
pub fn curve_hover_text(share: f32, amp: f32, width: u32, height: u32) -> String {
    format!(
        "{:.0} % Nyquist · {:.2} c/px\n{:.0} lp · {} codes",
        share * 100.0,
        cycles_per_pixel(share),
        line_pairs(share, width, height),
        if amp < 10.0 { format!("{amp:.2}") } else { format!("{amp:.0}") }
    )
}

#[cfg(test)]
/// Position in the 2D spectrum square (0..1 each) as signed shares of Nyquist (DC centred).
pub fn spectrum_shares(tx: f32, ty: f32) -> (f32, f32) {
    ((tx.clamp(0.0, 1.0) - 0.5) * 2.0, (ty.clamp(0.0, 1.0) - 0.5) * 2.0)
}

#[cfg(test)]
pub fn spectrum_hover_text(tx: f32, ty: f32) -> String {
    let (fx, fy) = spectrum_shares(tx, ty);
    format!("fx {:+.0} %  fy {:+.0} % Nyquist", fx * 100.0, fy * 100.0)
}

/// What the hover text needs of an analysis.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct FreqHover {
    pub luma: Vec<f32>,
    pub width: u32,
    pub height: u32,
}

impl FreqHover {
    pub fn curve_text(&self, tx: f32) -> String {
        if self.luma.is_empty() {
            return String::new();
        }
        let i = ring_at(tx, self.luma.len());
        curve_hover_text(ring_x(i, self.luma.len()), self.luma[i], self.width, self.height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amplitude_axis_is_log_and_clamped() {
        assert_eq!(amp_to_t(AMP_MIN), 0.0);
        assert!((amp_to_t(AMP_MAX) - 1.0).abs() < 1e-6);
        assert_eq!((amp_to_t(0.0), amp_to_t(f32::NAN), amp_to_t(1e6)), (0.0, 0.0, 1.0));
        let (a, b, c) = (amp_to_t(1.0), amp_to_t(10.0), amp_to_t(100.0));
        assert!(((b - a) - (c - b)).abs() < 1e-5);
    }

    #[test]
    fn rings_map_to_x_and_back() {
        for i in 0..64 {
            assert_eq!(ring_at(ring_x(i, 64), 64), i);
        }
        assert_eq!((ring_at(-1.0, 64), ring_at(2.0, 64), ring_at(0.5, 0)), (0, 63, 0));
    }

    #[test]
    fn curve_polyline_coordinates() {
        // 4 rings: x at 1/8, 3/8, 5/8, 7/8 of the viewbox; 1 code = one decade above the floor.
        let pts = curve_points(&[0.1, 1.0, 10.0, 1000.0], 1000.0, 1000.0);
        let xs: Vec<f32> = pts.iter().map(|p| p.0).collect();
        assert_eq!(xs, [125.0, 375.0, 625.0, 875.0]);
        assert!((pts[0].1 - 1000.0).abs() < 1e-3, "floor at the bottom");
        assert!((pts[1].1 - 750.0).abs() < 1e-2, "{:?}", pts[1]);
        assert!((pts[2].1 - 500.0).abs() < 1e-2);
        assert!(pts[3].1.abs() < 1e-3, "1000 codes at the top");
        assert_eq!(curve_commands(&[0.1, 1000.0], 1000.0, 1000.0), "M 250.0 1000.0 L 750.0 0.0");
        assert_eq!(curve_commands(&[], 10.0, 10.0), "");
        // Non-square plot: x and y scale independently.
        assert_eq!(curve_commands(&[0.1, 1000.0], 200.0, 50.0), "M 50.0 50.0 L 150.0 0.0");
    }

    #[test]
    fn texts_match_egui() {
        assert_eq!(noise_text([Some(2.14), None, Some(0.91)]), "Noise Y 2.1 · Cb – · Cr 0.9 codes");
        assert_eq!(resolution_text(Some(0.724), 2560, 1707), "Resolution 72 % of Nyquist · measured at 2560×1707");
        assert_eq!(resolution_text(None, 8, 4), "Resolution – · measured at 8×4");
        assert_eq!(axis_end_label(2560, 1707), "100 % · 1280 lp");
        assert_eq!(axis_end_label(0, 0), "100 %");
        assert_eq!(spectrum_hover_text(0.5, 0.5), "fx +0 %  fy +0 % Nyquist");
        let h = FreqHover { luma: vec![3.0; 10], width: 2560, height: 1707 };
        // x = 0.5 lies in ring 5 of 10, whose centre is 55 % (same as egui's freq_view).
        let t = h.curve_text(0.5);
        assert!(t.contains("704 lp") && t.starts_with("55 % Nyquist"), "{t}");
        assert!(h.curve_text(0.01).contains("5 % Nyquist"), "{}", h.curve_text(0.01));
        assert_eq!(FreqHover::default().curve_text(0.5), "");
    }
}
