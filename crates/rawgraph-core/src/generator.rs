//! CPU primitives for synthetic images (scene-linear ACEScg values, or display code values for
//! the charts). Used by the input-sized Generator graph node.

use crate::image::ImageBuf;

/// Each midpoint is relative to the segment starting at this stop; the last is unused.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ColorStop { pub position: f32, pub color: [f32; 3], pub midpoint: f32 }
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OpacityStop { pub position: f32, pub opacity: f32, pub midpoint: f32 }
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GradientRamp { pub colors: Vec<ColorStop>, pub opacities: Vec<OpacityStop> }
impl Default for GradientRamp {
    fn default() -> Self { Self { colors: vec![ColorStop { position: 0.0, color: [0.0; 3], midpoint: 0.5 }, ColorStop { position: 1.0, color: [1.0; 3], midpoint: 0.5 }], opacities: vec![OpacityStop { position: 0.0, opacity: 1.0, midpoint: 0.5 }, OpacityStop { position: 1.0, opacity: 1.0, midpoint: 0.5 }] } }
}
impl GradientRamp {
    /// Stop positions must be strictly increasing in [0,1]; endpoints extend outward.
    pub fn validate(&self) -> Result<(), &'static str> {
        fn positions(v: &[(f32, f32)]) -> bool { (2..=256).contains(&v.len()) && v.iter().all(|&(p,m)| p.is_finite() && (0.0..=1.0).contains(&p) && m.is_finite() && (0.01..=0.99).contains(&m)) && v.windows(2).all(|w| w[0].0 < w[1].0) }
        if !positions(&self.colors.iter().map(|s| (s.position,s.midpoint)).collect::<Vec<_>>()) || !positions(&self.opacities.iter().map(|s| (s.position,s.midpoint)).collect::<Vec<_>>()) || self.colors.iter().any(|s| s.color.iter().any(|v| !v.is_finite())) || self.opacities.iter().any(|s| !s.opacity.is_finite() || !(0.0..=1.0).contains(&s.opacity)) { return Err("invalid gradient ramp"); } Ok(())
    }
    /// Sample a validated ramp in scene-linear color and straight alpha.
    pub fn sample(&self, t: f32, smooth: f32) -> [f32; 4] {
        fn interp<const N: usize>(t: f32, stops: impl Iterator<Item=(f32,[f32;N],f32)>, smooth: f32) -> [f32;N] {
            let mut it = stops; let mut a = it.next().expect("validated ramp");
            if t <= a.0 { return a.1; }
            for b in it { if t <= b.0 { let f = segment((t-a.0)/(b.0-a.0), a.2, smooth); return std::array::from_fn(|i| a.1[i]*(1.0-f)+b.1[i]*f); } a=b; } a.1
        }
        let c = interp(t, self.colors.iter().map(|s| (s.position,s.color,s.midpoint)), smooth);
        let a = interp(t, self.opacities.iter().map(|s| (s.position,[s.opacity],s.midpoint)), smooth)[0]; [c[0],c[1],c[2],a]
    }
}

/// Allocation limit: at most 64 MiB of RGBA f32 pixels.
pub const MAX_PIXELS: u64 = 4_194_304;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pattern {
    Solid { color: [f32; 3] },
    /// `center`: normalised frame position of the gradient origin ((0.5, 0.5) = frame centre).
    StyledGradient { start: [f32; 3], end: [f32; 3], style: u32, angle: f32, scale: f32, scale_y: f32, center: [f32; 2], reverse: bool, frame_axes: bool, ramp: Ramp },
    /// A test chart in full-range R'G'B' display code values (0 = black, 1 = 100 % white).
    Chart { chart: Chart },
    /// Reproducible monochrome uniform noise in [0, 1].
    Noise { seed: u32 },
    /// A linear scalar ramp, with optional value inversion (not a spatial flip).
    DataRamp { vertical: bool, invert: bool },
    /// Alternating square cells, useful as a repeatable scalar pattern.
    Checker { cell_size: u32, invert: bool },
}

