//! Image stabilisation: registration of the frames of a sequence, tracking points and guide lines,
//! path smoothing, a uniform crop and the warp.
//!
//! All transforms are similarities in normalised units: a point `(x, y)` of a `w` x `h` picture is
//! `((x + 0.5 - w/2) / L, (y + 0.5 - h/2) / L)` with `L = max(w, h)`, so a track found on a 1024 px
//! analysis picture applies unchanged to the preview and to the full-resolution export.

// Numeric kernels index several buffers by one counter throughout.
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]

mod coarse;
mod features;
mod fft;
mod gray;
mod lk;
mod path;
mod register;
mod track;
mod warp;

pub use features::{detect_corners, fit_similarity, ransac_similarity};
pub use gray::{Gray, Pyramid, Roi, SmallGray, ANALYSIS_SIZE};
pub use path::{corrections, plan_crop, smooth, smooth_poses, Crop, CropPlan, PathMode, SmoothFilter, MIN_CROP};
pub use register::{register, Frame, Reg, RegOptions};
pub use track::{analyze, frame_of, small_of, Analysis, FrameResult, LineResult, PointResult, Tracker, MIN_NCC, MIN_TRACK_CONF};
pub use warp::{crop_size, warp, Edge, Interp};

/// `p -> scale * R(rot) * p + t` in normalised units (see the module note).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sim {
    pub tx: f64,
    pub ty: f64,
    /// Radians, `R(r) = [[cos r, -sin r], [sin r, cos r]]` with y pointing down.
    pub rot: f64,
    pub scale: f64,
}

impl Sim {
    pub const IDENTITY: Sim = Sim { tx: 0.0, ty: 0.0, rot: 0.0, scale: 1.0 };

    pub fn apply(&self, p: [f64; 2]) -> [f64; 2] {
        let (c, s) = (self.rot.cos(), self.rot.sin());
        [self.scale * (c * p[0] - s * p[1]) + self.tx, self.scale * (s * p[0] + c * p[1]) + self.ty]
    }

    /// `self` after `other`: `self.compose(other).apply(p) == self.apply(other.apply(p))`.
    pub fn compose(&self, other: &Sim) -> Sim {
        let t = Sim { tx: 0.0, ty: 0.0, ..*self }.apply([other.tx, other.ty]);
        Sim { tx: t[0] + self.tx, ty: t[1] + self.ty, rot: self.rot + other.rot, scale: self.scale * other.scale }
    }

    pub fn inverse(&self) -> Sim {
        let s = 1.0 / self.scale;
        let r = Sim { tx: 0.0, ty: 0.0, rot: -self.rot, scale: s };
        let t = r.apply([self.tx, self.ty]);
        Sim { tx: -t[0], ty: -t[1], rot: -self.rot, scale: s }
    }

    pub fn is_finite(&self) -> bool {
        self.tx.is_finite() && self.ty.is_finite() && self.rot.is_finite() && self.scale.is_finite() && self.scale > 0.0
    }
}

#[cfg(test)]
mod tests;
