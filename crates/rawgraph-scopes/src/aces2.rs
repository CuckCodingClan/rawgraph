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
// Kept as a line-by-line port of OCIO (index loops, its argument lists) so it can be diffed
// against upstream; the clippy style lints that would reshape it are allowed for this file.
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]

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

const PI: f32 = std::f32::consts::PI;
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

/// `ToneScaleParams` / `init_ToneScaleParams`.
#[derive(Clone, Debug)]
pub struct ToneScale {
    n: f32,
    n_r: f32,
    g: f32,
    t_1: f32,
    c_t: f32,
    s_2: f32,
    m_2: f32,
    pub forward_limit: f32,
    inverse_limit: f32,
    log_peak: f32,
}

impl ToneScale {
    pub fn new(peak: f32) -> Self {
        let n = peak;
        let (n_r, g, c, c_d, w_g, t_1) = (100.0f32, 1.15f32, 0.18f32, 10.013f32, 0.14f32, 0.04f32);
        let (r_hit_min, r_hit_max) = (128.0f32, 896.0f32);
        let r_hit = r_hit_min + (r_hit_max - r_hit_min) * ((n / n_r).ln() / (10000.0f32 / 100.0).ln());
        let m_0 = n / n_r;
        let m_1 = 0.5 * (m_0 + (m_0 * (m_0 + 4.0 * t_1)).sqrt());
        let u = ((r_hit / m_1) / ((r_hit / m_1) + 1.0)).powf(g);
        let m = m_1 / u;
        let w_i = (n / 100.0).ln() / 2.0f32.ln();
        let c_t = c_d / n_r * (1.0 + w_i * w_g);
        let g_ip = 0.5 * (c_t + (c_t * (c_t + 4.0 * t_1)).sqrt());
        let g_ipp2 = -(m_1 * (g_ip / m).powf(1.0 / g)) / ((g_ip / m).powf(1.0 / g) - 1.0);
        let w_2 = c / g_ipp2;
        let s_2 = w_2 * m_1 * REF_LUM;
        let u_2 = ((r_hit / m_1) / ((r_hit / m_1) + w_2)).powf(g);
        let m_2 = m_1 / u_2;
        Self {
            n,
            n_r,
            g,
            t_1,
            c_t,
            s_2,
            m_2,
            forward_limit: 8.0 * r_hit,
            inverse_limit: n / (u_2 * n_r),
            log_peak: (n / n_r).log10(),
        }
    }

    fn fwd(&self, y: f32) -> f32 {
        let f = self.m_2 * (y / (y + self.s_2)).powf(self.g);
        (f * f / (f + self.t_1)).max(0.0) * self.n_r
    }
    fn inv(&self, y: f32) -> f32 {
        let z = (y / REF_LUM).min(self.inverse_limit).max(0.0);
        let f = (z + (z * (4.0 * self.t_1 + z)).sqrt()) / 2.0;
        self.s_2 / ((self.m_2 / f).powf(1.0 / self.g) - 1.0)
    }
}

pub fn tonescale_fwd(j: f32, p: &JMhParams, t: &ToneScale) -> f32 {
    y_to_j_abs(t.fwd(j_to_y(j.abs(), p)), p).copysign(j)
}
pub fn tonescale_inv(j: f32, p: &JMhParams, t: &ToneScale) -> f32 {
    y_to_j_abs(t.inv(j_to_y(j.abs(), p)), p).copysign(j)
}
pub fn tonescale_a_to_j_fwd(a: f32, p: &JMhParams, t: &ToneScale) -> f32 {
    y_to_j_abs(t.fwd(a_to_y(a, p)), p).copysign(a)
}

/// `ChromaCompressParams`.
#[derive(Clone, Debug)]
struct ChromaParams {
    sat: f32,
    sat_thr: f32,
    compr: f32,
    scale: f32,
}

fn init_chroma(peak: f32, t: &ToneScale) -> ChromaParams {
    ChromaParams {
        compr: CHROMA_COMPRESS + CHROMA_COMPRESS * CHROMA_COMPRESS_FACT * t.log_peak,
        sat: (CHROMA_EXPAND - CHROMA_EXPAND * CHROMA_EXPAND_FACT * t.log_peak).max(0.2),
        sat_thr: CHROMA_EXPAND_THR / t.n,
        scale: (0.03379 * peak).powf(0.30596) - 0.45135,
    }
}

