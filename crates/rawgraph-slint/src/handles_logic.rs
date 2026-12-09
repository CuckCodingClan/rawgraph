//! Pure rules of the in-viewer handles and the white-balance picker: where each handle of a node sits in the node's picture frame, and which parameter
//! values a dragged handle stands for. Positions are normalised frame coordinates (0..1, y down); `size` is the
//! frame's pixel size, needed where a node measures in pixels.

use rawgraph_core::color::{self, Mat3};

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

    /// The t = 1 contour of Radial (an ellipse) and Diamond as a closed polyline of `n` (Radial) or 4 points;
    /// empty for the other styles.
    pub fn contour(&self, n: usize) -> Vec<[f32; 2]> {
        let r = self.scale * 0.5;
        let (s, c) = self.radians().sin_cos();
        match self.style {
            1 => {
                let short = self.size[0].min(self.size[1]);
                (0..n)
                    .map(|i| {
                        let a = i as f32 / n as f32 * std::f32::consts::TAU;
                        let (x, y) = (r * a.cos(), self.scale_y * 0.5 * a.sin());
                        [self.center[0] + (x * c - y * s) * short / self.size[0], self.center[1] + (x * s + y * c) * short / self.size[1]]
                    })
                    .collect()
            }
            4 => [[r, 0.0], [0.0, r], [-r, 0.0], [0.0, -r]].iter().map(|[x, y]| [self.center[0] + x * c - y * s, self.center[1] + x * s + y * c]).collect(),
            _ => Vec::new(),
        }
    }
}

/// Points every `step` (normalised units, at least 2 points) along the segment `a`..`b`, ends excluded: a
/// dotted outline line.
pub fn dots(a: [f32; 2], b: [f32; 2], step: f32) -> Vec<[f32; 2]> {
    let len = (b[0] - a[0]).hypot(b[1] - a[1]);
    if !len.is_finite() || step <= 0.0 || len <= step {
        return Vec::new();
    }
    let n = ((len / step).floor() as usize).min(400);
    (1..n).map(|i| {
        let t = i as f32 / n as f32;
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
    }).collect()
}

/// Points along a closed polyline, about every `step` (normalised units).
pub fn closed_dots(pts: &[[f32; 2]], step: f32) -> Vec<[f32; 2]> {
    let mut out = Vec::new();
    for (i, a) in pts.iter().enumerate() {
        let b = pts[(i + 1) % pts.len()];
        out.push(*a);
        out.extend(dots(*a, b, step));
    }
    out
}

/// The gradient parameters a double-click on `part` resets to their defaults.
pub fn gradient_reset_names(part: Part) -> &'static [&'static str] {
    match part {
        Part::Center => &["gradient_center_x", "gradient_center_y"],
        Part::Direction | Part::RadialRotate => &["gradient_angle"],
        Part::RadialX => &["gradient_scale"],
        Part::RadialY => &["gradient_scale_y"],
        Part::Motion => &["angle"],
        Part::Start | Part::End | Part::Edge => &["gradient_angle", "gradient_scale"],
    }
}

// ---- white balance ----

/// Log-chroma residual of `m * c` (zero for a neutral result).
fn residual(m: &Mat3, c: [f64; 3]) -> Option<[f64; 2]> {
    let o = color::mul_vec(m, c);
    if o.iter().any(|v| !v.is_finite() || *v <= 0.0) {
        return None;
    }
    Some([(o[0] / o[1]).ln(), (o[2] / o[1]).ln()])
}

