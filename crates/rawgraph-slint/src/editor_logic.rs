//! Pure logic of the colour picker, the angle dial and the gradient editor (Generator). No Slint
//! types.

use rawgraph_core::{ColorStop, GradientRamp, ImageId, Node, NodeData, OpacityStop};

// ---- angle dial ----

/// `v` wrapped into `min..max` (a full turn; the upper end is the lower end).
pub fn wrap(v: f32, min: f32, max: f32) -> f32 {
    let turn = max - min;
    if !v.is_finite() || turn <= 0.0 {
        return min;
    }
    min + (v - min).rem_euclid(turn)
}

/// Angle for a pointer at (`dx`, `dy`) from the dial centre, in degrees: 0 points right, 90 points
/// down (screen y). Too close to the centre the direction is noise, so `current` stays.
pub fn pointer_angle(dx: f32, dy: f32, min: f32, max: f32, current: f32) -> f32 {
    if !dx.is_finite() || !dy.is_finite() || dx.hypot(dy) <= 3.0 {
        return current;
    }
    wrap(dy.atan2(dx).to_degrees(), min, max)
}

/// Arrow-key step (`shift` = 10 degrees), wrapping round.
pub fn key_angle(value: f32, forward: bool, shift: bool, min: f32, max: f32) -> f32 {
    let step = if shift { 10.0 } else { 1.0 };
    wrap(value + if forward { step } else { -step }, min, max)
}

// ---- jog wheel ----

/// Natural-log change of the value per dragged pixel (about 0.4 %).
pub const JOG_PER_PX: f32 = 0.004;

/// The "nice" values the mouse wheel steps through for a parameter of `unit` (ascending).
fn jog_stops(unit: &str) -> &'static [f32] {
    match unit.trim() {
        "px" => &[
            16.0, 32.0, 64.0, 100.0, 128.0, 256.0, 512.0, 720.0, 1024.0, 1080.0, 1280.0, 1600.0, 1920.0, 2048.0, 2160.0, 2560.0, 3000.0, 3840.0, 4096.0,
            5000.0, 6000.0, 7680.0, 8192.0, 10000.0, 12000.0, 16384.0, 20000.0, 24000.0, 32768.0, 40000.0, 50000.0, 65535.0,
        ],
        "%" => &[1.0, 5.0, 10.0, 25.0, 33.33, 50.0, 66.67, 75.0, 100.0, 150.0, 200.0, 300.0, 400.0, 500.0, 600.0, 800.0, 1000.0],
        "MP" => &[0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 3.0, 5.0, 8.0, 12.0, 16.0, 20.0, 24.0, 33.0, 40.0, 50.0, 61.0, 100.0, 150.0, 200.0, 300.0, 500.0],
        _ => &[],
    }
}

/// The value after the pointer moved `dx` pixels with the speed factor `mult` (1, Shift 0.1, Ctrl 10):
/// multiplicative (about 0.4 % per pixel), and for `px` at least `mult` units per pixel. Not rounded:
/// the caller keeps this as its live value and shows [`jog_round`] of it. Clamped to `min..=max`.
pub fn jog_drag(value: f32, dx: f32, mult: f32, unit: &str, min: f32, max: f32) -> f32 {
    if !value.is_finite() || !dx.is_finite() || !mult.is_finite() || dx == 0.0 {
        return value;
    }
    let steps = dx * mult;
    let v = value.max(min).max(1e-6);
    let mut n = v * (JOG_PER_PX * steps).exp();
    if unit.trim() == "px" && (n - v).abs() < steps.abs() {
        n = v + steps;
    }
    n.clamp(min.min(max), max)
}

/// `value` as the parameter stores it: clamped, whole pixels for `px`, two decimals otherwise.
pub fn jog_round(value: f32, unit: &str, min: f32, max: f32) -> f32 {
    if !value.is_finite() {
        return min;
    }
    let v = value.clamp(min.min(max), max);
    let r = if unit.trim() == "px" { v.round() } else { (v * 100.0).round() / 100.0 };
    r.clamp(min.min(max), max)
}