pub fn chroma_compress_norm(cos1: f32, sin1: f32, scale: f32) -> f32 {
    let cos2 = 2.0 * cos1 * cos1 - 1.0;
    let sin2 = 2.0 * cos1 * sin1;
    let cos3 = 4.0 * cos1 * cos1 * cos1 - 3.0 * cos1;
    let sin3 = 3.0 * sin1 - 4.0 * sin1 * sin1 * sin1;
    let m = 11.34072 * cos1 + 16.46899 * cos2 + 7.88380 * cos3 + 14.66441 * sin1 - 6.37224 * sin2
        + 9.19364 * sin3
        + 77.12896;
    m * scale
}

fn toe_fwd(x: f32, limit: f32, k1_in: f32, k2_in: f32) -> f32 {
    if x > limit {
        return x;
    }
    let k2 = k2_in.max(0.001);
    let k1 = (k1_in * k1_in + k2 * k2).sqrt();
    let k3 = (limit + k1) / (limit + k2);
    let minus_b = k3 * x - k1;
    let minus_ac = k2 * k3 * x;
    0.5 * (minus_b + (minus_b * minus_b + 4.0 * minus_ac).sqrt())
}
fn toe_inv(x: f32, limit: f32, k1_in: f32, k2_in: f32) -> f32 {
    if x > limit {
        return x;
    }
    let k2 = k2_in.max(0.001);
    let k1 = (k1_in * k1_in + k2 * k2).sqrt();
    let k3 = (limit + k1) / (limit + k2);
    (x * x + k1 * x) / (k3 * (x + k2))
}

/// `ResolvedSharedCompressionParameters`.
#[derive(Clone, Copy)]
struct Resolved {
    limit_j_max: f32,
    model_gamma_inv: f32,
    reach_max_m: f32,
}

fn chroma_compress_fwd(jmh: F3, j_ts: f32, mnorm: f32, pr: &Resolved, pc: &ChromaParams) -> F3 {
    let [j, m, h] = jmh;
    let mut m_cp = m;
    if m != 0.0 {
        let nj = j_ts / pr.limit_j_max;
        let snj = (1.0 - nj).max(0.0);
        let limit = nj.powf(pr.model_gamma_inv) * pr.reach_max_m / mnorm;
        m_cp = m * (j_ts / j).powf(pr.model_gamma_inv);
        m_cp /= mnorm;
        m_cp = limit - toe_fwd(limit - m_cp, limit - 0.001, snj * pc.sat, (nj * nj + pc.sat_thr).sqrt());
        m_cp = toe_fwd(m_cp, limit, nj * pc.compr, snj);
        m_cp *= mnorm;
    }
    [j_ts, m_cp, h]
}

fn chroma_compress_inv(jmh: F3, j: f32, mnorm: f32, pr: &Resolved, pc: &ChromaParams) -> F3 {
    let [j_ts, m_cp, h] = jmh;
    let mut m = m_cp;
    if m_cp != 0.0 {
        let nj = j_ts / pr.limit_j_max;
        let snj = (1.0 - nj).max(0.0);
        let limit = nj.powf(pr.model_gamma_inv) * pr.reach_max_m / mnorm;
        m = m_cp / mnorm;
        m = toe_inv(m, limit, nj * pc.compr, snj);
        m = limit - toe_inv(limit - m, limit - 0.001, snj * pc.sat, (nj * nj + pc.sat_thr).sqrt());
        m *= mnorm;
        m *= (j_ts / j).powf(-pr.model_gamma_inv);
    }
    [j, m, h]
}

// ---- tables ------------------------------------------------------------------------------

fn lerpf(a: f32, b: f32, t: f32) -> f32 {
    a + t * (b - a)
}

fn unit_corner(i: usize) -> F3 {
    let f = |k: usize| if (i + k) % CORNERS < 3 { 1.0 } else { 0.0 };
    [f(1), f(5), f(3)]
}

fn scale3(s: f32, v: F3) -> F3 {
    v.map(|x| s * x)
}

