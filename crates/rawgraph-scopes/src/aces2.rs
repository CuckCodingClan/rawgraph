//! ACES 2.0 Output Transform (SDR), forward and inverse, ported from OpenColorIO
//! (`src/OpenColorIO/ops/fixedfunction/ACES2/Transform.cpp`, `Common.h`, and the drivers in
//! `FixedFunctionOpCPU.cpp`, `Renderer_ACES_OutputTransform20`; built-in parameters from
//! `transforms/builtins/ACES.cpp`, `ACES2_OUTPUT::Generate_output_transform`).
//!
//! Input is scene-linear ACEScg (AP1); the core works on AP0 like OCIO's built-in, so the
//! input is clamped in AP1 to 0..8*r_hit (forward limit), converted to AP0 (same white, no
//! adaptation), rendered and clamped to 0..peak/100. Output is linear RGB of the limiting
//! primaries with 1.0 = peak white (Rec.709 at 100 nits: sRGB-D65 display light).
//! Per-pixel maths is `f32` as in OCIO; the parameter derivation is done in `f64` and
//! rounded once. Tables (hue, cusp, reach, upper hull gamma) are built once per target.
//!
//! Mapping to the C++ names: `init_jmh_params` = `init_JMhParams`, `rgb_to_aab` /
//! `aab_to_jmh` / `jmh_to_aab` / `aab_to_rgb` = same names, `tonescale_*` = `tonescale_*`,
//! `chroma_compress_*`, `gamut_compress_*`, `ToneScale::new` = `init_ToneScaleParams`,
//! `Tables::new` = `init_GamutCompressParams` + `make_*` table builders.

use rawgraph_core::color::{invert, mul, mul_vec, rgb_to_xyz, Mat3, ACES_WHITE_XY, D65_XY};

type F3 = [f32; 3];
type M33 = [[f32; 3]; 3];
/// Primaries (R, G, B xy) and white xy.
pub type Primaries = ([(f64, f64); 3], (f64, f64));

pub const AP0: Primaries = ([(0.7347, 0.2653), (0.0, 1.0), (0.0001, -0.0770)], ACES_WHITE_XY);
pub const AP1: Primaries = ([(0.713, 0.293), (0.165, 0.830), (0.128, 0.044)], ACES_WHITE_XY);
pub const REC709: Primaries = ([(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)], D65_XY);
pub const P3_D65: Primaries = ([(0.68, 0.32), (0.265, 0.69), (0.15, 0.06)], D65_XY);
/// CAM16 primaries as defined in OCIO `Common.h` (namespace CAM16).
const CAM16: Primaries = ([(0.8336, 0.1735), (2.3854, -1.4659), (0.087, -0.125)], (0.333, 0.333));

const PI: f32 = 3.14159265358979;
const HUE_LIMIT: f32 = 360.0;
const REF_LUM: f32 = 100.0;
const L_A: f64 = 100.0;
const Y_B: f64 = 20.0;
const SURROUND: [f64; 3] = [0.9, 0.59, 0.9];
const J_SCALE: f32 = 100.0;
const CAM_NL_OFFSET: f64 = 0.2713 * 100.0;
const CAM_NL_SCALE: f64 = 4.0 * 100.0;
const CHROMA_COMPRESS: f32 = 2.4;
const CHROMA_COMPRESS_FACT: f32 = 3.3;
const CHROMA_EXPAND: f32 = 1.3;
const CHROMA_EXPAND_FACT: f32 = 0.69;
const CHROMA_EXPAND_THR: f32 = 0.5;
const SMOOTH_CUSPS: f32 = 0.12;
const SMOOTH_M: f32 = 0.27;
const CUSP_MID_BLEND: f32 = 1.3;
const FOCUS_GAIN_BLEND: f32 = 0.3;
const FOCUS_DISTANCE: f32 = 1.35;
const FOCUS_DISTANCE_SCALING: f32 = 1.75;
const COMPRESSION_THRESHOLD: f32 = 0.75;
const GAMMA_MIN: f32 = 0.0;
const GAMMA_MAX: f32 = 5.0;
const GAMMA_SEARCH_STEP: f32 = 0.4;
const GAMMA_ACCURACY: f32 = 1e-5;
const CORNERS: usize = 6;
const TOTAL_CORNERS: usize = CORNERS + 2;
const REACH_CUSP_TOLERANCE: f32 = 1e-3;
const DISPLAY_CUSP_TOLERANCE: f32 = 1e-7;
/// Tables: 1 lower wrap entry, 360 nominal (1 degree), 2 upper wrap entries.
const NOMINAL: usize = 360;
const TABLE: usize = NOMINAL + 3;
const UPPER_WRAP: usize = NOMINAL + 1;