/// The next (`up`) or previous nice value for a mouse-wheel notch; units without a list scale by 10 %.
pub fn jog_step(value: f32, up: bool, unit: &str, min: f32, max: f32) -> f32 {
    if !value.is_finite() {
        return value;
    }
    let stops = jog_stops(unit);
    let eps = value.abs() * 1e-4 + 1e-4;
    let next = if stops.is_empty() {
        Some(if up { value * 1.1 } else { value / 1.1 })
    } else if up {
        stops.iter().copied().find(|s| *s > value + eps)
    } else {
        stops.iter().rev().copied().find(|s| *s < value - eps)
    };
    jog_round(next.unwrap_or(if up { max } else { min }), unit, min, max)
}

// ---- colour ----

/// HSV (all 0..1, hue 0 red … 1/6 yellow … back to red) to display RGB.
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = if h.is_finite() { h.rem_euclid(1.0) } else { 0.0 } * 6.0;
    let (s, v) = (s.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
    let (i, f) = (h.floor() as i32, h - h.floor());
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match i {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// RGB (0..1) to HSV; the hue of a grey is 0.
pub fn rgb_to_hsv(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let sector = if d <= 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    let h = sector / 6.0;
    [h, if max <= 0.0 { 0.0 } else { d / max }, max]
}

pub fn to_u8(v: f32) -> u8 {
    (if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 } * 255.0).round() as u8
}

pub fn hex(rgb: [f32; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", to_u8(rgb[0]), to_u8(rgb[1]), to_u8(rgb[2]))
}

/// `#RRGGBB` or `RRGGBB`.
pub fn parse_hex(text: &str) -> Option<[f32; 3]> {
    let text = text.trim();
    let text = text.strip_prefix('#').unwrap_or(text);
    if text.len() != 6 || !text.is_ascii() {
        return None;
    }
    let n = u32::from_str_radix(text, 16).ok()?;
    Some([((n >> 16) & 255) as f32 / 255.0, ((n >> 8) & 255) as f32 / 255.0, (n & 255) as f32 / 255.0])
}

// ---- gradient ramp ----

pub const MAX_STOPS: usize = 256;
const EPS: f32 = 0.00001;
/// Lanes: colour stops sit under the bar, opacity stops above it.
pub const LANE_COLOR: usize = 0;
pub const LANE_OPACITY: usize = 1;

/// The ramp the node holds for `image`; an older scalar ramp (start/end colours, middle colour and
/// alpha parameters) is read as the equivalent structured ramp until the first edit.
pub fn ramp_of(n: &Node, image: ImageId) -> GradientRamp {
    if let Some(NodeData::GradientRamp(r)) = n.data(image) {
        return r.clone();
    }
    let p = |name: &str| n.param(name, image);
    let c = |prefix: &str| [p(&format!("{prefix}_r")), p(&format!("{prefix}_g")), p(&format!("{prefix}_b"))];
    let mut r = GradientRamp {
        colors: vec![ColorStop { position: 0., color: c("start"), midpoint: p("ramp_color_midpoint_1") / 100. }, ColorStop { position: 1., color: c("end"), midpoint: 0.5 }],
        opacities: vec![OpacityStop { position: 0., opacity: p("ramp_alpha_start") / 100., midpoint: p("ramp_alpha_midpoint_1") / 100. }, OpacityStop { position: 1., opacity: p("ramp_alpha_end") / 100., midpoint: 0.5 }],
    };
    let (mid_c, mid_a) = (n.toggle("ramp_middle_color", image), n.toggle("ramp_middle_alpha", image));
    let cp = p("ramp_color_position") / 100.;
    if mid_c && cp > 0. && cp < 1. {
        r.colors.insert(1, ColorStop { position: cp, color: c("ramp_color"), midpoint: p("ramp_color_midpoint_2") / 100. });
    } else if mid_c && cp <= 0. {
        r.colors[0].color = c("ramp_color");
        r.colors[0].midpoint = p("ramp_color_midpoint_2") / 100.;
    } else if mid_c {
        r.colors[1].color = c("ramp_color");
    }
    let ap = p("ramp_alpha_position") / 100.;
    if mid_a && ap > 0. && ap < 1. {
        r.opacities.insert(1, OpacityStop { position: ap, opacity: p("ramp_alpha_middle") / 100., midpoint: p("ramp_alpha_midpoint_2") / 100. });
    } else if mid_a && ap <= 0. {
        r.opacities[0].opacity = p("ramp_alpha_middle") / 100.;
        r.opacities[0].midpoint = p("ramp_alpha_midpoint_2") / 100.;
    } else if mid_a {
        r.opacities[1].opacity = p("ramp_alpha_middle") / 100.;
    }
    r
}

pub fn positions(r: &GradientRamp, lane: usize) -> Vec<f32> {
    if lane == LANE_COLOR { r.colors.iter().map(|s| s.position).collect() } else { r.opacities.iter().map(|s| s.position).collect() }
}

/// Moves stop `i`, staying strictly between its neighbours.
pub fn move_stop(r: &mut GradientRamp, lane: usize, i: usize, target: f32) {
    let ps = positions(r, lane);
    if i >= ps.len() || !target.is_finite() {
        return;
    }
    let lo = if i == 0 { 0. } else { ps[i - 1] + EPS };
    let hi = if i + 1 == ps.len() { 1. } else { ps[i + 1] - EPS };
    if lo <= hi {
        let t = target.clamp(lo, hi);
        if lane == LANE_COLOR { r.colors[i].position = t } else { r.opacities[i].position = t }
    }
}

/// Adds a stop at `t` with the colour/opacity the ramp has there. `None` when full or on top of one.
pub fn add_stop(r: &mut GradientRamp, lane: usize, t: f32, smooth: f32) -> Option<usize> {
    let ps = positions(r, lane);
    if !t.is_finite() || ps.len() >= MAX_STOPS || ps.iter().any(|p| (p - t).abs() < EPS) {
        return None;
    }
    let rgba = r.sample(t, smooth);
    let i = ps.partition_point(|p| *p < t);
    if lane == LANE_COLOR {
        r.colors.insert(i, ColorStop { position: t, color: [rgba[0], rgba[1], rgba[2]], midpoint: 0.5 });
    } else {
        r.opacities.insert(i, OpacityStop { position: t, opacity: rgba[3], midpoint: 0.5 });
    }
    Some(i)
}

/// Removes a stop; a lane keeps at least two.
pub fn remove_stop(r: &mut GradientRamp, lane: usize, i: usize) -> bool {
    let len = positions(r, lane).len();
    if len <= 2 || i >= len {
        return false;
    }
    if lane == LANE_COLOR {
        r.colors.remove(i);
    } else {
        r.opacities.remove(i);
    }
    true
}

/// Horizontal pixel distance within which a stop is hit.
pub const STOP_RADIUS: f32 = 9.0;

/// The stop of `lane` nearest to `x` (0..1 of the bar's width `w` px) within [`STOP_RADIUS`].
pub fn hit_stop(r: &GradientRamp, lane: usize, x: f32, w: f32) -> Option<usize> {
    positions(r, lane)
        .iter()
        .enumerate()
        .map(|(i, p)| (i, ((p - x) * w).abs()))
        .filter(|(_, d)| *d <= STOP_RADIUS)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// Lane under a pointer at fraction `y` of the editor height: upper half opacity, lower colour.
pub fn lane_at(y: f32) -> usize {
    if y < 0.5 { LANE_OPACITY } else { LANE_COLOR }
}

/// The bar as RGBA8 (`w` x `h`): ramp over a grey checkerboard (cells of `h / 2` px), straight
/// alpha blended.
pub fn ramp_pixels(r: &GradientRamp, smooth: f32, w: usize, h: usize) -> Vec<u8> {
    let cell = (h / 2).max(1);
    let mut out = Vec::with_capacity(w * h * 4);
    if r.validate().is_err() {
        return vec![0; w * h * 4];
    }
    let row: Vec<[f32; 4]> = (0..w).map(|x| r.sample(x as f32 / (w.max(2) - 1) as f32, smooth)).collect();
    for y in 0..h {
        for (x, s) in row.iter().enumerate() {
            let bg = if (x / cell + y / cell).is_multiple_of(2) { 0.65 } else { 0.35 };
            let a = s[3].clamp(0.0, 1.0);
            for c in &s[..3] {
                out.push(to_u8(c * a + bg * (1.0 - a)));
            }
            out.push(255);
        }
    }
    out
}

/// Writes `ramp` into the node when it validates. False when refused (state unchanged).
pub fn store_ramp(n: &mut Node, image: ImageId, ramp: GradientRamp) -> bool {
    ramp.validate().is_ok() && n.set_data(image, Some(NodeData::GradientRamp(ramp)))
}

fn clamp3(rgb: [f32; 3]) -> [f32; 3] {
    rgb.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 })
}

/// State of one open colour picker: the colour it was opened with and the marker (hue, saturation,
/// value), kept so the marker does not jump when the colour loses its hue (grey) or its value (black).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picker {
    pub previous: [f32; 3],
    pub hsv: [f32; 3],
}