/// `build_limiting_cusp_corners_tables`.
fn limiting_corners(p: &JMhParams, peak: f32) -> ([F3; TOTAL_CORNERS], [F3; TOTAL_CORNERS]) {
    let mut t_rgb = [[0.0; 3]; CORNERS];
    let mut t_jmh = [[0.0; 3]; CORNERS];
    let mut min_i = 0;
    for i in 0..CORNERS {
        t_rgb[i] = scale3(peak / REF_LUM, unit_corner(i));
        t_jmh[i] = rgb_to_jmh(t_rgb[i], p);
        if t_jmh[i][2] < t_jmh[min_i][2] {
            min_i = i;
        }
    }
    let mut rgb = [[0.0; 3]; TOTAL_CORNERS];
    let mut jmh = [[0.0; 3]; TOTAL_CORNERS];
    for i in 0..CORNERS {
        rgb[i + 1] = t_rgb[(i + min_i) % CORNERS];
        jmh[i + 1] = t_jmh[(i + min_i) % CORNERS];
    }
    rgb[0] = rgb[CORNERS];
    rgb[CORNERS + 1] = rgb[1];
    jmh[0] = jmh[CORNERS];
    jmh[CORNERS + 1] = jmh[1];
    jmh[0][2] -= HUE_LIMIT;
    jmh[CORNERS + 1][2] += HUE_LIMIT;
    (rgb, jmh)
}

/// `find_reach_corners_table`.
fn reach_corners(p: &JMhParams, limit_j: f32, max_source: f32) -> [F3; TOTAL_CORNERS] {
    let limit_a = j_to_a(limit_j, p.inv_cz);
    let mut t = [[0.0; 3]; CORNERS];
    let mut min_i = 0;
    for i in 0..CORNERS {
        let v = unit_corner(i);
        let (mut lower, mut upper) = (0.0f32, max_source);
        while upper - lower > REACH_CUSP_TOLERANCE {
            let test = (lower + upper) / 2.0;
            let a = rgb_to_aab(scale3(test, v), p)[0];
            if a < limit_a {
                lower = test;
            } else {
                upper = test;
            }
            if a == limit_a {
                break;
            }
        }
        t[i] = rgb_to_jmh(scale3(upper, v), p);
        if t[i][2] < t[min_i][2] {
            min_i = i;
        }
    }
    let mut jmh = [[0.0; 3]; TOTAL_CORNERS];
    for i in 0..CORNERS {
        jmh[i + 1] = t[(i + min_i) % CORNERS];
    }
    jmh[0] = jmh[CORNERS];
    jmh[CORNERS + 1] = jmh[1];
    jmh[0][2] -= HUE_LIMIT;
    jmh[CORNERS + 1][2] += HUE_LIMIT;
    jmh
}

/// `extract_sorted_cube_hues`: merge of two sorted hue lists; returns (hues, count).
fn sorted_hues(reach: &[F3; TOTAL_CORNERS], disp: &[F3; TOTAL_CORNERS]) -> ([f32; 12], usize) {
    let mut out = [0.0f32; 12];
    let (mut idx, mut ri, mut di) = (0, 1, 1);
    while ri < CORNERS + 1 || di < CORNERS + 1 {
        let (rh, dh) = (reach[ri.min(CORNERS + 1)][2], disp[di.min(CORNERS + 1)][2]);
        if ri > CORNERS {
            out[idx] = dh;
            di += 1;
        } else if di > CORNERS {
            out[idx] = rh;
            ri += 1;
        } else if rh == dh {
            out[idx] = rh;
            ri += 1;
            di += 1;
        } else if rh < dh {
            out[idx] = rh;
            ri += 1;
        } else {
            out[idx] = dh;
            di += 1;
        }
        idx += 1;
    }
    (out, idx)
}

fn hue_interval(samples: usize, lower: f32, upper: f32, t: &mut [f32; TABLE], base: usize) {
    let delta = (upper - lower) / samples as f32;
    for i in 0..samples {
        t[base + i] = lower + i as f32 * delta;
    }
}

/// `build_hue_table`.
fn build_hue_table(t: &mut [f32; TABLE], hues: &[f32; 12], unique: usize) {
    let ideal = NOMINAL as f32 / HUE_LIMIT;
    let mut counts = [0usize; 14];
    let mut last_idx = usize::MAX;
    let mut min_index = if hues[0] == 0.0 { 0 } else { 1 };
    for k in 0..unique {
        let mut nominal = ((hues[k] * ideal).round() as usize).max(min_index).min(NOMINAL - 1);
        if last_idx == nominal {
            if k > 1 && counts[k - 2] != counts[k - 1].wrapping_sub(1) {
                counts[k - 1] -= 1;
            } else {
                nominal += 1;
            }
        }
        counts[k] = nominal.min(NOMINAL - 1);
        last_idx = nominal;
        min_index = nominal;
    }
    let mut total = 0;
    let mut i = 0;
    hue_interval(counts[i], 0.0, hues[i], t, total + 1);
    total += counts[i];
    i += 1;
    while i != unique {
        let n = counts[i] - counts[i - 1];
        hue_interval(n, hues[i - 1], hues[i], t, total + 1);
        total += n;
        i += 1;
    }
    hue_interval(NOMINAL - total, hues[i - 1], HUE_LIMIT, t, total + 1);
    t[0] = t[NOMINAL] - HUE_LIMIT;
    t[UPPER_WRAP] = t[1] + HUE_LIMIT;
    t[UPPER_WRAP + 1] = t[2] + HUE_LIMIT;
}