/// The two parameters (within `lo..hi`) for which `matrix(params) * c` is neutral (r = g = b), by damped
/// Gauss-Newton with numerical derivatives from `start`. `c` must be positive. Returns the parameters and the
/// remaining log-chroma error.
pub fn solve_neutral(c: [f32; 3], start: [f64; 2], lo: [f64; 2], hi: [f64; 2], matrix: impl Fn([f64; 2]) -> Mat3) -> Option<([f64; 2], f64)> {
    let c = c.map(f64::from);
    if c.iter().any(|v| !v.is_finite() || *v <= 0.0) {
        return None;
    }
    let clamp = |p: [f64; 2]| [p[0].clamp(lo[0], hi[0]), p[1].clamp(lo[1], hi[1])];
    let err = |r: [f64; 2]| r[0].hypot(r[1]);
    let mut p = clamp(start);
    let mut r = residual(&matrix(p), c)?;
    let mut lambda = 1e-3;
    for _ in 0..60 {
        if err(r) < 1e-7 {
            break;
        }
        let h = [(hi[0] - lo[0]) * 1e-5, (hi[1] - lo[1]) * 1e-5];
        let mut jac = [[0.0; 2]; 2];
        for k in 0..2 {
            let mut q = p;
            q[k] += h[k];
            let rq = residual(&matrix(q), c)?;
            jac[0][k] = (rq[0] - r[0]) / h[k];
            jac[1][k] = (rq[1] - r[1]) / h[k];
        }
        // (J^T J + lambda diag) step = -J^T r
        let jtj = [
            [jac[0][0] * jac[0][0] + jac[1][0] * jac[1][0], jac[0][0] * jac[0][1] + jac[1][0] * jac[1][1]],
            [jac[0][1] * jac[0][0] + jac[1][1] * jac[1][0], jac[0][1] * jac[0][1] + jac[1][1] * jac[1][1]],
        ];
        let g = [jac[0][0] * r[0] + jac[1][0] * r[1], jac[0][1] * r[0] + jac[1][1] * r[1]];
        let mut improved = false;
        for _ in 0..12 {
            let a = [[jtj[0][0] * (1.0 + lambda), jtj[0][1]], [jtj[1][0], jtj[1][1] * (1.0 + lambda)]];
            let det = a[0][0] * a[1][1] - a[0][1] * a[1][0];
            if det.abs() < 1e-300 {
                lambda *= 10.0;
                continue;
            }
            let step = [-(a[1][1] * g[0] - a[0][1] * g[1]) / det, -(-a[1][0] * g[0] + a[0][0] * g[1]) / det];
            let q = clamp([p[0] + step[0], p[1] + step[1]]);
            if let Some(rq) = residual(&matrix(q), c) {
                if err(rq) < err(r) {
                    p = q;
                    r = rq;
                    lambda = (lambda * 0.3).max(1e-9);
                    improved = true;
                    break;
                }
            }
            lambda *= 10.0;
        }
        if !improved {
            break;
        }
    }
    Some((p, err(r)))
}

/// Temperature / tint shift (mired, tint units) of a relative white balance that makes the ACEScg colour `c` neutral.
pub fn neutral_shift(c: [f32; 3], start: (f32, f32)) -> Option<((f32, f32), f64)> {
    let (p, e) = solve_neutral(c, [f64::from(start.0), f64::from(start.1)], [-150.0, -100.0], [150.0, 100.0], |p| color::white_balance_matrix(p[0], p[1]))?;
    Some(((p[0] as f32, p[1] as f32), e))
}

/// Absolute temperature (K) and tint of a Develop node (Custom white balance, `as_shot` reference) that make
/// the ACEScg colour `c` of its input neutral. Solved in mired.
pub fn neutral_absolute(c: [f32; 3], as_shot: (f32, f32), start: (f32, f32)) -> Option<((f32, f32), f64)> {
    let as_shot = (f64::from(as_shot.0), f64::from(as_shot.1));
    let to_mired = |k: f64| 1.0e6 / k;
    let start = [to_mired(f64::from(start.0).clamp(2000.0, 25000.0)), f64::from(start.1)];
    let (p, e) = solve_neutral(c, start, [to_mired(25000.0), -150.0], [to_mired(2000.0), 150.0], |p| color::absolute_white_balance_matrix(as_shot, (1.0e6 / p[0], p[1])))?;
    Some((((1.0e6 / p[0]) as f32, p[1] as f32), e))
}

/// Mean RGB of the finite pixels of an RGBA `data` buffer (`w` x `h`) inside the normalised box `lo`..`hi`
/// (at least one pixel). `[0; 3]` when nothing is inside.
pub fn mean_in_box(data: &[f32], w: u32, h: u32, lo: [f32; 2], hi: [f32; 2]) -> [f32; 3] {
    if w == 0 || h == 0 || lo.iter().chain(hi.iter()).any(|v| !v.is_finite()) || data.len() < (w * h * 4) as usize {
        return [0.0; 3];
    }
    let px = |v: f32, n: u32| (v.clamp(0.0, 1.0) * n as f32) as u32;
    let (x0, y0) = (px(lo[0], w).min(w - 1), px(lo[1], h).min(h - 1));
    let (x1, y1) = ((hi[0].clamp(0.0, 1.0) * w as f32).ceil() as u32, (hi[1].clamp(0.0, 1.0) * h as f32).ceil() as u32);
    let (x1, y1) = (x1.clamp(x0 + 1, w), y1.clamp(y0 + 1, h));
    let (mut sum, mut count) = ([0.0f64; 3], 0u64);
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y * w + x) * 4) as usize;
            let p = &data[i..i + 3];
            if p.iter().all(|v| v.is_finite()) {
                for k in 0..3 {
                    sum[k] += f64::from(p[k]);
                }
                count += 1;
            }
        }
    }
    if count == 0 { [0.0; 3] } else { sum.map(|v| (v / count as f64) as f32) }
}