/// The test charts of the Generator (the `chart` choice index, in this order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chart {
    /// SMPTE RP 219 HD bars: 75 % bars between 40 % grey wings, 100 % cyan / blue / yellow / red
    /// chips, a black-to-white ramp and the PLUGE row.
    SmpteHd,
    /// EBU 100/0/75/0 bars: 100 % white, then yellow, cyan, green, magenta, red, blue at 75 %, black.
    Ebu75,
}

impl Chart {
    pub fn from_index(i: usize) -> Chart {
        match i {
            1 => Chart::Ebu75,
            _ => Chart::SmpteHd,
        }
    }

    /// Code values at the pixel centre `(u, v)` in 0..1 of the frame.
    ///
    /// SMPTE RP 219 layout (columns: `a` = 1/8 for each wing, `b` = 3/28 per bar, 2a + 7b = 1):
    /// rows of 7/12, 1/12, 1/12 and 3/12 of the height. The selectable chips keep their defaults
    /// (75 % white under the white bar, 0 % black left of the ramp). The PLUGE steps are -2 %, 0,
    /// +2 %, 0, +4 % of the black-to-white range; -2 % is below black and shows as black on screen
    /// (full-range RGB has no room under 0), but stays in the data output.
    pub fn sample(self, u: f32, v: f32) -> [f32; 3] {
        const W75: [f32; 3] = [0.75; 3];
        let bars75 = [W75, [0.75, 0.75, 0.0], [0.0, 0.75, 0.75], [0.0, 0.75, 0.0], [0.75, 0.0, 0.75], [0.75, 0.0, 0.0], [0.0, 0.0, 0.75]];
        match self {
            Chart::Ebu75 => {
                let i = ((u * 8.0) as usize).min(7);
                match i {
                    0 => [1.0; 3],
                    7 => [0.0; 3],
                    _ => bars75[i],
                }
            }
            Chart::SmpteHd => {
                let (a, b) = (1.0 / 8.0, 3.0 / 28.0);
                let inner = |u: f32| (u - a) / b; // position in bar widths inside the 4:3 part
                let wing = u < a || u >= 1.0 - a;
                let left = u < a;
                if v < 7.0 / 12.0 {
                    if wing { [0.4; 3] } else { bars75[(inner(u) as usize).min(6)] }
                } else if v < 8.0 / 12.0 {
                    if wing { if left { [0.0, 1.0, 1.0] } else { [0.0, 0.0, 1.0] } } else { W75 }
                } else if v < 9.0 / 12.0 {
                    if wing {
                        if left { [1.0, 1.0, 0.0] } else { [1.0, 0.0, 0.0] }
                    } else {
                        let x = inner(u);
                        if x < 1.0 { [0.0; 3] } else { [((x - 1.0) / 6.0).clamp(0.0, 1.0); 3] }
                    }
                } else if wing {
                    [0.15; 3]
                } else {
                    let x = inner(u);
                    // 3b/2 black | 2b white | 5b/6 black | five b/3 PLUGE steps | b black.
                    let pluge = [-0.02, 0.0, 0.02, 0.0, 0.04];
                    let start = 1.5 + 2.0 + 5.0 / 6.0;
                    if x < 1.5 { [0.0; 3] } else if x < 3.5 { [1.0; 3] } else if x < start { [0.0; 3] } else if x < start + 5.0 / 3.0 {
                        [pluge[(((x - start) * 3.0) as usize).min(4)]; 3]
                    } else {
                        [0.0; 3]
                    }
                }
            }
        }
    }
}

/// Three independently positioned colour and opacity stops, with per-segment midpoints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ramp {
    pub color_middle: Option<(f32, [f32; 3])>,
    pub color_midpoints: [f32; 2],
    pub alpha: [f32; 3],
    pub alpha_middle: Option<f32>,
    pub alpha_midpoints: [f32; 2],
    pub smooth: f32,
    pub dither: bool,
}