/// `find_display_cusp_for_hue`; `previous` = (upper corner, t) of the last call.
fn display_cusp(hue: f32, rgb_c: &[F3; TOTAL_CORNERS], jmh_c: &[F3; TOTAL_CORNERS], p: &JMhParams, previous: &mut (usize, f32)) -> [f32; 2] {
    let mut upper_corner = 1;
    for i in 1..TOTAL_CORNERS {
        if jmh_c[i][2] > hue {
            upper_corner = i;
            break;
        }
    }
    let lower_corner = upper_corner - 1;
    if jmh_c[lower_corner][2] == hue {
        return [jmh_c[lower_corner][0], jmh_c[lower_corner][1]];
    }
    let (cl, cu) = (rgb_c[lower_corner], rgb_c[upper_corner]);
    let mut lower_t = if upper_corner == previous.0 { previous.1 } else { 0.0 };
    let mut upper_t = 1.0f32;
    let lerp3 = |t: f32| [lerpf(cl[0], cu[0], t), lerpf(cl[1], cu[1], t), lerpf(cl[2], cu[2], t)];
    while upper_t - lower_t > DISPLAY_CUSP_TOLERANCE {
        let s = (lower_t + upper_t) / 2.0;
        let jmh = rgb_to_jmh(lerp3(s), p);
        if jmh[2] < jmh_c[lower_corner][2] {
            upper_t = s;
        } else if jmh[2] >= jmh_c[upper_corner][2] {
            lower_t = s;
        } else if jmh[2] > hue {
            upper_t = s;
        } else {
            lower_t = s;
        }
    }
    let s = (lower_t + upper_t) / 2.0;
    let jmh = rgb_to_jmh(lerp3(s), p);
    *previous = (upper_corner, s);
    [jmh[0], jmh[1]]
}

/// `build_cusp_table`: rows (J, M, upper-hull gamma slot filled later).
fn build_cusp_table(hues: &[f32; TABLE], rgb_c: &[F3; TOTAL_CORNERS], jmh_c: &[F3; TOTAL_CORNERS], p: &JMhParams) -> [F3; TABLE] {
    let mut prev = (0usize, 0.0f32);
    let mut t = [[0.0f32; 3]; TABLE];
    for i in 1..UPPER_WRAP {
        let jm = display_cusp(hues[i], rgb_c, jmh_c, p, &mut prev);
        t[i] = [jm[0], jm[1] * (1.0 + SMOOTH_M * SMOOTH_CUSPS), hues[i]];
    }
    t[0] = [t[NOMINAL][0], t[NOMINAL][1], hues[0]];
    t[UPPER_WRAP] = [t[1][0], t[1][1], hues[UPPER_WRAP]];
    t[UPPER_WRAP + 1] = [t[2][0], t[2][1], hues[UPPER_WRAP + 1]];
    t
}

/// `make_reach_m_table`.
fn make_reach_m_table(p: &JMhParams, limit_j_max: f32) -> [f32; TABLE] {
    let mut t = [0.0f32; TABLE];
    for i in 0..NOMINAL {
        let hue = i as f32;
        let (search_range, search_max) = (50.0f32, 1300.0f32);
        let (mut low, mut high) = (0.0f32, search_range);
        let mut outside = false;
        let below_zero = |m: f32| jmh_to_rgb([limit_j_max, m, hue], p).iter().any(|v| *v < 0.0);
        while !outside && high < search_max {
            outside = below_zero(high);
            if !outside {
                low = high;
                high += search_range;
            }
        }
        while high - low > 1e-2 {
            let s = (high + low) / 2.0;
            if below_zero(s) {
                high = s;
            } else {
                low = s;
            }
        }
        t[i + 1] = high;
    }
    t[0] = t[NOMINAL];
    t[UPPER_WRAP] = t[1];
    t[UPPER_WRAP + 1] = t[2];
    t
}

