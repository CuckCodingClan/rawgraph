//! Lens profile data (DNG opcodes) that a Lens Correction node in Auto mode applies.

use serde::{Deserialize, Serialize};

/// Choices of the Lens Correction `mode` parameter. New modes are appended: a saved index keeps its
/// meaning (1 = the DNG's own profile, 2 = the lensfun database profile).
pub const LENS_MODES: [&str; 3] = ["Manual", "Auto (DNG)", "Profile (lensfun)"];

/// Value of the `mode` parameter that selects the lensfun profile.
pub const LENS_MODE_PROFILE: usize = 2;

/// DNG WarpRectilinear: one plane (all channels) or three (R, G, B); per plane
/// `kr0, kr1, kr2, kr3` (radial) and `kt0, kt1` (tangential). `center` is the
/// optical centre as a fraction of the image (0.5, 0.5 = middle).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WarpRectilinear {
    pub planes: Vec<[f64; 6]>,
    pub center: [f64; 2],
}

/// DNG FixVignetteRadial: gain `1 + k0 r^2 + k1 r^4 + k2 r^6 + k3 r^8 + k4 r^10`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VignetteRadial {
    pub k: [f64; 5],
    pub center: [f64; 2],
}

/// What a file knows about its lens, in the upright image frame.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LensProfile {
    pub warp: Option<WarpRectilinear>,
    pub vignette: Option<VignetteRadial>,
}

/// A lens profile from the lensfun database, already converted to the engine's frame (see
/// `rawgraph_io::lensfun::convert` for the derivation). Every radius `r` here is the distance from the
/// image centre divided by the half diagonal of the image (1 = corner), so the numbers do not depend
/// on the picture size, the crop of the sensor or the calibration frame; the conversion has folded
/// lensfun's Hugin units, the calibration crop factor and the `d` normalisation of lensfun's
/// `rescale_polynomial_coefficients` into the coefficients.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LensfunProfile {
    /// Distortion: the output pixel at radius `r` takes its colour from radius `r * f(r)` with
    /// `f(r) = c0 + c1 r + c2 r^2 + c3 r^3 + c4 r^4` (green channel).
    pub distortion: Option<[f64; 5]>,
    /// Lateral chromatic aberration `[red, blue]`: the red / blue channel is taken from radius
    /// `r_g * (t0 + t1 r_g + t2 r_g^2)`, where `r_g` is the radius the green channel is taken from.
    pub tca: Option<[[f64; 3]; 2]>,
    /// Vignetting: RGB is multiplied by `1 / (1 + k0 r^2 + k1 r^4 + k2 r^6)`.
    pub vignette: Option<[f64; 3]>,
}

impl LensfunProfile {
    /// True when the profile corrects nothing.
    pub fn is_empty(&self) -> bool {
        self.distortion.is_none() && self.tca.is_none() && self.vignette.is_none()
    }
}
