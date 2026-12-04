//! Baked 3D LUTs of the ACES 2.0 SDR view transform (100 nit, Rec.709 limited), shared by the
//! CPU display path, the scopes, the export and (as a storage buffer) the GPU shader.
//!
//! * Forward: `SIZE`^3 entries (red fastest, then green, then blue). Input axis = ACEScct-shaped
//!   ACEScg (`acescct_encode`) between `acescct(0)` and `acescct(forward_limit)` (forward limit
//!   = 8 * r_hit = 1024 at 100 nits, the clamp of the OCIO built-in). Output = sRGB-ENCODED
//!   Rec.709 R'G'B' in 0..1 (so the 8-bit/float display values come straight out of the table).
//! * Inverse: input axis = sRGB-encoded display code 0..1; output = ACEScct-shaped ACEScg. Its
//!   nodes invert the forward TABLE (refined from the exact inverse), so display-referred sources
//!   (Generator Display, LUT Display mode, Live Capture) show their own code values on screen.
//!
//! Tetrahedral interpolation, same cut as `rawgraph_core::lut` and the WGSL `lut3`.

use crate::aces2::sdr_rec709;
use rawgraph_core::lut::{acescct_decode, acescct_encode};
use rawgraph_core::color::{srgb_eotf, srgb_oetf};
use rayon::prelude::*;
use std::sync::OnceLock;

/// Entries per axis of the forward table (also the GPU table).
pub const SIZE: usize = 97;
/// Entries per axis of the inverse table (CPU only: display-referred sources).
pub const INVERSE_SIZE: usize = 129;

pub struct ViewLut {
    /// Forward table, `SIZE^3 * 3` floats.
    pub forward: Vec<f32>,
    /// Inverse table, `INVERSE_SIZE^3 * 3` floats.
    pub inverse: Vec<f32>,
    /// ACEScct code of 0 (lower end of the shaper axis).
    pub shaper_min: f32,
    /// ACEScct code of the forward limit (upper end).
    pub shaper_max: f32,
}

impl ViewLut {
    pub fn shaper_inv_range(&self) -> f32 {
        1.0 / (self.shaper_max - self.shaper_min)
    }
}

fn axis(i: usize, n: usize) -> f32 {
    i as f32 / (n - 1) as f32
}

fn build(parallel: bool) -> ViewLut {
    let t = sdr_rec709();
    let hi = t.forward_limit();
    let (mn, mx) = (acescct_encode(0.0), acescct_encode(hi));
    let n3 = SIZE * SIZE * SIZE;
    let i3 = INVERSE_SIZE * INVERSE_SIZE * INVERSE_SIZE;
    let fwd = |(i, o): (usize, &mut [f32])| {
        let (r, g, b) = (i % SIZE, (i / SIZE) % SIZE, i / (SIZE * SIZE));
        let lin = [r, g, b].map(|k| acescct_decode(mn + axis(k, SIZE) * (mx - mn)).clamp(0.0, hi));
        // Unclamped, sign-symmetric encoding: the clamp to 0..1 happens after interpolation.
        let d = t.limiting_to_rec709(t.forward_unclamped(lin));
        for c in 0..3 {
            o[c] = srgb_oetf(d[c].abs()).copysign(d[c]);
        }
    };
    let mut forward = vec![0.0f32; n3 * 3];
    if parallel {
        forward.par_chunks_mut(3).enumerate().for_each(fwd);
    } else {
        forward.chunks_mut(3).enumerate().for_each(fwd);
    }
    // The inverse inverts what the viewer actually shows (the forward TABLE, not the exact
    // transform), so a display-referred source comes back with its own code values: start from
    // the exact OCIO inverse and refine it against the table (Newton in the table's ACEScct axis).
    let range = mx - mn;
    let shown = |u: [f32; 3]| sample_tetra(&forward, SIZE, u.map(|v| (v - mn) / range));
    let inv = |(i, o): (usize, &mut [f32])| {
        let n = INVERSE_SIZE;
        let (r, g, b) = (i % n, (i / n) % n, i / (n * n));
        let code = [r, g, b].map(|k| code_of_node(axis(k, n)));
        let start = t.inverse(code.map(srgb_eotf)).map(|v| acescct_encode(v.clamp(0.0, hi)));
        let u = refine(start, code, mn, mx, &shown);
        o.copy_from_slice(&u);
    };
    let mut inverse = vec![0.0f32; i3 * 3];
    if parallel {
        inverse.par_chunks_mut(3).enumerate().for_each(inv);
    } else {
        inverse.chunks_mut(3).enumerate().for_each(inv);
    }
    ViewLut { forward, inverse, shaper_min: mn, shaper_max: mx }
}

/// Newton iterations on `f(u) = target` with `u` kept inside `[lo, hi]` per channel; returns the
/// best `u` found (the start when nothing improves it). `f` is piecewise linear (a tetrahedral
/// table), so a converging step lands in one or two iterations.
fn refine(start: [f32; 3], target: [f32; 3], lo: f32, hi: f32, f: &dyn Fn([f32; 3]) -> [f32; 3]) -> [f32; 3] {
    // What the viewer shows is clamped to 0..1, so any value at or below 0 shows black (and at or
    // above 1 white): judge the error after that clamp, steer with the unclamped table.
    let err = |u: [f32; 3]| { let y = f(u); (0..3).map(|c| (y[c].clamp(0.0, 1.0) - target[c]).abs()).fold(0.0f32, f32::max) };
    let (mut u, mut e) = (start, err(start));
    for _ in 0..40 {
        if e < 1e-6 { break; }
        let y = f(u);
        let h = 2e-4f32;
        let mut j = [[0.0f32; 3]; 3];
        for c in 0..3 {
            let mut v = u;
            // Step away from the clamp so the difference sees the table, not the bound.
            let step = if v[c] + h > hi { -h } else { h };
            v[c] += step;
            let yv = f(v);
            for r in 0..3 { j[r][c] = (yv[r] - y[r]) / step; }
        }
        let res = [y[0] - target[0], y[1] - target[1], y[2] - target[2]];
        let Some(d) = solve3(j, res) else { break };
        // Backtracking: the table is piecewise linear, so a full step may cross into a cell
        // where it overshoots; shorter steps always reduce the error near a solution.
        let mut scale = 1.0f32;
        let mut moved = false;
        for _ in 0..10 {
            let next = [0, 1, 2].map(|c| (u[c] - scale * d[c]).clamp(lo, hi));
            let en = err(next);
            if en < e {
                (u, e) = (next, en);
                moved = true;
                break;
            }
            scale *= 0.5;
        }
        if !moved { break; }
    }
    u
}

