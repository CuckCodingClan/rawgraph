//! Pure rules of the in-viewer handles (ported from `rawgraph-app/src/handles_logic.rs`, without the
//! white-balance solver): where each handle of a node sits in the node's picture frame, and which parameter
//! values a dragged handle stands for. Positions are normalised frame coordinates (0..1, y down); `size` is the
//! frame's pixel size, needed where a node measures in pixels.

/// A draggable part of a node's handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// Gradient origin: moves the whole gradient.
    Center,
    /// Linear gradient start (t = 0); the end stays.
    Start,
    /// Linear gradient end (t = 1); the start stays.
    End,
    /// Radial / Reflected / Diamond extent (t = 1), also sets the angle.
    Edge,
    RadialX,
    RadialY,
    RadialRotate,
    /// Angle-style gradient direction (angle only).
    Direction,
    /// Vignette midpoint ring.
    Midpoint,
    /// Vignette inner feather ring (effect starts).
    FeatherInner,
    /// Vignette outer feather ring (full effect).
    FeatherOuter,
    /// Motion blur direction arrow.
    Motion,
}

/// Gradient settings as the Generator renders them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gradient {
    /// 0 Linear, 1 Radial, 2 Angle, 3 Reflected, 4 Diamond.
    pub style: u32,
    /// Degrees, -180..180 (the `gradient_angle` parameter).
    pub angle: f32,
    /// Fraction (the `gradient_scale` parameter / 100).
    pub scale: f32,
    pub scale_y: f32,
    pub size: [f32; 2],
    /// Normalised origin (the `gradient_center_*` parameters / 100).
    pub center: [f32; 2],
}

/// Length of the Angle-style direction handle, in normalised units.
pub const ANGLE_HANDLE_LEN: f32 = 0.25;
pub const SCALE_MIN: f32 = 0.01;
pub const SCALE_MAX: f32 = 4.0;
pub const CENTER_MIN: f32 = -1.0;
pub const CENTER_MAX: f32 = 2.0;

fn wrap_deg(a: f32) -> f32 {
    let w = (a + 180.0).rem_euclid(360.0) - 180.0;
    if w.is_finite() { w } else { 0.0 }
}

impl Gradient {
    fn radians(&self) -> f32 {
        self.angle.to_radians()
    }

    fn dir(&self) -> [f32; 2] {
        let (s, c) = self.radians().sin_cos();
        [c, s]
    }

    fn at(&self, k: f32) -> [f32; 2] {
        let d = self.dir();
        [self.center[0] + d[0] * k, self.center[1] + d[1] * k]
    }

    /// The parts this style offers, in hit-test priority order (small handles first).
    pub fn parts(&self) -> &'static [Part] {
        match self.style {
            0 => &[Part::Start, Part::End, Part::Center],
            1 => &[Part::RadialX, Part::RadialY, Part::RadialRotate, Part::Center],
            2 => &[Part::Direction, Part::Center],
            _ => &[Part::Edge, Part::Center],
        }
    }

    /// Where a part sits (normalised frame coordinates).
    pub fn position(&self, part: Part) -> [f32; 2] {
        match part {
            Part::Start => self.at(-self.scale * 0.5),
            Part::End | Part::Edge => self.at(self.scale * 0.5),
            Part::Direction => self.at(ANGLE_HANDLE_LEN),
            Part::RadialX | Part::RadialY | Part::RadialRotate => {
                let (s, c) = self.radians().sin_cos();
                let short = self.size[0].min(self.size[1]);
                let (x, y) = match part {
                    Part::RadialX => (c * self.scale * 0.5, s * self.scale * 0.5),
                    Part::RadialY => (-s * self.scale_y * 0.5, c * self.scale_y * 0.5),
                    _ => (c * (self.scale * 0.5 + 0.12), s * (self.scale * 0.5 + 0.12)),
                };
                [self.center[0] + x * short / self.size[0], self.center[1] + y * short / self.size[1]]
            }
            _ => self.center,
        }
    }

    fn set_angle_from(&mut self, v: [f32; 2]) {
        if v[0].hypot(v[1]) > 1e-6 {
            self.angle = wrap_deg(v[1].atan2(v[0]).to_degrees());
        }
    }

    /// The gradient after dragging `part` to `p` (normalised frame coordinates).
    pub fn drag(mut self, part: Part, p: [f32; 2]) -> Gradient {
        let p = [p[0].clamp(CENTER_MIN, CENTER_MAX), p[1].clamp(CENTER_MIN, CENTER_MAX)];
        match part {
            Part::Center => self.center = p,
            Part::Start | Part::End => {
                let fixed = self.position(if part == Part::Start { Part::End } else { Part::Start });
                let (a, b) = if part == Part::Start { (p, fixed) } else { (fixed, p) };
                let v = [b[0] - a[0], b[1] - a[1]];
                self.set_angle_from(v);
                self.scale = v[0].hypot(v[1]).clamp(SCALE_MIN, SCALE_MAX);
                // Keep the fixed end where it was, also when the length was clamped.
                let d = self.dir();
                let half = self.scale * 0.5;
                self.center = if part == Part::Start { [fixed[0] - d[0] * half, fixed[1] - d[1] * half] } else { [fixed[0] + d[0] * half, fixed[1] + d[1] * half] };
            }
            Part::Edge => {
                let v = [p[0] - self.center[0], p[1] - self.center[1]];
                self.set_angle_from(v);
                self.scale = (2.0 * v[0].hypot(v[1])).clamp(SCALE_MIN, SCALE_MAX);
            }
            Part::Direction => self.set_angle_from([p[0] - self.center[0], p[1] - self.center[1]]),
            Part::RadialX | Part::RadialY | Part::RadialRotate => {
                let short = self.size[0].min(self.size[1]);
                let v = [(p[0] - self.center[0]) * self.size[0] / short, (p[1] - self.center[1]) * self.size[1] / short];
                let (s, c) = self.radians().sin_cos();
                match part {
                    Part::RadialX => self.scale = (2.0 * (v[0] * c + v[1] * s)).clamp(SCALE_MIN, SCALE_MAX),
                    Part::RadialY => self.scale_y = (2.0 * (-v[0] * s + v[1] * c)).clamp(SCALE_MIN, SCALE_MAX),
                    _ => self.set_angle_from(v),
                }
            }
            _ => {}
        }
        self
    }
}