fn m32(m: &Mat3) -> M33 {
    std::array::from_fn(|r| std::array::from_fn(|c| m[r][c] as f32))
}

fn mv(m: &M33, v: F3) -> F3 {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn xyz_of(p: &Primaries) -> Mat3 {
    rgb_to_xyz(p.0, p.1)
}

/// `init_JMhParams` result: all matrices already combined (`RGB_to_CAM16_c` etc.).
#[derive(Clone, Debug)]
pub struct JMhParams {
    rgb_to_cam16_c: M33,
    cam16_c_to_rgb: M33,
    cone_to_aab: M33,
    aab_to_cone: M33,
    f_l_n: f32,
    cz: f32,
    inv_cz: f32,
    a_w_j: f32,
    inv_a_w_j: f32,
}

fn cone_fwd64(rc: f64) -> f64 {
    let f = rc.powf(0.42);
    f / (CAM_NL_OFFSET + f)
}

fn model_gamma() -> f64 {
    SURROUND[1] * (1.48 + (Y_B / 100.0).sqrt())
}

fn diag_mul(d: [f64; 3], m: &Mat3) -> Mat3 {
    std::array::from_fn(|r| std::array::from_fn(|c| d[r] * m[r][c]))
}

/// `init_JMhParams`.
pub fn init_jmh_params(prims: &Primaries) -> JMhParams {
    let base: Mat3 = [
        [2.0, 1.0, 1.0 / 20.0],
        [1.0, -12.0 / 11.0, 1.0 / 11.0],
        [1.0 / 9.0, 1.0 / 9.0, -2.0 / 9.0],
    ];
    let matrix_16 = invert(&xyz_of(&CAM16));
    let rgb_to_xyz_m = xyz_of(prims);
    let xyz_w = mul_vec(&rgb_to_xyz_m, [100.0; 3]);
    let y_w = xyz_w[1];
    let rgb_w = mul_vec(&matrix_16, xyz_w);
    let k = 1.0 / (5.0 * L_A + 1.0);
    let k4 = k * k * k * k;
    let f_l = 0.2 * k4 * (5.0 * L_A) + 0.1 * (1.0 - k4).powi(2) * (5.0 * L_A).powf(1.0 / 3.0);
    let f_l_n = f_l / 100.0;
    let cz = model_gamma();
    let d_rgb = [0, 1, 2].map(|i| f_l_n * y_w / rgb_w[i]);
    let rgb_aw = [0, 1, 2].map(|i| cone_fwd64(d_rgb[i] * rgb_w[i]));
    let cone_resp: Mat3 = std::array::from_fn(|r| std::array::from_fn(|c| CAM_NL_SCALE * base[r][c]));
    let a_w = cone_resp[0][0] * rgb_aw[0] + cone_resp[0][1] * rgb_aw[1] + cone_resp[0][2] * rgb_aw[2];
    let a_w_j = cone_fwd64(f_l);
    let rgb_to_cam16: Mat3 = {
        let m = mul(&matrix_16, &rgb_to_xyz_m);
        std::array::from_fn(|r| std::array::from_fn(|c| m[r][c] * 100.0))
    };
    let rgb_to_cam16_c = diag_mul(d_rgb, &rgb_to_cam16);
    let cone_to_aab: Mat3 = std::array::from_fn(|r| {
        std::array::from_fn(|c| {
            if r == 0 { cone_resp[r][c] / a_w } else { cone_resp[r][c] * 43.0 * SURROUND[2] }
        })
    });
    JMhParams {
        rgb_to_cam16_c: m32(&rgb_to_cam16_c),
        cam16_c_to_rgb: m32(&invert(&rgb_to_cam16_c)),
        cone_to_aab: m32(&cone_to_aab),
        aab_to_cone: m32(&invert(&cone_to_aab)),
        f_l_n: f_l_n as f32,
        cz: cz as f32,
        inv_cz: (1.0 / cz) as f32,
        a_w_j: a_w_j as f32,
        inv_a_w_j: (1.0 / a_w_j) as f32,
    }
}

fn cone_c_fwd(rc: f32) -> f32 {
    let f = rc.powf(0.42);
    f / (CAM_NL_OFFSET as f32 + f)
}
fn cone_c_inv(ra: f32) -> f32 {
    let lim = ra.min(0.99);
    let f = (CAM_NL_OFFSET as f32 * lim) / (1.0 - lim);
    f.powf(1.0 / 0.42)
}
fn cone_fwd(v: f32) -> f32 {
    cone_c_fwd(v.abs()).copysign(v)
}
fn cone_inv(v: f32) -> f32 {
    cone_c_inv(v.abs()).copysign(v)
}
fn a_to_j(a: f32, cz: f32) -> f32 {
    J_SCALE * a.powf(cz)
}
fn j_to_a(j: f32, inv_cz: f32) -> f32 {
    (j * (1.0 / J_SCALE)).powf(inv_cz)
}
fn a_to_y(a: f32, p: &JMhParams) -> f32 {
    cone_c_inv(p.a_w_j * a) / p.f_l_n
}
fn j_to_y(j: f32, p: &JMhParams) -> f32 {
    a_to_y(j_to_a(j, p.inv_cz), p)
}
fn y_to_j_abs(y: f32, p: &JMhParams) -> f32 {
    a_to_j(cone_c_fwd(y * p.f_l_n) * p.inv_a_w_j, p.cz)
}
/// `Y_to_J` (sign preserving, `std::copysign`).
pub fn y_to_j(y: f32, p: &JMhParams) -> f32 {
    y_to_j_abs(y.abs(), p).copysign(y)
}

fn wrap_hue(y: f32) -> f32 {
    if y < 0.0 { y + HUE_LIMIT } else { y }
}

pub fn rgb_to_aab(rgb: F3, p: &JMhParams) -> F3 {
    let m = mv(&p.rgb_to_cam16_c, rgb);
    mv(&p.cone_to_aab, m.map(cone_fwd))
}
pub fn aab_to_jmh(aab: F3, p: &JMhParams) -> F3 {
    if aab[0] <= 0.0 {
        return [0.0; 3];
    }
    let j = a_to_j(aab[0], p.cz);
    let m = (aab[1] * aab[1] + aab[2] * aab[2]).sqrt();
    [j, m, wrap_hue(180.0 * aab[2].atan2(aab[1]) / PI)]
}
pub fn rgb_to_jmh(rgb: F3, p: &JMhParams) -> F3 {
    aab_to_jmh(rgb_to_aab(rgb, p), p)
}
fn jmh_to_aab_cs(jmh: F3, cos_hr: f32, sin_hr: f32, p: &JMhParams) -> F3 {
    [j_to_a(jmh[0], p.inv_cz), jmh[1] * cos_hr, jmh[1] * sin_hr]
}
pub fn jmh_to_aab(jmh: F3, p: &JMhParams) -> F3 {
    let hr = PI * jmh[2] / 180.0;
    jmh_to_aab_cs(jmh, hr.cos(), hr.sin(), p)
}
pub fn aab_to_rgb(aab: F3, p: &JMhParams) -> F3 {
    let ra = mv(&p.aab_to_cone, aab);
    mv(&p.cam16_c_to_rgb, ra.map(cone_inv))
}
pub fn jmh_to_rgb(jmh: F3, p: &JMhParams) -> F3 {
    aab_to_rgb(jmh_to_aab(jmh, p), p)
}