impl Picker {
    pub fn open(&mut self, rgb: [f32; 3]) {
        self.previous = rgb;
        self.hsv = rgb_to_hsv(clamp3(rgb));
    }

    /// Follows a colour changed elsewhere; the marker stays where it is when it still shows it.
    pub fn sync(&mut self, rgb: [f32; 3]) {
        let shown = clamp3(rgb);
        if hex(hsv_to_rgb(self.hsv[0], self.hsv[1], self.hsv[2])) != hex(shown) {
            let f = rgb_to_hsv(shown);
            self.hsv = [if f[1] == 0.0 { self.hsv[0] } else { f[0] }, f[1], f[2]];
        }
    }

    /// Marker moved: the new colour. Hue stays just below 1 so the strip's ends are two positions.
    pub fn set_hsv(&mut self, h: f32, s: f32, v: f32) -> [f32; 3] {
        self.hsv = [h.clamp(0.0, 0.9999), s.clamp(0.0, 1.0), v.clamp(0.0, 1.0)];
        hsv_to_rgb(self.hsv[0], self.hsv[1], self.hsv[2])
    }

    /// A colour typed or taken from the previous swatch.
    pub fn set_rgb(&mut self, rgb: [f32; 3]) -> [f32; 3] {
        let rgb = clamp3(rgb);
        let f = rgb_to_hsv(rgb);
        self.hsv = [if f[1] == 0.0 { self.hsv[0] } else { f[0].min(0.9999) }, f[1], f[2]];
        rgb
    }

