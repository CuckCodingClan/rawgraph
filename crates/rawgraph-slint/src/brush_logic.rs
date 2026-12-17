//! Pure rules of brush painting: the point-density rule of a
//! stroke and the edit helpers on the stroke list. Strokes live in normalised image coordinates (0..1); a
//! stroke's `radius` is a fraction of the image's long edge, so distances are measured in that unit.

use rawgraph_core::graph::{BRUSH_RADIUS_MAX, BRUSH_RADIUS_MIN, MAX_STROKES, MAX_STROKE_POINTS};
use rawgraph_core::BrushStroke;

/// Size factor of one `[` / `]` key press.
pub const SIZE_STEP: f32 = 1.2;

/// Brush radius (fraction of the long edge) of a diameter in percent of the long edge.
pub fn radius_of(size_pct: f32) -> f32 {
    (size_pct / 200.0).clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX)
}

/// How far the pointer travels before a stroke gets the next point: a quarter of the radius.
fn spacing(radius: f32) -> f32 {
    radius * 0.25
}

/// Distance between two normalised points in long-edge units, for an image of aspect `w / h`.
fn distance(a: [f32; 2], b: [f32; 2], aspect: f32) -> f32 {
    let (sx, sy) = if aspect >= 1.0 { (1.0, 1.0 / aspect) } else { (aspect, 1.0) };
    (((a[0] - b[0]) * sx).powi(2) + ((a[1] - b[1]) * sy).powi(2)).sqrt()
}

/// Points may lie slightly outside the picture (a stroke that starts at the border).
fn clamp_norm(p: [f32; 2]) -> [f32; 2] {
    let c = |v: f32| if v.is_finite() { v.clamp(-0.25, 1.25) } else { 0.0 };
    [c(p[0]), c(p[1])]
}

/// Builds one stroke from pointer samples.
#[derive(Clone, Debug)]
pub struct StrokeBuilder {
    pub stroke: BrushStroke,
    aspect: f32,
}

impl StrokeBuilder {
    /// `size_pct`: diameter in percent of the long edge; `erase` is already the toggle xor Alt.
    pub fn new(size_pct: f32, hardness: f32, flow: f32, erase: bool, first: [f32; 2], aspect: f32) -> Self {
        let stroke = BrushStroke { points: vec![clamp_norm(first)].into(), radius: radius_of(size_pct), hardness: hardness.clamp(0.0, 1.0), flow: flow.clamp(0.0, 1.0), erase, tool: 0, colour: None };
        Self { stroke, aspect: if aspect.is_finite() && aspect > 0.0 { aspect } else { 1.0 } }
    }

    /// Offers a pointer sample; it becomes a point when it moved at least a quarter of the radius.
    /// Returns whether the stroke changed.
    pub fn add(&mut self, p: [f32; 2]) -> bool {
        let p = clamp_norm(p);
        let Some(last) = self.stroke.points.last() else {
            self.stroke.points.push(p);
            return true;
        };
        if self.stroke.points.len() >= MAX_STROKE_POINTS || distance(*last, p, self.aspect) < spacing(self.stroke.radius) {
            return false;
        }
        self.stroke.points.push(p);
        true
    }

    /// Closes the stroke at the final pointer position (so the end is not cut short).
    pub fn finish(&mut self, p: [f32; 2]) -> bool {
        let p = clamp_norm(p);
        let moved = self.stroke.points.last().is_none_or(|l| *l != p);
        if moved && self.stroke.points.len() < MAX_STROKE_POINTS {
            self.stroke.points.push(p);
            return true;
        }
        false
    }
}

/// The stroke list with `current` as its last entry (the live state while painting).
pub fn with_stroke(base: &[BrushStroke], current: &BrushStroke) -> Vec<BrushStroke> {
    let mut v = base.to_vec();
    v.push(current.clone());
    v
}

/// Whether another stroke fits in the list.
pub fn can_add_stroke(count: usize) -> bool {
    count < MAX_STROKES
}

/// The linear ACEScg colour and opacity a colour stroke stores for a brush colour picked in display space
/// (the picker shows display-encoded RGB; the stroke is composited in the working space).
pub fn linear_colour(display_rgb: [f32; 3], opacity: f32) -> [f32; 4] {
    let lin = rawgraph_scopes::InverseDisplayTransform::new(crate::render::tone()).apply(display_rgb);
    [lin[0], lin[1], lin[2], if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 1.0 }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_strokes_store_linear_values_and_clamped_opacity() {
        let white = linear_colour([1.0; 3], 2.0);
        assert!((white[3] - 1.0).abs() < 1e-6 && white[..3].iter().all(|v| *v > 0.5), "{white:?}");
        let black = linear_colour([0.0; 3], f32::NAN);
        assert_eq!(black[3], 1.0);
        assert!(black[..3].iter().all(|v| v.abs() < 1e-3));
        let mid = linear_colour([0.5; 3], 0.25);
        assert!(mid[0] < 0.5, "display 0.5 is darker in linear light: {mid:?}");
        assert_eq!(mid[3], 0.25);
    }

    #[test]
    fn a_point_is_added_only_after_a_quarter_radius() {
        // Diameter 20 % = radius 0.1, spacing 0.025.
        let mut b = StrokeBuilder::new(20.0, 0.5, 1.0, false, [0.5, 0.5], 1.0);
        assert!(!b.add([0.51, 0.5]));
        assert!(b.add([0.526, 0.5]));
        assert_eq!(b.stroke.points.len(), 2);
    }

    #[test]
    fn erase_and_wild_points_are_handled() {
        let mut b = StrokeBuilder::new(4.0, 0.25, 0.7, true, [5.0, -9.0], 1.5);
        assert!(b.stroke.erase);
        assert_eq!(b.stroke.points[0], [1.25, -0.25]);
        b.add([f32::NAN, 0.5]);
        assert!(b.stroke.points.iter().all(|p| p[0].is_finite() && p[1].is_finite()));
        let live = with_stroke(&[], &b.stroke);
        assert_eq!(live.len(), 1);
        assert!(can_add_stroke(MAX_STROKES - 1) && !can_add_stroke(MAX_STROKES));
    }
}