/// `x` with `m x = b`, or `None` for a (nearly) singular `m`.
fn solve3(m: [[f32; 3]; 3], b: [f32; 3]) -> Option<[f32; 3]> {
    let det = |m: [[f32; 3]; 3]| m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0]) + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    let d = det(m);
    if !d.is_finite() || d.abs() < 1e-12 { return None; }
    Some([0, 1, 2].map(|c| {
        let mut mc = m;
        for r in 0..3 { mc[r][c] = b[r]; }
        det(mc) / d
    }))
}

/// The tables, built on first use (about 0.4 s on 8 cores).
///
/// The build runs on a plain thread with its own thread pool, and the caller waits with a plain
/// `join`: the first caller is often a worker of the global rayon pool (a parallel display or scope
/// pass). A rayon worker that waits inside `install` or a parallel iterator keeps stealing jobs of
/// its pool, and a stolen pixel job would call this function again on the same thread, inside
/// the `OnceLock` initialisation: a deadlock. `join` blocks without stealing.
pub fn view_lut() -> &'static ViewLut {
    static L: OnceLock<ViewLut> = OnceLock::new();
    L.get_or_init(|| {
        let built = std::thread::Builder::new().name("rawgraph-aces2-lut".into()).spawn(|| {
            match rayon::ThreadPoolBuilder::new().thread_name(|i| format!("rawgraph-aces2-lut-{i}")).build() {
                Ok(pool) => pool.install(|| build(true)),
                Err(_) => build(false),
            }
        });
        match built.map(|h| h.join()) {
            Ok(Ok(lut)) => lut,
            // No thread could be started (or the build panicked): build here, serially.
            _ => build(false),
        }
    })
}

/// Tetrahedral sample of the `n`^3 `table` at `pos` in 0..1 per axis (clamped; NaN counts as 0).
pub fn sample_tetra(table: &[f32], n: usize, pos: [f32; 3]) -> [f32; 3] {
    let t = pos.map(|v| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) * (n - 1) as f32 });
    let i0: [usize; 3] = t.map(|v| (v as usize).min(n - 2));
    let f: [f32; 3] = std::array::from_fn(|c| t[c] - i0[c] as f32);
    let base = i0[0] + i0[1] * n + i0[2] * n * n;
    let (dr, dg, db) = (1usize, n, n * n);
    let row = |o: usize| {
        let k = (base + o) * 3;
        [table[k], table[k + 1], table[k + 2]]
    };
    let (c000, c111) = (row(0), row(dr + dg + db));
    let (fr, fg, fb) = (f[0], f[1], f[2]);
    let (w1, o1, w2, o2, w3) = if fr >= fg {
        if fg >= fb {
            (fr, dr, fg, dg, fb)
        } else if fr >= fb {
            (fr, dr, fb, db, fg)
        } else {
            (fb, db, fr, dr, fg)
        }
    } else if fb >= fg {
        (fb, db, fg, dg, fr)
    } else if fb >= fr {
        (fg, dg, fb, db, fr)
    } else {
        (fg, dg, fr, dr, fb)
    };
    let (v1, v2) = (row(o1), row(o1 + o2));
    std::array::from_fn(|k| c000[k] + w1 * (v1[k] - c000[k]) + w2 * (v2[k] - v1[k]) + w3 * (c111[k] - v2[k]))
}

/// ACEScg (any value, NaN -> 0) -> sRGB-encoded Rec.709 R'G'B' through the forward table.
/// Not clamped beyond the table (the table holds 0..1).
#[inline]
pub fn forward_encoded(l: &ViewLut, acescg: [f32; 3]) -> [f32; 3] {
    let inv = l.shaper_inv_range();
    let pos = acescg.map(|v| (acescct_encode(v.clamp(0.0, 1.0e30)) - l.shaper_min) * inv);
    sample_tetra(&l.forward, SIZE, pos).map(|v| v.clamp(0.0, 1.0))
}

/// sRGB-encoded display code (clamped 0..1, NaN -> 0) -> ACEScg through the inverse table.
#[inline]
pub fn inverse_encoded(l: &ViewLut, code: [f32; 3]) -> [f32; 3] {
    sample_tetra(&l.inverse, INVERSE_SIZE, code.map(|c| node_of_code(if c.is_nan() { 0.0 } else { c.clamp(0.0, 1.0) }))).map(acescct_decode)
}

/// Inverse-table node spacing: smoothstep, so nodes crowd at both ends of the code range, where
/// the transform bends hardest (the toe near black and the shoulder near white).
#[inline]
fn code_of_node(u: f32) -> f32 {
    u * u * (3.0 - 2.0 * u)
}

/// Inverse of [`code_of_node`] (closed form of the inverse smoothstep).
#[inline]
fn node_of_code(c: f32) -> f32 {
    0.5 - ((1.0 - 2.0 * c).asin() / 3.0).sin()
}