    /// A number field was committed: `field` 0..2 R G B (0..255), 3..5 H (0..360), S, V (0..100);
    /// `current` is the colour shown. The new colour, or `None` for text that is no number.
    pub fn set_field(&mut self, current: [f32; 3], field: i32, text: &str) -> Option<[f32; 3]> {
        let v = crate::controls::parse_value(text)?;
        match field {
            0..=2 => {
                let mut rgb = clamp3(current);
                rgb[field as usize] = (v.round().clamp(0.0, 255.0)) / 255.0;
                Some(self.set_rgb(rgb))
            }
            3 => Some(self.set_hsv((v / 360.0).clamp(0.0, 0.9999), self.hsv[1], self.hsv[2])),
            4 => Some(self.set_hsv(self.hsv[0], v / 100.0, self.hsv[2])),
            5 => Some(self.set_hsv(self.hsv[0], self.hsv[1], v / 100.0)),
            _ => None,
        }
    }

    /// Texts of the number fields for the shown colour `rgb`: R G B (0..255), H (0..360), S V (0..100).
    pub fn field_texts(&self, rgb: [f32; 3]) -> [String; 6] {
        let [r, g, b] = clamp3(rgb).map(to_u8);
        let [h, s, v] = self.hsv;
        [r.to_string(), g.to_string(), b.to_string(), format!("{:.0}", h * 360.0), format!("{:.0}", s * 100.0), format!("{:.0}", v * 100.0)]
    }
}