fn segment(t: f32, midpoint: f32, smooth: f32) -> f32 {
    let m = midpoint.clamp(0.01, 0.99);
    let v = if t <= m { 0.5 * t / m } else { 0.5 + 0.5 * (t - m) / (1.0 - m) };
    v + (v * v * (3.0 - 2.0 * v) - v) * smooth.clamp(0.0, 1.0)
}

fn ramp_value<const N: usize>(t: f32, start: [f32; N], end: [f32; N], middle: Option<(f32, [f32; N])>, midpoints: [f32; 2], smooth: f32) -> [f32; N] {
    let (a, b, local, midpoint) = match middle {
        Some((p, value)) if t < p && p > 0.0 => (start, value, t / p, midpoints[0]),
        Some((p, value)) if p < 1.0 => (value, end, (t - p).max(0.0) / (1.0 - p), midpoints[1]),
        Some((_, value)) if t >= 1.0 => (value, value, 0.0, midpoints[0]),
        _ => (start, end, t, midpoints[0]),
    };
    let f = segment(local.clamp(0.0, 1.0), midpoint, smooth);
    std::array::from_fn(|i| a[i] * (1.0 - f) + b[i] * f)
}

/// Reject invalid dimensions or non-finite colors before allocating.
pub fn generate(width: u32, height: u32, pattern: Pattern) -> Result<ImageBuf, &'static str> {
    generate_with_ramp(width, height, pattern, None)
}