/// Vignette distance of a normalised point: the metric of `rawgraph_fx::vignette` (pixel distance from the
/// frame centre over the half diagonal).
pub fn vignette_distance(p: [f32; 2], size: [f32; 2]) -> f32 {
    let (hw, hh) = (size[0] * 0.5, size[1] * 0.5);
    let d = hw.hypot(hh);
    if d <= 0.0 {
        return 0.0;
    }
    ((p[0] - 0.5) * size[0]).hypot((p[1] - 0.5) * size[1]) / d
}

/// Radii (vignette distances) of the inner feather, midpoint and outer feather rings.
pub fn vignette_rings(midpoint: f32, feather: f32) -> [f32; 3] {
    let feather = feather.max(0.0);
    let e0 = (midpoint - feather * 0.5).max(0.0);
    let e1 = (midpoint + feather * 0.5).max(e0);
    [e0, midpoint, e1]
}

/// Where the knob of a ring sits: on the diagonal towards the top-right corner (`upper`) or the bottom-right
/// corner, so the midpoint and feather knobs stay apart when the rings meet.
pub fn vignette_knob(d: f32, size: [f32; 2], upper: bool) -> [f32; 2] {
    let (hw, hh) = (size[0] * 0.5, size[1] * 0.5);
    if hw.hypot(hh) <= 0.0 || size[0] <= 0.0 || size[1] <= 0.0 {
        return [0.5, 0.5];
    }
    let dy = d * hh / size[1];
    [0.5 + d * hw / size[0], if upper { 0.5 - dy } else { 0.5 + dy }]
}

/// (midpoint, feather) after dragging a ring to vignette distance `d`.
pub fn vignette_drag(part: Part, d: f32, midpoint: f32, feather: f32) -> (f32, f32) {
    match part {
        Part::Midpoint => (d.clamp(0.0, 1.0), feather),
        Part::FeatherInner | Part::FeatherOuter => (midpoint, (2.0 * (d - midpoint).abs()).clamp(0.0, 1.0)),
        _ => (midpoint, feather),
    }
}

/// Direction of the motion blur in normalised frame units for `angle_deg` (pixel space, y down) scaled to
/// `len_px` pixels.
pub fn motion_vector(angle_deg: f32, len_px: f32, size: [f32; 2]) -> [f32; 2] {
    let (s, c) = angle_deg.to_radians().sin_cos();
    if size[0] <= 0.0 || size[1] <= 0.0 {
        return [0.0, 0.0];
    }
    [c * len_px / size[0], s * len_px / size[1]]
}

/// Motion angle (0..360 degrees) pointing from the frame centre to `p`.
pub fn motion_angle(p: [f32; 2], size: [f32; 2], fallback: f32) -> f32 {
    let (dx, dy) = ((p[0] - 0.5) * size[0], (p[1] - 0.5) * size[1]);
    if dx.hypot(dy) < 1e-3 {
        return fallback;
    }
    dy.atan2(dx).to_degrees().rem_euclid(360.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_the_centre_moves_the_gradient() {
        let g = Gradient { style: 0, angle: 0.0, scale: 0.5, scale_y: 0.5, size: [100.0, 50.0], center: [0.5, 0.5] };
        let d = g.drag(Part::Center, [0.25, 0.75]);
        assert_eq!(d.center, [0.25, 0.75]);
        assert_eq!(g.position(Part::End), [0.75, 0.5]);
    }

    #[test]
    fn vignette_rings_and_motion_angle() {
        let [e0, m, e1] = vignette_rings(0.5, 0.4);
        assert!((e0 - 0.3).abs() < 1e-6 && (m - 0.5).abs() < 1e-6 && (e1 - 0.7).abs() < 1e-6);
        assert!((motion_angle([1.0, 0.5], [100.0, 100.0], 7.0)).abs() < 1e-4);
        assert_eq!(motion_angle([0.5, 0.5], [100.0, 100.0], 7.0), 7.0);
    }
}
