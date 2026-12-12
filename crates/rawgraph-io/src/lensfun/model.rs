//! Data model of the lensfun database (the subset RawGraph uses).

/// A camera body: `maker` + `model` (+ the localised model names), its lens mount and crop factor.
#[derive(Clone, Debug, PartialEq)]
pub struct Camera {
    pub maker: String,
    /// Every `<model>` element, the lang-less one first.
    pub models: Vec<String>,
    pub mount: String,
    pub crop: f64,
}

/// `<distortion>`: `Rd = f(Ru)` of the calibration, see [`crate::lensfun::convert`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DistModel {
    /// `Rd = Ru (1 - k1 + k1 Ru^2)`.
    Poly3 { k1: f64 },
    /// `Rd = Ru (1 + k1 Ru^2 + k2 Ru^4)`.
    Poly5 { k1: f64, k2: f64 },
    /// `Rd = Ru (a Ru^3 + b Ru^2 + c Ru + 1 - a - b - c)`.
    PtLens { a: f64, b: f64, c: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Distortion {
    pub focal: f64,
    /// `real-focal` attribute: the true focal length when it differs from the nominal one.
    pub real_focal: Option<f64>,
    pub model: DistModel,
}

/// `<tca>`: red and blue channel against green.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TcaModel {
    /// `Rd = Ru k`.
    Linear { kr: f64, kb: f64 },
    /// `Rd = Ru (b Ru^2 + c Ru + v)`.
    Poly3 { vr: f64, vb: f64, cr: f64, cb: f64, br: f64, bb: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tca {
    pub focal: f64,
    pub model: TcaModel,
}

/// `<vignetting model="pa">`: gain `1 + k1 r^2 + k2 r^4 + k3 r^6`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vignetting {
    pub focal: f64,
    pub aperture: f64,
    pub distance: f64,
    pub k: [f64; 3],
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Calibration {
    pub distortion: Vec<Distortion>,
    pub tca: Vec<Tca>,
    pub vignetting: Vec<Vignetting>,
}

/// A lens entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Lens {
    pub maker: String,
    /// Every `<model>` element (all language variants), the lang-less one first.
    pub models: Vec<String>,
    /// Every `<mount>` element.
    pub mounts: Vec<String>,
    /// Crop factor the calibration was made with.
    pub crop: f64,
    /// Width / height of the calibration frame (`<aspect-ratio>`, default 3:2).
    pub aspect: f64,
    pub calib: Calibration,
}

/// A lens mount and the mounts whose lenses fit it (adapters).
#[derive(Clone, Debug, PartialEq)]
pub struct Mount {
    pub name: String,
    pub compat: Vec<String>,
}

/// The parsed database.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Database {
    pub mounts: Vec<Mount>,
    pub cameras: Vec<Camera>,
    pub lenses: Vec<Lens>,
}

impl Database {
    /// Whether a lens of mount `lens_mount` can be used on a body of mount `body_mount`: the same
    /// mount, or one the body's `<compat>` list names.
    pub fn mount_fits(&self, body_mount: &str, lens_mount: &str) -> bool {
        body_mount.eq_ignore_ascii_case(lens_mount)
            || self
                .mounts
                .iter()
                .filter(|m| m.name.eq_ignore_ascii_case(body_mount))
                .any(|m| m.compat.iter().any(|c| c.eq_ignore_ascii_case(lens_mount)))
    }
}