/// Note when the picked colour cannot be made fully neutral within the parameter ranges.
pub fn beyond_range(error: f64) -> bool {
    error > 0.02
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
    fn radial_and_diamond_contours_pass_through_their_edge() {
        let r = Gradient { style: 1, angle: 0.0, scale: 0.5, scale_y: 0.5, size: [100.0, 100.0], center: [0.5, 0.5] };
        let c = r.contour(8);
        assert_eq!(c.len(), 8);
        assert!((c[0][0] - 0.75).abs() < 1e-5 && (c[0][1] - 0.5).abs() < 1e-5, "{:?}", c[0]);
        assert!(c.iter().all(|p| ((p[0] - 0.5).hypot(p[1] - 0.5) - 0.25).abs() < 1e-4), "a circle in a square frame");
        let d = Gradient { style: 4, ..r };
        assert_eq!(d.contour(72).len(), 4);
        assert!(Gradient { style: 0, ..r }.contour(72).is_empty());
        assert_eq!(dots([0.0, 0.0], [1.0, 0.0], 0.25).len(), 3);
        assert!(dots([0.0, 0.0], [0.1, 0.0], 0.25).is_empty());
        assert!(closed_dots(&d.contour(4), 0.1).len() > 4);
    }

    #[test]
    fn a_double_click_resets_what_the_knob_controls() {
        assert_eq!(gradient_reset_names(Part::Center), &["gradient_center_x", "gradient_center_y"]);
        assert_eq!(gradient_reset_names(Part::End), &["gradient_angle", "gradient_scale"]);
        assert_eq!(gradient_reset_names(Part::RadialY), &["gradient_scale_y"]);
        assert_eq!(gradient_reset_names(Part::Motion), &["angle"]);
    }

    #[test]
    fn white_balance_picker_neutralises_a_tinted_patch() {
        let grey = [0.18f32; 3];
        let tint_m = color::to_f32(&color::white_balance_matrix(-60.0, 35.0));
        let tinted: [f32; 3] = std::array::from_fn(|i| (0..3).map(|j| tint_m[i][j] * grey[j]).sum());
        let ((t, n), e) = neutral_shift(tinted, (0.0, 0.0)).unwrap();
        assert!(e < 1e-3, "residual {e}");
        let out = color::mul_vec(&color::white_balance_matrix(f64::from(t), f64::from(n)), tinted.map(f64::from));
        assert!((out[0] / out[1] - 1.0).abs() < 2e-3 && (out[2] / out[1] - 1.0).abs() < 2e-3, "{out:?}");
        let warm = [0.24f32, 0.18, 0.12];
        let ((k, tn), e) = neutral_absolute(warm, (5000.0, 0.0), (5000.0, 0.0)).unwrap();
        assert!(e < 1e-2 && !beyond_range(e), "residual {e}");
        let out = color::mul_vec(&color::absolute_white_balance_matrix((5000.0, 0.0), (f64::from(k), f64::from(tn))), warm.map(f64::from));
        assert!((out[0] / out[1] - 1.0).abs() < 1e-2 && (out[2] / out[1] - 1.0).abs() < 1e-2, "{k} K {tn}: {out:?}");
        assert!(neutral_shift([0.0, 0.1, 0.1], (0.0, 0.0)).is_none(), "black channels cannot be balanced");
    }

    #[test]
    fn the_picker_averages_the_box_it_was_given() {
        // 4 x 2 picture: the left half red-ish, the right half blue-ish, one NaN pixel ignored.
        let mut data = Vec::new();
        for y in 0..2 {
            for x in 0..4 {
                let p = if x < 2 { [0.4, 0.2, 0.1, 1.0] } else { [0.1, 0.2, 0.4, 1.0] };
                data.extend_from_slice(if x == 3 && y == 1 { &[f32::NAN, 0.0, 0.0, 1.0] } else { &p });
            }
        }
        assert_eq!(mean_in_box(&data, 4, 2, [0.0, 0.0], [0.5, 1.0]), [0.4, 0.2, 0.1]);
        assert_eq!(mean_in_box(&data, 4, 2, [0.5, 0.0], [1.0, 1.0]), [0.1, 0.2, 0.4]);
        let all = mean_in_box(&data, 4, 2, [0.0, 0.0], [1.0, 1.0]);
        assert!((all[0] - (0.4 * 4.0 + 0.1 * 3.0) / 7.0).abs() < 1e-6, "{all:?}");
        assert_eq!(mean_in_box(&data, 4, 2, [0.6, 0.6], [0.6, 0.6]), [0.1, 0.2, 0.4], "a click samples at least one pixel");
        assert_eq!(mean_in_box(&data, 0, 0, [0.0, 0.0], [1.0, 1.0]), [0.0; 3]);
    }

    #[test]
    fn the_motion_angle_points_from_the_centre() {
        assert!((motion_angle([1.0, 0.5], [100.0, 100.0], 7.0)).abs() < 1e-4);
        assert_eq!(motion_angle([0.5, 0.5], [100.0, 100.0], 7.0), 7.0);
    }
}