fn reach_m_from_table(h: f32, rt: &[f32; TABLE]) -> f32 {
    let base = h as usize;
    let t = h - base as f32;
    let lo = (base + 1).min(UPPER_WRAP);
    lerpf(rt[lo], rt[lo + 1], t)
}

// ---- gamut compression ----------------------------------------------------------------------

fn get_focus_gain(j: f32, analytical_threshold: f32, limit_j_max: f32, focus_dist: f32) -> f32 {
    let mut gain = limit_j_max * focus_dist;
    if j > analytical_threshold {
        let adj = ((limit_j_max - analytical_threshold) / (limit_j_max - j).max(0.0001)).log10();
        gain *= adj * adj + 1.0;
    }
    gain
}

fn solve_j_intersect(j: f32, m: f32, focus_j: f32, max_j: f32, slope_gain: f32) -> f32 {
    let ms = m / slope_gain;
    let a = ms / focus_j;
    if j < focus_j {
        let b = 1.0 - ms;
        let c = -j;
        let root = (b * b - 4.0 * a * c).sqrt();
        -2.0 * c / (b + root)
    } else {
        let b = -(1.0 + ms + max_j * a);
        let c = max_j * ms + j;
        let root = (b * b - 4.0 * a * c).sqrt();
        -2.0 * c / (b - root)
    }
}

fn smin_scaled(a: f32, b: f32, scale_reference: f32) -> f32 {
    let s = SMOOTH_CUSPS * scale_reference;
    let h = (s - (a - b).abs()).max(0.0) / s;
    a.min(b) - h * h * h * s * (1.0 / 6.0)
}

fn compression_vector_slope(j_int: f32, focus_j: f32, limit_j: f32, slope_gain: f32) -> f32 {
    let dir = if j_int < focus_j { j_int } else { limit_j - j_int };
    dir * (j_int - focus_j) / (focus_j * slope_gain)
}

fn line_boundary_m(j_axis: f32, slope: f32, inv_gamma: f32, j_max: f32, m_max: f32, j_ref: f32) -> f32 {
    let shifted = j_ref * (j_axis / j_ref).powf(inv_gamma);
    shifted * m_max / (j_max - slope * m_max)
}

fn gamut_boundary_m(cusp: [f32; 2], j_max: f32, g_top_inv: f32, g_bot_inv: f32, j_src: f32, slope: f32, j_cusp: f32) -> f32 {
    let lower = line_boundary_m(j_src, slope, g_bot_inv, cusp[0], cusp[1], j_cusp);
    let upper = line_boundary_m(j_max - j_src, -slope, g_top_inv, j_max - cusp[0], cusp[1], j_max - j_cusp);
    smin_scaled(lower, upper, cusp[1])
}

fn reinhard_remap(scale: f32, nd: f32, invert: bool) -> f32 {
    if invert {
        if nd >= 1.0 { scale } else { scale * -(nd / (nd - 1.0)) }
    } else {
        scale * nd / (1.0 + nd)
    }
}

fn remap_m(m: f32, gamut_m: f32, reach_m: f32, invert: bool) -> f32 {
    let ratio = gamut_m / reach_m;
    let proportion = ratio.max(COMPRESSION_THRESHOLD);
    let threshold = proportion * gamut_m;
    if m <= threshold || proportion >= 1.0 {
        return m;
    }
    let m_off = m - threshold;
    let g_off = gamut_m - threshold;
    let r_off = reach_m - threshold;
    let scale = r_off / ((r_off / g_off) - 1.0);
    threshold + reinhard_remap(scale, m_off / scale, invert)
}

struct HueGamut {
    g_bot_inv: f32,
    cusp: [f32; 2],
    g_top_inv: f32,
    focus_j: f32,
    analytical_threshold: f32,
}

fn compute_focus_j(cusp_j: f32, mid_j: f32, limit_j: f32) -> f32 {
    lerpf(cusp_j, mid_j, (CUSP_MID_BLEND - cusp_j / limit_j).min(1.0))
}

/// `GamutCompressParams` + `SharedCompressionParameters` tables.
#[derive(Clone)]
struct Tables {
    hue: [f32; TABLE],
    cusp: [F3; TABLE],
    reach: [f32; TABLE],
    mid_j: f32,
    focus_dist: f32,
    g_bot_inv: f32,
    search: (i32, i32),
}