/// Render with optional structured ramp.
pub fn generate_with_ramp(width: u32, height: u32, pattern: Pattern, structured: Option<&GradientRamp>) -> Result<ImageBuf, &'static str> {
    if let Some(r) = structured { r.validate()?; }
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("generator dimensions exceed limits");
    }
    let valid = |c: [f32; 3]| c.iter().all(|v| v.is_finite());
    match pattern {
        Pattern::Solid { color } if !valid(color) => return Err("non-finite color"),
        Pattern::StyledGradient { start, end, angle, scale, scale_y, center, .. } if !valid(start) || !valid(end) || !angle.is_finite() || !scale.is_finite() || scale <= 0.0 || !scale_y.is_finite() || scale_y <= 0.0 || !center.iter().all(|c| c.is_finite()) => return Err("invalid gradient"),
        Pattern::Checker { cell_size: 0, .. } => return Err("checker cell size must be nonzero"),
        _ => {}
    }
    let mut image = ImageBuf::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let mut alpha = 1.0;
            let rgb = match pattern {
                Pattern::Solid { color } => color,
                Pattern::StyledGradient { start, end, style, angle, scale, scale_y, center, reverse, frame_axes, ramp } => {
                    // Normalized frame coordinates; the default remains the exact legacy ramp.
                    let u = x as f32 / width.saturating_sub(1).max(1) as f32;
                    let v = y as f32 / height.saturating_sub(1).max(1) as f32;
                    let radians = angle.to_radians();
                    let (sin, cos) = radians.sin_cos();
                    let centred = center == [0.5, 0.5];
                    let dx = u - center[0];
                    let dy = v - center[1];
                    let along = dx * cos + dy * sin;
                    let across = -dx * sin + dy * cos;
                    let raw = match style {
                        1 => {
                            // Radial axes are relative to the short edge (circular); migrated masks
                            // keep the old per-axis frame fractions (`frame_axes`).
                            let (sx, sy) = if frame_axes { (width as f32, height as f32) } else { (width.min(height) as f32, width.min(height) as f32) };
                            let px = (x as f32 + 0.5 - center[0] * width as f32) / sx;
                            let py = (y as f32 + 0.5 - center[1] * height as f32) / sy;
                            ((px * cos + py * sin).powi(2) / scale.powi(2) + (-px * sin + py * cos).powi(2) / scale_y.powi(2)).sqrt() * 2.0
                        },
                        2 => ((dy.atan2(dx) - radians) / std::f32::consts::TAU).rem_euclid(1.0) / scale,
                        3 => along.abs() * 2.0 / scale,
                        4 => (along.abs() + across.abs()) * 2.0 / scale,
                        _ if centred && angle == 0.0 && scale == 1.0 => u,
                        _ => 0.5 + along / scale,
                    };
                    let t = raw.clamp(0.0, 1.0);
                    let t = if reverse { 1.0 - t } else { t };
                    let t = if ramp.dither {
                        let mut h = x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b);
                        h ^= h >> 16; h = h.wrapping_mul(0x7feb_352d); h ^= h >> 15;
                        (t + ((h & 65535) as f32 / 65535.0 - 0.5) / 255.0).clamp(0.0, 1.0)
                    } else { t };
                    if let Some(structured) = structured {
                        let rgba = structured.sample(t, ramp.smooth);
                        alpha = rgba[3];
                        [rgba[0], rgba[1], rgba[2]]
                    } else {
                    alpha = ramp_value(t, [ramp.alpha[0]], [ramp.alpha[2]], ramp.alpha_middle.map(|p| (p, [ramp.alpha[1]])), ramp.alpha_midpoints, ramp.smooth)[0];
                    ramp_value(t, start, end, ramp.color_middle, ramp.color_midpoints, ramp.smooth)
                    }
                }
                Pattern::DataRamp { vertical, invert } => {
                    let (p, n) = if vertical { (y, height) } else { (x, width) };
                    let t = p as f32 / n.saturating_sub(1).max(1) as f32;
                    [if invert { 1.0 - t } else { t }; 3]
                }
                Pattern::Checker { cell_size, invert } => {
                    let t = if (x / cell_size + y / cell_size) % 2 == 0 { 0.0 } else { 1.0 };
                    [if invert { 1.0 - t } else { t }; 3]
                }
                Pattern::Chart { chart } => chart.sample((x as f32 + 0.5) / width as f32, (y as f32 + 0.5) / height as f32),
                Pattern::Noise { seed } => {
                    // Integer hash, independent of evaluation order and platform RNG.
                    let mut v = seed ^ x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b);
                    v ^= v >> 16;
                    v = v.wrapping_mul(0x7feb_352d);
                    v ^= v >> 15;
                    v = v.wrapping_mul(0x846c_a68b);
                    v ^= v >> 16;
                    [((v >> 8) as f32) / 16_777_215.0; 3]
                }
            };
            image.set_pixel(x, y, [rgb[0], rgb[1], rgb[2], alpha]);
        }
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_ramp_validation_sampling_and_roundtrip() {
        let mut ramp = GradientRamp::default();
        ramp.colors.insert(1, ColorStop { position: 0.25, color: [1.0, 0.0, 0.0], midpoint: 0.25 });
        ramp.opacities.insert(1, OpacityStop { position: 0.5, opacity: 0.2, midpoint: 0.5 });
        assert!(ramp.validate().is_ok());
        assert_eq!(ramp.sample(0.25, 0.0), [1.0, 0.0, 0.0, 0.6]);
        let json = serde_json::to_string(&ramp).unwrap();
        assert_eq!(serde_json::from_str::<GradientRamp>(&json).unwrap(), ramp);
        ramp.colors[1].position = 0.0;
        assert!(ramp.validate().is_err());
    }
    #[test]
    fn bounds_and_nonfinite_colors_are_rejected() {
        assert!(generate(0, 1, Pattern::Chart { chart: Chart::Ebu75 }).is_err());
        assert!(generate(u32::MAX, u32::MAX, Pattern::Chart { chart: Chart::Ebu75 }).is_err());
        assert!(generate(1, 1, Pattern::Solid { color: [f32::NAN, 0.0, 0.0] }).is_err());
    }

    #[test]
    fn data_ramp_is_linear_exact_and_inverts_values() {
        for vertical in [false, true] {
            let a = generate(5, 5, Pattern::DataRamp { vertical, invert: false }).unwrap();
            let b = generate(5, 5, Pattern::DataRamp { vertical, invert: true }).unwrap();
            for y in 0..5 {
                for x in 0..5 {
                    let expected = if vertical { y as f32 / 4.0 } else { x as f32 / 4.0 };
                    assert_eq!(a.pixel(x, y), [expected, expected, expected, 1.0]);
                    assert_eq!(b.pixel(x, y), [1.0 - expected, 1.0 - expected, 1.0 - expected, 1.0]);
                }
            }
        }
        assert_eq!(generate(1, 1, Pattern::DataRamp { vertical: false, invert: true }).unwrap().pixel(0, 0), [1.0; 4]);
    }

    #[test]
    fn checker_is_deterministic_and_validated() {
        assert!(generate(2, 2, Pattern::Checker { cell_size: 0, invert: false }).is_err());
        let a = generate(3, 2, Pattern::Checker { cell_size: 1, invert: false }).unwrap();
        let b = generate(3, 2, Pattern::Checker { cell_size: 1, invert: true }).unwrap();
        assert_eq!(a.pixel(0, 0), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(a.pixel(1, 0), [1.0; 4]);
        assert_eq!(b.pixel(1, 0), [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn gradient_center_default_is_bit_identical_and_moves_the_origin() {
        let ramp = Ramp { color_middle: None, color_midpoints: [0.5; 2], alpha: [1.0; 3], alpha_middle: None, alpha_midpoints: [0.5; 2], smooth: 0.0, dither: false };
        let styled = |style, angle, scale, center| Pattern::StyledGradient { start: [0.0; 3], end: [1.0; 3], style, angle, scale, scale_y: scale, center, reverse: false, frame_axes: false, ramp };
        // The old renderer's formulas with the origin fixed at the frame centre.
        let old = |style: u32, angle: f32, scale: f32, u: f32, v: f32| {
            let r = angle.to_radians();
            let (s, c) = r.sin_cos();
            let (dx, dy) = (u - 0.5, v - 0.5);
            let along = dx * c + dy * s;
            let across = -dx * s + dy * c;
            let raw = match style {
                1 => (dx * dx + dy * dy).sqrt() * 2.0 / scale,
                2 => ((dy.atan2(dx) - r) / std::f32::consts::TAU).rem_euclid(1.0) / scale,
                3 => along.abs() * 2.0 / scale,
                4 => (along.abs() + across.abs()) * 2.0 / scale,
                _ if angle == 0.0 && scale == 1.0 => u,
                _ => 0.5 + along / scale,
            };
            raw.clamp(0.0, 1.0)
        };
        for style in [0, 2, 3, 4] {
            for (angle, scale) in [(0.0, 1.0), (33.0, 0.7), (-120.0, 2.5)] {
                let img = generate(9, 7, styled(style, angle, scale, [0.5, 0.5])).unwrap();
                for y in 0..7 {
                    for x in 0..9 {
                        let t = old(style, angle, scale, x as f32 / 8.0, y as f32 / 6.0);
                        assert_eq!(img.pixel(x, y)[0].to_bits(), t.to_bits(), "style {style} at {x},{y}");
                    }
                }
            }
        }
        // Moved origin: a radial gradient is 0 at the new centre.
        let img = generate(9, 9, styled(1, 0.0, 1.0, [0.5, 0.5])).unwrap();
        assert_eq!(img.pixel(4, 4)[0], 0.0);
        assert!(img.pixel(2, 6)[0] > 0.0);
        // Linear with the default angle and scale but a moved centre leaves the fast path.
        let img = generate(9, 1, styled(0, 0.0, 1.0, [0.25, 0.5])).unwrap();
        assert_eq!(img.pixel(2, 0)[0], 0.5, "t = 0.5 at the centre");
        assert!(generate(2, 2, styled(0, 0.0, 1.0, [f32::NAN, 0.5])).is_err());
    }

    #[test]
    fn patterns_and_noise_are_reproducible() {
        let solid = generate(2, 1, Pattern::Solid { color: [0.2, 0.3, 0.4] }).unwrap();
        assert_eq!(solid.pixel(1, 0), [0.2, 0.3, 0.4, 1.0]);
        let chart = generate(8, 1, Pattern::Chart { chart: Chart::Ebu75 }).unwrap();
        assert_eq!(chart.pixel(7, 0), [0.0, 0.0, 0.0, 1.0]);
        let a = generate(8, 8, Pattern::Noise { seed: 42 }).unwrap();
        assert_eq!(a, generate(8, 8, Pattern::Noise { seed: 42 }).unwrap());
        assert_ne!(a, generate(8, 8, Pattern::Noise { seed: 43 }).unwrap());
    }

    #[test]
    fn ebu_bars_are_eight_equal_bars_white_at_100_colours_at_75() {
        let img = generate(800, 10, Pattern::Chart { chart: Chart::Ebu75 }).unwrap();
        let at = |x| { let p = img.pixel(x, 5); [p[0], p[1], p[2]] };
        assert_eq!(at(50), [1.0; 3]);
        assert_eq!(at(150), [0.75, 0.75, 0.0]);
        assert_eq!(at(450), [0.75, 0.0, 0.75]);
        assert_eq!(at(650), [0.0, 0.0, 0.75]);
        assert_eq!(at(750), [0.0; 3]);
        assert_eq!(at(99), [1.0; 3], "bar edges at multiples of width / 8");
        assert_eq!(at(100), [0.75, 0.75, 0.0]);
    }

    #[test]
    fn smpte_hd_bars_follow_the_rp_219_layout_at_1920x1080() {
        // RP 219 Annex C at 1920 x 1080: wings 240 px, bars 206 px (3/28 = 205.7), rows 630 / 90 / 90 / 270.
        let c = Chart::SmpteHd;
        let at = |x: u32, y: u32| c.sample((x as f32 + 0.5) / 1920.0, (y as f32 + 0.5) / 1080.0);
        assert_eq!(at(100, 300), [0.4; 3], "40 % grey wing");
        assert_eq!(at(1820, 300), [0.4; 3]);
        assert_eq!(at(340, 300), [0.75; 3], "75 % white");
        assert_eq!(at(240 + 206 + 100, 300), [0.75, 0.75, 0.0], "yellow");
        assert_eq!(at(1680 - 100, 300), [0.0, 0.0, 0.75], "blue, last bar before the wing");
        assert_eq!(at(100, 675), [0.0, 1.0, 1.0], "100 % cyan chip");
        assert_eq!(at(1820, 675), [0.0, 0.0, 1.0], "100 % blue chip");
        assert_eq!(at(900, 675), [0.75; 3]);
        assert_eq!(at(100, 765), [1.0, 1.0, 0.0], "100 % yellow chip");
        assert_eq!(at(1820, 765), [1.0, 0.0, 0.0], "100 % red chip");
        assert_eq!(at(340, 765), [0.0; 3], "black left of the ramp");
        let (r0, r1) = (at(460, 765)[0], at(1660, 765)[0]);
        assert!(r0 < 0.02 && r1 > 0.98 && at(1060, 765)[0] > r0 && at(1060, 765)[0] < r1, "ramp {r0} .. {r1}");
        assert_eq!(at(100, 950), [0.15; 3], "15 % grey wing");
        assert_eq!(at(240 + 100, 950), [0.0; 3], "black (3b/2)");
        assert_eq!(at(240 + 309 + 200, 950), [1.0; 3], "100 % white (2b)");
        // PLUGE: starts at a + (3/2 + 2 + 5/6) b, each step b/3 (68.6 px at 1920).
        let start = 240.0 + (1.5 + 2.0 + 5.0 / 6.0) * 1920.0 * 3.0 / 28.0;
        let step = 1920.0 * 3.0 / 28.0 / 3.0;
        let pluge: Vec<f32> = (0..5).map(|k| at((start + (k as f32 + 0.5) * step) as u32, 950)[0]).collect();
        assert_eq!(pluge, vec![-0.02, 0.0, 0.02, 0.0, 0.04]);
        assert_eq!(at(1680 - 50, 950), [0.0; 3], "black before the right wing");
    }
}