/// Window in which a double-click counts as the second half of the click that added a stop.
const DOUBLE_MS: u64 = 600;

/// Pointer state of the gradient editor between events.
#[derive(Debug, Default)]
pub struct GradInteraction {
    pub lane: usize,
    pub selected: Option<usize>,
    dragging: bool,
    inserted: Option<(usize, u64)>,
}

impl GradInteraction {
    /// `x`, `y` are px inside the editor of size `w` x `h`. Returns whether the ramp changed.
    #[allow(clippy::too_many_arguments)]
    pub fn handle(&mut self, r: &mut GradientRamp, ev: crate::curve_logic::Event, x: f32, y: f32, w: f32, h: f32, smooth: f32, now_ms: u64) -> bool {
        use crate::curve_logic::Event;
        if w <= 0.0 || h <= 0.0 {
            return false;
        }
        let t = (x / w).clamp(0.0, 1.0);
        let lane = lane_at(y / h);
        match ev {
            Event::Down => {
                self.lane = lane;
                let hit = hit_stop(r, lane, t, w);
                let added = if hit.is_none() { add_stop(r, lane, t, smooth) } else { None };
                self.inserted = added.map(|i| (i, now_ms));
                self.selected = hit.or(added);
                self.dragging = self.selected.is_some();
                added.is_some()
            }
            Event::Move => {
                let (Some(i), true) = (self.selected, self.dragging) else { return false };
                let before = positions(r, self.lane);
                move_stop(r, self.lane, i, t);
                before != positions(r, self.lane)
            }
            Event::Up => {
                self.dragging = false;
                false
            }
            Event::DoubleClick => {
                let Some(i) = hit_stop(r, lane, t, w) else { return false };
                if self.inserted.is_some_and(|(j, at)| j == i && now_ms.saturating_sub(at) <= DOUBLE_MS) {
                    return false;
                }
                let removed = remove_stop(r, lane, i);
                if removed {
                    self.selected = None;
                    self.dragging = false;
                }
                removed
            }
            Event::RightClick => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::{Graph, NodeKind};

    #[test]
    fn angles_wrap_into_the_range_in_both_directions() {
        assert_eq!(wrap(190.0, -180.0, 180.0), -170.0);
        assert_eq!(wrap(-190.0, -180.0, 180.0), 170.0);
        assert_eq!(wrap(370.0, 0.0, 360.0), 10.0);
        assert_eq!(wrap(-10.0, 0.0, 360.0), 350.0);
        assert_eq!(wrap(f32::NAN, 0.0, 360.0), 0.0);
    }

    #[test]
    fn the_dial_measures_like_the_picture_and_ignores_the_centre() {
        assert_eq!(pointer_angle(10.0, 0.0, -180.0, 180.0, 7.0), 0.0, "right");
        assert!((pointer_angle(0.0, 10.0, -180.0, 180.0, 0.0) - 90.0).abs() < 1e-4, "down");
        assert!((pointer_angle(-10.0, 0.001, 0.0, 360.0, 0.0) - 180.0).abs() < 0.1, "left");
        assert!((pointer_angle(0.0, -10.0, 0.0, 360.0, 0.0) - 270.0).abs() < 1e-3, "up wraps into 0..360");
        assert_eq!(pointer_angle(1.0, 1.0, 0.0, 360.0, 42.0), 42.0, "too close to the centre");
        assert_eq!(pointer_angle(f32::NAN, 1.0, 0.0, 360.0, 42.0), 42.0);
        assert_eq!(key_angle(359.0, true, false, 0.0, 360.0), 0.0);
        assert_eq!(key_angle(5.0, false, true, 0.0, 360.0), 355.0);
    }

    #[test]
    fn the_jog_wheel_scales_by_a_fraction_and_steps_through_nice_values() {
        // 0.4 % per pixel, at least one unit per pixel for px, Shift 1/10, Ctrl x10.
        assert!((jog_drag(100.0, 10.0, 1.0, "%", 1.0, 1000.0) - 104.08).abs() < 0.01);
        assert!((jog_drag(100.0, -10.0, 1.0, "%", 1.0, 1000.0) - 96.08).abs() < 0.01);
        assert_eq!(jog_round(jog_drag(100.0, 10.0, 1.0, "px", 16.0, 65535.0), "px", 16.0, 65535.0), 110.0, "1 unit per pixel at small values");
        assert_eq!(jog_round(jog_drag(2000.0, 10.0, 1.0, "px", 16.0, 65535.0), "px", 16.0, 65535.0), 2082.0, "0.4 % per pixel at large values");
        assert!(jog_drag(2000.0, 10.0, 10.0, "px", 16.0, 65535.0) > jog_drag(2000.0, 10.0, 1.0, "px", 16.0, 65535.0));
        assert!(jog_drag(2000.0, 10.0, 0.1, "px", 16.0, 65535.0) < jog_drag(2000.0, 10.0, 1.0, "px", 16.0, 65535.0));
        // Endless in practice, but never past the contract limits.
        assert_eq!(jog_drag(60000.0, 5000.0, 10.0, "px", 16.0, 65535.0), 65535.0);
        assert_eq!(jog_drag(20.0, -5000.0, 1.0, "px", 16.0, 65535.0), 16.0);
        assert_eq!(jog_drag(20.0, f32::NAN, 1.0, "px", 16.0, 65535.0), 20.0);
        // Mouse wheel: next / previous nice value.
        assert_eq!(jog_step(2048.0, true, "px", 16.0, 65535.0), 2160.0);
        assert_eq!(jog_step(2048.0, false, "px", 16.0, 65535.0), 1920.0);
        assert_eq!(jog_step(2000.0, true, "px", 16.0, 65535.0), 2048.0);
        assert_eq!(jog_step(16.0, false, "px", 16.0, 65535.0), 16.0);
        assert_eq!(jog_step(65535.0, true, "px", 16.0, 65535.0), 65535.0);
        assert_eq!(jog_step(100.0, true, "%", 1.0, 1000.0), 150.0);
        assert_eq!(jog_step(50.0, false, "%", 1.0, 1000.0), 33.33);
        assert_eq!(jog_step(12.0, true, "MP", 0.01, 500.0), 16.0);
        assert_eq!(jog_step(0.5, false, "MP", 0.01, 500.0), 0.25);
        assert_eq!(jog_round(33.333, "%", 1.0, 1000.0), 33.33);
        assert_eq!(jog_round(2047.6, "px", 16.0, 65535.0), 2048.0);
        assert_eq!(jog_round(5.0, "px", 16.0, 65535.0), 16.0);
    }

    #[test]
    fn hsv_and_rgb_round_trip_and_hex_parses() {
        for rgb in [[1.0, 0.0, 0.0], [0.2, 0.4, 0.6], [0.5, 0.5, 0.5], [0.0, 0.0, 0.0], [1.0, 1.0, 0.0]] {
            let hsv = rgb_to_hsv(rgb);
            let back = hsv_to_rgb(hsv[0], hsv[1], hsv[2]);
            assert!(back.iter().zip(rgb).all(|(a, b)| (a - b).abs() < 1e-5), "{rgb:?} -> {hsv:?} -> {back:?}");
        }
        let green = hsv_to_rgb(1.0 / 3.0, 1.0, 1.0);
        assert!(green.iter().zip([0.0, 1.0, 0.0]).all(|(a, b)| (a - b).abs() < 1e-5), "{green:?}");
        assert_eq!(hex([1.0, 0.5, 0.0]), "#FF8000");
        assert_eq!(hex([2.0, f32::NAN, -1.0]), "#FF0000");
        assert_eq!(parse_hex("#ff8000"), Some([1.0, 128.0 / 255.0, 0.0]));
        assert_eq!(parse_hex("00FF00"), Some([0.0, 1.0, 0.0]));
        assert_eq!(parse_hex("#12345"), None);
        assert_eq!(parse_hex("#GG0000"), None);
    }

    #[test]
    fn stops_keep_their_order_and_limits() {
        let mut r = GradientRamp::default();
        for i in 1..255 {
            assert!(add_stop(&mut r, LANE_COLOR, i as f32 / 255.0, 0.0).is_some());
        }
        assert_eq!(r.colors.len(), MAX_STOPS);
        assert!(add_stop(&mut r, LANE_COLOR, 0.5001, 0.0).is_none());
        move_stop(&mut r, LANE_COLOR, 1, 1.0);
        assert!(r.validate().is_ok());
        let mut r = GradientRamp::default();
        assert_eq!(add_stop(&mut r, LANE_OPACITY, 0.25, 0.0), Some(1));
        assert_eq!(add_stop(&mut r, LANE_OPACITY, 0.25, 0.0), None, "on top of a stop");
        move_stop(&mut r, LANE_OPACITY, 1, 5.0);
        assert!(r.opacities[1].position < 1.0 && r.validate().is_ok());
        assert!(remove_stop(&mut r, LANE_OPACITY, 1));
        assert!(!remove_stop(&mut r, LANE_OPACITY, 0), "two stops stay");
        assert!(!remove_stop(&mut r, LANE_COLOR, 9));
    }

    #[test]
    fn a_picker_marker_stays_on_its_hue_while_the_colour_goes_grey() {
        let mut p = Picker::default();
        p.open([0.2, 0.4, 0.6]);
        let hue = p.hsv[0];
        let grey = p.set_hsv(hue, 0.0, 0.5);
        assert_eq!(grey, [0.5; 3]);
        p.sync(grey);
        assert_eq!(p.hsv[0], hue, "hue kept for a grey");
        p.sync([1.0, 0.0, 0.0]);
        assert_eq!(p.hsv, [0.0, 1.0, 1.0], "an outside change moves the marker");
        assert_eq!(p.set_rgb([2.0, 0.0, 0.0]), [1.0, 0.0, 0.0], "values outside 0..1 are clamped when edited");
        assert!(p.set_hsv(5.0, 5.0, -1.0)[0].is_finite() && p.hsv == [0.9999, 1.0, 0.0]);
        assert_eq!(p.previous, [0.2, 0.4, 0.6]);
    }

    #[test]
    fn picker_number_fields_set_rgb_and_hsv_and_show_both() {
        let mut p = Picker::default();
        let start = [1.0, 0.0, 0.0];
        p.open(start);
        assert_eq!(p.field_texts(start), ["255", "0", "0", "0", "100", "100"]);
        // G = 128 of 255: orange; the hue follows.
        let orange = p.set_field(start, 1, "128").unwrap();
        assert_eq!(orange, [1.0, 128.0 / 255.0, 0.0]);
        assert_eq!(p.field_texts(orange)[..3], ["255", "128", "0"]);
        assert_eq!(p.field_texts(orange)[3], "30");
        // Out of range values are clamped; a decimal comma is a point; text that is no number does nothing.
        assert_eq!(p.set_field(orange, 2, "999").unwrap()[2], 1.0);
        assert_eq!(p.set_field(orange, 0, "-5").unwrap()[0], 0.0);
        assert_eq!(p.set_field(orange, 0, "abc"), None);
        // H = 120 degrees at full S and V: green.
        p.open([1.0, 0.0, 0.0]);
        let green = p.set_field([1.0, 0.0, 0.0], 3, "120").unwrap();
        assert!(green.iter().zip([0.0, 1.0, 0.0]).all(|(a, b)| (a - b).abs() < 1e-4), "{green:?}");
        // S = 0 makes a grey but keeps the hue for the next edit; V = 50,0 halves the value.
        let grey = p.set_field(green, 4, "0").unwrap();
        assert_eq!(grey, [1.0; 3]);
        let half = p.set_field(grey, 5, "50,0").unwrap();
        assert_eq!(half, [0.5; 3]);
        assert_eq!(p.field_texts(half)[3..], ["120", "0", "50"]);
        // H = 360 wraps to just under one turn (the strip's bottom end), never back to 0.
        p.set_field(half, 3, "360");
        assert!(p.hsv[0] < 1.0 && p.hsv[0] > 0.99);
        assert_eq!(p.set_field(half, 9, "1"), None);
    }

    #[test]
    fn a_gradient_gesture_adds_drags_and_deletes_stops() {
        use crate::curve_logic::Event;
        let mut r = GradientRamp::default();
        let mut st = GradInteraction::default();
        // Lower half = colour lane: press adds a stop, drag moves it.
        assert!(st.handle(&mut r, Event::Down, 100.0, 80.0, 200.0, 100.0, 0.0, 0));
        assert_eq!((st.lane, st.selected, r.colors.len()), (LANE_COLOR, Some(1), 3));
        assert!(st.handle(&mut r, Event::Move, 140.0, 80.0, 200.0, 100.0, 0.0, 10));
        assert!((r.colors[1].position - 0.7).abs() < 1e-5);
        st.handle(&mut r, Event::Up, 140.0, 80.0, 200.0, 100.0, 0.0, 20);
        assert!(!st.handle(&mut r, Event::Move, 10.0, 80.0, 200.0, 100.0, 0.0, 30), "released: no drag");
        // Double-click on a stop deletes it, on empty space does nothing, the opacity lane is separate.
        assert!(st.handle(&mut r, Event::DoubleClick, 140.0, 80.0, 200.0, 100.0, 0.0, 5000));
        assert_eq!(r.colors.len(), 2);
        assert!(!st.handle(&mut r, Event::DoubleClick, 100.0, 80.0, 200.0, 100.0, 0.0, 6000));
        assert!(st.handle(&mut r, Event::Down, 50.0, 10.0, 200.0, 100.0, 0.0, 7000));
        assert_eq!((st.lane, r.opacities.len(), r.colors.len()), (LANE_OPACITY, 3, 2));
        // The stop a double-click's first press just created is not deleted by its second half.
        assert!(!st.handle(&mut r, Event::DoubleClick, 50.0, 10.0, 200.0, 100.0, 0.0, 7100));
        assert!(r.validate().is_ok());
    }

    #[test]
    fn stops_are_hit_by_pixel_distance_and_lanes_split_at_the_middle() {
        let r = GradientRamp::default();
        assert_eq!(hit_stop(&r, LANE_COLOR, 0.02, 200.0), Some(0));
        assert_eq!(hit_stop(&r, LANE_COLOR, 0.5, 200.0), None);
        assert_eq!(hit_stop(&r, LANE_COLOR, 0.97, 200.0), Some(1));
        assert_eq!((lane_at(0.2), lane_at(0.8)), (LANE_OPACITY, LANE_COLOR));
    }

    #[test]
    fn the_bar_is_opaque_rgba_and_runs_from_first_to_last_colour() {
        let r = GradientRamp::default();
        let px = ramp_pixels(&r, 0.0, 16, 4);
        assert_eq!(px.len(), 16 * 4 * 4);
        assert!(px.chunks(4).all(|p| p[3] == 255));
        assert_eq!(&px[0..3], &[0, 0, 0], "first colour is black");
        assert_eq!(&px[15 * 4..15 * 4 + 3], &[255, 255, 255]);
    }

    #[test]
    fn an_older_scalar_ramp_reads_as_two_stops_and_edits_are_stored_per_validation() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Generator, [0.0, 0.0]);
        let img = ImageId(1);
        let n = g.node_mut(id).unwrap();
        let mut r = ramp_of(n, img);
        assert!(r.colors.len() >= 2 && r.validate().is_ok(), "{r:?}");
        add_stop(&mut r, LANE_COLOR, 0.5, 0.0);
        assert!(store_ramp(n, img, r.clone()));
        assert_eq!(ramp_of(n, img), r);
        r.colors[1].position = 5.0;
        assert!(!store_ramp(n, img, r), "invalid ramps are refused");
    }
}