impl Tables {
    fn hue_gamut(&self, h: f32, limit_j: f32) -> HueGamut {
        // lookup_hue_interval
        let i = 1 + h as usize;
        let mut lo = (self.search.0 + i as i32).max(0) as usize;
        let mut hi = ((self.search.1 + i as i32).min(UPPER_WRAP as i32)) as usize;
        let mut i = i;
        while lo + 1 < hi {
            if h > self.hue[i] { lo = i } else { hi = i }
            i = (lo + hi) / 2;
        }
        let i_hi = hi.max(1);
        let t = (h - self.hue[i_hi - 1]) / (self.hue[i_hi] - self.hue[i_hi - 1]);
        let (a, b) = (self.cusp[i_hi - 1], self.cusp[i_hi]);
        let c = [lerpf(a[0], b[0], t), lerpf(a[1], b[1], t), lerpf(a[2], b[2], t)];
        HueGamut {
            g_bot_inv: self.g_bot_inv,
            cusp: [c[0], c[1]],
            g_top_inv: c[2],
            focus_j: compute_focus_j(c[0], self.mid_j, limit_j),
            analytical_threshold: lerpf(c[0], limit_j, FOCUS_GAIN_BLEND),
        }
    }
}

fn compress_gamut(jmh: F3, jx: f32, sr: &Resolved, focus_dist: f32, hd: &HueGamut, invert: bool) -> F3 {
    let [j, m, h] = jmh;
    let slope_gain = get_focus_gain(jx, hd.analytical_threshold, sr.limit_j_max, focus_dist);
    let j_src = solve_j_intersect(j, m, hd.focus_j, sr.limit_j_max, slope_gain);
    let slope = compression_vector_slope(j_src, hd.focus_j, sr.limit_j_max, slope_gain);
    let j_cusp = solve_j_intersect(hd.cusp[0], hd.cusp[1], hd.focus_j, sr.limit_j_max, slope_gain);
    let gm = gamut_boundary_m(hd.cusp, sr.limit_j_max, hd.g_top_inv, hd.g_bot_inv, j_src, slope, j_cusp);
    if gm <= 0.0 {
        return [j, 0.0, h];
    }
    let reach = line_boundary_m(j_src, slope, sr.model_gamma_inv, sr.limit_j_max, sr.reach_max_m, sr.limit_j_max);
    let rm = remap_m(m, gm, reach, invert);
    [j_src + rm * slope, rm, h]
}

fn gamut_compress(jmh: F3, sr: &Resolved, t: &Tables, invert: bool) -> F3 {
    let [j, m, h] = jmh;
    if j <= 0.0 {
        return [0.0, 0.0, h];
    }
    if m <= 0.0 || j > sr.limit_j_max {
        return [j, 0.0, h];
    }
    let hd = t.hue_gamut(h, sr.limit_j_max);
    if !invert {
        return compress_gamut(jmh, j, sr, t.focus_dist, &hd, false);
    }
    let mut jx = j;
    if jx > hd.analytical_threshold {
        jx = compress_gamut(jmh, jx, sr, t.focus_dist, &hd, true)[0];
    }
    compress_gamut(jmh, jx, sr, t.focus_dist, &hd, true)
}

fn hue_search_range(cusp: &[F3; TABLE]) -> (i32, i32) {
    let (mut lo, mut hi) = (0i32, 1i32);
    for i in 1..UPPER_WRAP {
        let pos = 1 + cusp[i][2] as usize;
        let d = i as i32 - pos as i32;
        lo = lo.min(d);
        hi = hi.max(d + 1);
    }
    (lo, hi)
}

#[allow(clippy::too_many_arguments)]
fn evaluate_gamma_fit(
    jm_cusp: [f32; 2],
    data: &[(F3, f32, f32, f32); 5],
    top_inv: f32,
    peak: f32,
    limit_j: f32,
    lower_inv: f32,
    limit_p: &JMhParams,
) -> bool {
    let lum_limit = peak / REF_LUM;
    for (test, j_src, slope, j_cusp) in data {
        let m = gamut_boundary_m(jm_cusp, limit_j, top_inv, lower_inv, *j_src, *slope, *j_cusp);
        let j = j_src + slope * m;
        let rgb = jmh_to_rgb([j, m, test[2]], limit_p);
        if !rgb.iter().any(|v| *v > lum_limit) {
            return false;
        }
    }
    true
}

