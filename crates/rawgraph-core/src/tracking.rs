//! Tracking points, guide lines and the stored analysis of a Stabilize node (node data).
//!
//! Points and lines are stored in normalised image coordinates of the reference image: `[x / width, y / height]`
//! with the origin at the top left, so the data does not depend on the preview size. The tracking itself
//! lives in `rawgraph_fx::stabilize`. The analysis (one pose per image, in units of the long side, so it
//! applies to the preview and to the full-resolution export alike) is run by `rawgraph_engine::analyze_stabilize`
//! as an explicit job and kept here, in the project.

use serde::{Deserialize, Serialize};

use crate::graph::ImageId;

/// Most points and lines one node accepts.
pub const MAX_TRACK_POINTS: usize = 500;
pub const MAX_TRACK_LINES: usize = 32;
/// Most images a stored analysis may hold (a sanity limit for hand-edited files).
pub const MAX_ANALYSED_FRAMES: usize = 200_000;
/// Most findings a stored analysis keeps.
pub const MAX_ANALYSIS_NOTES: usize = 64;

/// 64-bit FNV-1a: a hash whose values do not change between runs and Rust versions (the fingerprints stored
/// with an analysis must survive a restart).
#[derive(Clone, Copy, Debug)]
pub struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl std::hash::Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}

/// Shortest guide line (normalised units).
pub const MIN_LINE_LENGTH: f32 = 1e-4;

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

/// Pose of one image: `p -> scale * R(rot) * p + t` from the image to the reference ("world"), in units of the
/// long side of the picture (see `rawgraph_fx::stabilize::Sim`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnalysedPose {
    pub tx: f64,
    pub ty: f64,
    pub rot: f64,
    pub scale: f64,
}

impl AnalysedPose {
    pub const IDENTITY: AnalysedPose = AnalysedPose { tx: 0.0, ty: 0.0, rot: 0.0, scale: 1.0 };

    pub fn is_finite(&self) -> bool {
        self.tx.is_finite() && self.ty.is_finite() && self.rot.is_finite() && self.scale.is_finite() && self.scale > 0.0
    }
}

fn yes() -> bool {
    true
}

/// What the analysis found out about one image.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnalysedFrame {
    pub image: ImageId,
    pub pose: AnalysedPose,
    /// 0..1: how far the pose can be trusted.
    pub confidence: f32,
    /// False when the registration against the neighbour failed (the pose was carried over).
    #[serde(default = "yes")]
    pub registered: bool,
    /// The image could not be used (unreadable, other shape): it keeps the pose of its predecessor.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
}

/// The stored result of the analysis job of a Stabilize node.
///
/// `inputs` identifies everything the result was computed from (image list, what the images look like
/// at the node's input, registration settings, points and lines); the node compares it with the current
/// value and treats a mismatch as out of date. A job that was stopped leaves `complete == false`: `frames`
/// then holds the images done so far with their raw poses (relative to the first usable image), and the job
/// can continue from there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StabilizeAnalysis {
    pub inputs: u64,
    pub complete: bool,
    /// Width over height of the pictures.
    pub aspect: f64,
    pub frames: Vec<AnalysedFrame>,
    /// Index into `frames` of the image the registration was anchored to (resuming a partial result).
    #[serde(default)]
    pub anchor: usize,
    /// Human readable findings.
    #[serde(default)]
    pub notes: Vec<String>,
    /// Content hash of everything the plan is computed from; set by [`StabilizeAnalysis::seal`].
    #[serde(default)]
    pub digest: u64,
}

impl StabilizeAnalysis {
    pub fn new(inputs: u64) -> Self {
        StabilizeAnalysis { inputs, complete: false, aspect: 0.0, frames: Vec::new(), anchor: 0, notes: Vec::new(), digest: 0 }
    }

    fn compute_digest(&self) -> u64 {
        use std::hash::Hasher;
        let mut h = Fnv::default();
        h.write_u64(self.inputs);
        h.write_u8(u8::from(self.complete));
        h.write_u64(self.aspect.to_bits());
        h.write_usize(self.frames.len());
        for f in &self.frames {
            h.write_u64(f.image.0);
            for v in [f.pose.tx, f.pose.ty, f.pose.rot, f.pose.scale] {
                h.write_u64(v.to_bits());
            }
            h.write_u32(f.confidence.to_bits());
            h.write_u8(u8::from(f.registered) | u8::from(f.skipped) << 1);
        }
        h.finish()
    }

    /// Fills in `digest` (call after the last change of the poses).
    pub fn seal(&mut self) {
        self.digest = self.compute_digest();
    }

