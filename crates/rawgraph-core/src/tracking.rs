//! Tracking points and guide lines of a Stabilize node (node data).
//!
//! Everything is stored in normalised image coordinates of the reference image: `[x / width, y / height]`
//! with the origin at the top left, so the data does not depend on the preview size. The tracking itself
//! lives in `rawgraph_fx::stabilize`.

use serde::{Deserialize, Serialize};

use crate::graph::ImageId;

/// Most points and lines one node accepts.
pub const MAX_TRACK_POINTS: usize = 500;
pub const MAX_TRACK_LINES: usize = 32;

/// What a guide line should look like in the stabilised result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LineKind {
    /// A horizon: stands level (horizontal) in every output image.
    Horizontal,
    /// A mast or building edge: stands upright in every output image.
    Vertical,
    /// Only followed: keeps the angle it has in the reference image.
    Free,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackPoint {
    pub id: u32,
    /// Position in the reference image (normalised).
    pub pos: [f32; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackLine {
    pub id: u32,
    /// The two end points in the reference image (normalised).
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub kind: LineKind,
}

/// The points and lines of one Stabilize node plus the image they were set in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackSet {
    /// Image the coordinates belong to; `None` = the reference image of the node.
    #[serde(default)]
    pub reference: Option<ImageId>,
    #[serde(default)]
    pub points: Vec<TrackPoint>,
    #[serde(default)]
    pub lines: Vec<TrackLine>,
    #[serde(default)]
    next_id: u32,
}

impl TrackSet {
    pub fn new(reference: Option<ImageId>) -> Self {
        TrackSet { reference, ..Default::default() }
    }

    fn take_id(&mut self) -> u32 {
        let used = self.points.iter().map(|p| p.id).chain(self.lines.iter().map(|l| l.id)).max().map_or(0, |m| m + 1);
        let id = self.next_id.max(used);
        self.next_id = id + 1;
        id
    }

    /// Adds a tracking point; `None` if the limit is reached or the position is not finite.
    pub fn add_point(&mut self, pos: [f32; 2]) -> Option<u32> {
        if self.points.len() >= MAX_TRACK_POINTS || !pos.iter().all(|v| v.is_finite()) {
            return None;
        }
        let id = self.take_id();
        self.points.push(TrackPoint { id, pos });
        Some(id)
    }

    /// Adds a guide line; `None` if the limit is reached, a coordinate is not finite or the ends coincide.
    pub fn add_line(&mut self, a: [f32; 2], b: [f32; 2], kind: LineKind) -> Option<u32> {
        let ok = a.iter().chain(b.iter()).all(|v| v.is_finite());
        if !ok || self.lines.len() >= MAX_TRACK_LINES || (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-4 {
            return None;
        }
        let id = self.take_id();
        self.lines.push(TrackLine { id, a, b, kind });
        Some(id)
    }

    pub fn remove_point(&mut self, id: u32) -> bool {
        let n = self.points.len();
        self.points.retain(|p| p.id != id);
        self.points.len() != n
    }

    pub fn remove_line(&mut self, id: u32) -> bool {
        let n = self.lines.len();
        self.lines.retain(|l| l.id != id);
        self.lines.len() != n
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.lines.is_empty()
    }

    /// Checks the limits and that every coordinate is finite and (roughly) inside the picture.
    pub fn validate(&self) -> Result<(), String> {
        if self.points.len() > MAX_TRACK_POINTS {
            return Err(format!("{} points exceed the limit of {MAX_TRACK_POINTS}", self.points.len()));
        }
        if self.lines.len() > MAX_TRACK_LINES {
            return Err(format!("{} lines exceed the limit of {MAX_TRACK_LINES}", self.lines.len()));
        }
        let inside = |p: &[f32; 2]| p.iter().all(|v| v.is_finite() && (-0.5..=1.5).contains(v));
        if !self.points.iter().all(|p| inside(&p.pos)) {
            return Err("a tracking point lies outside the picture".into());
        }
        if !self.lines.iter().all(|l| inside(&l.a) && inside(&l.b)) {
            return Err("a guide line lies outside the picture".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_remove_and_limits() {
        let mut t = TrackSet::new(Some(ImageId(3)));
        let p = t.add_point([0.5, 0.5]).unwrap();
        let l = t.add_line([0.1, 0.5], [0.9, 0.52], LineKind::Horizontal).unwrap();
        assert_ne!(p, l, "ids are shared and never reused while in use");
        assert!(t.add_line([0.1, 0.1], [0.1, 0.1], LineKind::Free).is_none());
        assert!(t.add_point([f32::NAN, 0.0]).is_none());
        assert!(t.remove_point(p) && !t.remove_point(p));
        assert!(t.add_point([0.2, 0.2]).unwrap() > l);
        for _ in 0..MAX_TRACK_POINTS {
            let _ = t.add_point([0.3, 0.3]);
        }
        assert_eq!(t.points.len(), MAX_TRACK_POINTS);
        assert!(t.add_point([0.3, 0.3]).is_none());
        assert!(t.validate().is_ok());
        t.points[0].pos = [9.0, 0.0];
        assert!(t.validate().is_err());
    }

    #[test]
    fn serde_round_trip() {
        let mut t = TrackSet::new(None);
        t.add_point([0.25, 0.75]);
        t.add_line([0.0, 0.4], [1.0, 0.41], LineKind::Vertical);
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(serde_json::from_str::<TrackSet>(&json).unwrap(), t);
    }
}