/// `make_upper_hull_gamma`.
fn make_upper_hull_gamma(hues: &[f32; TABLE], cusp: &mut [F3; TABLE], peak: f32, limit_j: f32, mid_j: f32, focus_dist: f32, lower_inv: f32, limit_p: &JMhParams) {
    for i in 1..UPPER_WRAP {
        let hue = hues[i];
        let jm = [cusp[i][0], cusp[i][1]];
        let at = lerpf(jm[0], limit_j, FOCUS_GAIN_BLEND);
        let focus_j = compute_focus_j(jm[0], mid_j, limit_j);
        let data: [(F3, f32, f32, f32); 5] = [0.01f32, 0.1, 0.5, 0.8, 0.99].map(|pos| {
            let tj = lerpf(jm[0], limit_j, pos);
            let sg = get_focus_gain(tj, at, limit_j, focus_dist);
            let js = solve_j_intersect(tj, jm[1], focus_j, limit_j, sg);
            ([tj, jm[1], hue], js, compression_vector_slope(js, focus_j, limit_j, sg), solve_j_intersect(jm[0], jm[1], focus_j, limit_j, sg))
        });
        let pred = |g: f32| evaluate_gamma_fit(jm, &data, 1.0 / g, peak, limit_j, lower_inv, limit_p);
        let (mut low, mut high) = (GAMMA_MIN, GAMMA_MIN + GAMMA_SEARCH_STEP);
        let mut outside = false;
        while !outside && high < GAMMA_MAX {
            if !pred(high) {
                low = high;
                high += GAMMA_SEARCH_STEP;
            } else {
                outside = true;
            }
        }
        while high - low > GAMMA_ACCURACY {
            let t = (high + low) / 2.0;
            if pred(t) { high = t } else { low = t }
        }
        cusp[i][2] = 1.0 / high;
    }
    cusp[0][2] = cusp[NOMINAL][2];
    cusp[UPPER_WRAP][2] = cusp[1][2];
    cusp[UPPER_WRAP + 1][2] = cusp[2][2];
}

/// Everything the transform needs for one target (peak luminance, limiting primaries).
pub struct Aces2 {
    peak: f32,
    p_in: JMhParams,
    p_out: JMhParams,
    ts: ToneScale,
    chroma: ChromaParams,
    limit_j_max: f32,
    model_gamma_inv: f32,
    tables: Tables,
    ap1_to_ap0: M33,
    ap0_to_ap1: M33,
    /// Linear AP1 (= ACEScg) -> linear limiting RGB is not constant: this converts the
    /// core output (limiting RGB, 1.0 = peak/100) to linear Rec.709 for display.
    limit_to_709: M33,
}

impl Aces2 {
    /// Build the tables for `peak` nits and the limiting primaries (`init_*` functions).
    pub fn new(peak: f32, limiting: &Primaries) -> Self {
        let p_in = init_jmh_params(&AP0);
        let p_out = init_jmh_params(limiting);
        let ts = ToneScale::new(peak);
        let reach_p = init_jmh_params(&AP1);
        let limit_j_max = y_to_j(peak, &p_in);
        let model_gamma_inv = (1.0 / model_gamma()) as f32;
        let reach = make_reach_m_table(&reach_p, limit_j_max);
        let chroma = init_chroma(peak, &ts);
        let mid_j = y_to_j(ts.c_t * REF_LUM, &p_in);
        let focus_dist = FOCUS_DISTANCE + FOCUS_DISTANCE * FOCUS_DISTANCE_SCALING * ts.log_peak;
        let g_bot_inv = 1.0 / (1.14 + 0.07 * ts.log_peak);
        let (rgb_c, jmh_c) = limiting_corners(&p_out, peak);
        let reach_c = reach_corners(&reach_p, limit_j_max, ts.forward_limit);
        let (sorted, unique) = sorted_hues(&reach_c, &jmh_c);
        let mut hue = [0.0f32; TABLE];
        build_hue_table(&mut hue, &sorted, unique);
        let mut cusp = build_cusp_table(&hue, &rgb_c, &jmh_c, &p_out);
        let search = hue_search_range(&cusp);
        make_upper_hull_gamma(&hue, &mut cusp, peak, limit_j_max, mid_j, focus_dist, g_bot_inv, &p_out);
        let ap1_to_ap0 = mul(&invert(&xyz_of(&AP0)), &xyz_of(&AP1));
        let limit_to_709 = mul(&invert(&xyz_of(&REC709)), &xyz_of(limiting));
        Self {
            peak,
            p_in,
            p_out,
            ts,
            chroma,
            limit_j_max,
            model_gamma_inv,
            tables: Tables { hue, cusp, reach, mid_j, focus_dist, g_bot_inv, search },
            ap1_to_ap0: m32(&ap1_to_ap0),
            ap0_to_ap1: m32(&invert(&ap1_to_ap0)),
            limit_to_709: m32(&limit_to_709),
        }
    }
}