    /// Number of images the analysis could not use.
    pub fn skipped(&self) -> usize {
        self.frames.iter().filter(|f| f.skipped).count()
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.frames.len() > MAX_ANALYSED_FRAMES {
            return Err(format!("{} analysed images exceed the limit of {MAX_ANALYSED_FRAMES}", self.frames.len()));
        }
        if self.notes.len() > MAX_ANALYSIS_NOTES {
            return Err("too many analysis notes".into());
        }
        if !self.aspect.is_finite() || self.aspect < 0.0 {
            return Err("the analysis has an invalid aspect ratio".into());
        }
        if !self.frames.iter().all(|f| f.pose.is_finite() && f.confidence.is_finite()) {
            return Err("the analysis holds a pose that is not finite".into());
        }
        Ok(())
    }
}

/// The points and lines of one Stabilize node plus the image they were set in, and its stored analysis.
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
    /// The stored result of the analysis job (`None` until it has run).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<StabilizeAnalysis>,
}

impl TrackSet {
    pub fn new(reference: Option<ImageId>) -> Self {
        TrackSet { reference, ..Default::default() }
    }

    fn take_id(&mut self) -> u32 {
        let used = self.points.iter().map(|p| p.id).chain(self.lines.iter().map(|l| l.id)).max().map_or(0, |m| m.saturating_add(1));
        let id = self.next_id.max(used);
        self.next_id = id.saturating_add(1);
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
        if !ok || self.lines.len() >= MAX_TRACK_LINES || (a[0] - b[0]).hypot(a[1] - b[1]) < MIN_LINE_LENGTH {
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

    /// Checks the limits, that ids are unique, that every coordinate is finite and (roughly) inside the picture
    /// and that no line is degenerate.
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
        if self.lines.iter().any(|l| (l.a[0] - l.b[0]).hypot(l.a[1] - l.b[1]) < MIN_LINE_LENGTH) {
            return Err("a guide line has no length".into());
        }
        let mut ids: Vec<u32> = self.points.iter().map(|p| p.id).chain(self.lines.iter().map(|l| l.id)).collect();
        ids.sort_unstable();
        if ids.windows(2).any(|w| w[0] == w[1]) {
            return Err("two points or lines share an id".into());
        }
        if let Some(a) = &self.analysis {
            a.validate()?;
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
    fn validate_rejects_duplicate_ids_empty_lines_and_bad_analyses() {
        let mut t = TrackSet::new(None);
        t.add_point([0.5, 0.5]).unwrap();
        t.add_line([0.1, 0.5], [0.9, 0.5], LineKind::Free).unwrap();
        assert!(t.validate().is_ok());
        let mut dup = t.clone();
        dup.lines[0].id = dup.points[0].id;
        assert!(dup.validate().is_err());
        let mut flat = t.clone();
        flat.lines[0].b = flat.lines[0].a;
        assert!(flat.validate().is_err());
        let mut a = StabilizeAnalysis::new(7);
        a.frames.push(AnalysedFrame { image: ImageId(1), pose: AnalysedPose::IDENTITY, confidence: 1.0, registered: true, skipped: false });
        a.seal();
        let mut ok = t.clone();
        ok.analysis = Some(a.clone());
        assert!(ok.validate().is_ok());
        a.frames[0].pose.scale = 0.0;
        t.analysis = Some(a);
        assert!(t.validate().is_err());
        // The id counter saturates instead of overflowing.
        let mut last = TrackSet::new(None);
        last.points.push(TrackPoint { id: u32::MAX, pos: [0.5, 0.5] });
        assert!(last.add_point([0.4, 0.4]).is_some());
    }

    #[test]
    fn analysis_round_trips_and_the_digest_follows_the_poses() {
        let mut a = StabilizeAnalysis::new(42);
        a.complete = true;
        a.aspect = 1.5;
        for i in 0..3u64 {
            a.frames.push(AnalysedFrame { image: ImageId(i + 1), pose: AnalysedPose { tx: 0.01 * i as f64, ty: 0.0, rot: 0.001, scale: 1.0 }, confidence: 0.9, registered: true, skipped: i == 2 });
        }
        a.seal();
        let mut t = TrackSet::new(None);
        t.analysis = Some(a.clone());
        let json = serde_json::to_string(&t).unwrap();
        let back: TrackSet = serde_json::from_str(&json).unwrap();
        assert_eq!(back, t);
        assert_eq!(back.analysis.as_ref().unwrap().skipped(), 1);
        let mut b = a.clone();
        b.frames[1].pose.tx += 1e-9;
        b.seal();
        assert_ne!(a.digest, b.digest);
        // A project from before the analysis existed loads without it.
        let old: TrackSet = serde_json::from_str(r#"{"points":[],"lines":[]}"#).unwrap();
        assert!(old.analysis.is_none());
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