impl Aces2 {
    pub fn peak(&self) -> f32 {
        self.peak
    }

    /// Largest ACEScg value that is distinguished (8 * r_hit, the clamp of the built-in).
    pub fn forward_limit(&self) -> f32 {
        self.ts.forward_limit
    }

    fn resolve(&self, h: f32) -> Resolved {
        Resolved { limit_j_max: self.limit_j_max, model_gamma_inv: self.model_gamma_inv, reach_max_m: reach_m_from_table(h, &self.tables.reach) }
    }

    /// Core forward transform (`Renderer_ACES_OutputTransform20::fwd`): AP0 -> limiting RGB.
    pub fn core_fwd(&self, ap0: F3) -> F3 {
        let aab = rgb_to_aab(ap0, &self.p_in);
        let jmh = aab_to_jmh(aab, &self.p_in);
        let rp = self.resolve(jmh[2]);
        let hr = PI * jmh[2] / 180.0;
        let (c, s) = (hr.cos(), hr.sin());
        let mnorm = chroma_compress_norm(c, s, self.chroma.scale);
        let j_ts = tonescale_a_to_j_fwd(aab[0], &self.p_in, &self.ts);
        let tm = chroma_compress_fwd(jmh, j_ts, mnorm, &rp, &self.chroma);
        let gc = gamut_compress(tm, &rp, &self.tables, false);
        aab_to_rgb(jmh_to_aab_cs(gc, c, s, &self.p_out), &self.p_out)
    }

    /// Core inverse (`Renderer_ACES_OutputTransform20::inv`): limiting RGB -> AP0.
    pub fn core_inv(&self, rgb: F3) -> F3 {
        let cj = rgb_to_jmh(rgb, &self.p_out);
        let rp = self.resolve(cj[2]);
        let hr = PI * cj[2] / 180.0;
        let (c, s) = (hr.cos(), hr.sin());
        let mnorm = chroma_compress_norm(c, s, self.chroma.scale);
        let tm = gamut_compress(cj, &rp, &self.tables, true);
        let j = tonescale_inv(tm[0], &self.p_in, &self.ts);
        let jmh = chroma_compress_inv(tm, j, mnorm, &rp, &self.chroma);
        aab_to_rgb(jmh_to_aab_cs(jmh, c, s, &self.p_in), &self.p_in)
    }

    /// Scene-linear ACEScg -> display-linear RGB of the limiting primaries, 0..peak/100
    /// (1.0 = peak white). NaN counts as 0. Mirrors the built-in
    /// "ACES2065-1_to_CIE-XYZ-D65 - SDR-100nit-REC709_2.0" (AP1 clamp 0..8*r_hit, core, clamp).
    pub fn forward(&self, acescg: F3) -> F3 {
        let top = self.peak / 100.0;
        self.forward_unclamped(acescg).map(|v| v.clamp(0.0, top))
    }

    /// [`Aces2::forward`] without the final clamp to the display range (NaN still counts as 0).
    /// The baked tables store this, so interpolation never straddles the clamp's kink.
    pub fn forward_unclamped(&self, acescg: F3) -> F3 {
        let hi = self.ts.forward_limit;
        let c = acescg.map(|v| if v.is_nan() { 0.0 } else { v.clamp(0.0, hi) });
        self.core_fwd(mv(&self.ap1_to_ap0, c)).map(|v| if v.is_nan() { 0.0 } else { v })
    }

    /// Display-linear limiting RGB (clamped to 0..peak/100) -> scene-linear ACEScg.
    pub fn inverse(&self, display: F3) -> F3 {
        let top = self.peak / 100.0;
        let d = display.map(|v| if v.is_nan() { 0.0 } else { v.clamp(0.0, top) });
        mv(&self.ap0_to_ap1, self.core_inv(d))
    }

    /// Display-linear limiting RGB -> linear Rec.709 (identity when limiting is Rec.709).
    pub fn limiting_to_rec709(&self, rgb: F3) -> F3 {
        mv(&self.limit_to_709, rgb)
    }
}

/// The SDR 100 nit Rec.709-limited transform used by the viewer (built once).
pub fn sdr_rec709() -> &'static Aces2 {
    static T: std::sync::OnceLock<Aces2> = std::sync::OnceLock::new();
    T.get_or_init(|| Aces2::new(100.0, &REC709))
}
