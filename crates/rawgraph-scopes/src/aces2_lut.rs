//! Baked 3D LUTs of the ACES 2.0 SDR view transform (100 nit, Rec.709 limited), shared by the
//! CPU display path, the scopes, the export and (as a storage buffer) the GPU shader.
//!
//! * Forward: `SIZE`^3 entries (red fastest, then green, then blue). Input axis = ACEScct-shaped
//!   ACEScg (`acescct_encode`) between `acescct(0)` and `acescct(forward_limit)` (forward limit
//!   = 8 * r_hit = 1024 at 100 nits, the clamp of the OCIO built-in). Output = sRGB-ENCODED
//!   Rec.709 R'G'B' in 0..1 (so the 8-bit/float display values come straight out of the table).
//! * Inverse: input axis = sRGB-encoded display code 0..1; output = ACEScct-shaped ACEScg.
//!
//! Tetrahedral interpolation, same cut as `rawgraph_core::lut` and the WGSL `lut3`.

use crate::aces2::sdr_rec709;
use rawgraph_core::lut::{acescct_decode, acescct_encode};
use rawgraph_core::color::{srgb_eotf, srgb_oetf};
use rayon::prelude::*;
use std::sync::OnceLock;

/// Entries per axis.
pub const SIZE: usize = 65;

pub struct ViewLut {
    /// Forward table, `SIZE^3 * 3` floats.
    pub forward: Vec<f32>,
    /// Inverse table, `SIZE^3 * 3` floats.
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

fn axis(i: usize) -> f32 {
    i as f32 / (SIZE - 1) as f32
}

fn build() -> ViewLut {
    let t = sdr_rec709();
    let hi = t.forward_limit();
    let (mn, mx) = (acescct_encode(0.0), acescct_encode(hi));
    let n3 = SIZE * SIZE * SIZE;
    let mut forward = vec![0.0f32; n3 * 3];
    forward.par_chunks_mut(3).enumerate().for_each(|(i, o)| {
        let (r, g, b) = (i % SIZE, (i / SIZE) % SIZE, i / (SIZE * SIZE));
        let lin = [r, g, b].map(|k| acescct_decode(mn + axis(k) * (mx - mn)).clamp(0.0, hi));
        let d = t.limiting_to_rec709(t.forward(lin));
        for c in 0..3 {
            o[c] = srgb_oetf(d[c].clamp(0.0, 1.0));
        }
    });
    let mut inverse = vec![0.0f32; n3 * 3];
    inverse.par_chunks_mut(3).enumerate().for_each(|(i, o)| {
        let (r, g, b) = (i % SIZE, (i / SIZE) % SIZE, i / (SIZE * SIZE));
        let lin = [r, g, b].map(|k| srgb_eotf(axis(k)));
        let s = t.inverse(lin);
        for c in 0..3 {
            o[c] = acescct_encode(s[c].clamp(-hi, hi)).clamp(mn - 1.0, mx);
        }
    });
    ViewLut { forward, inverse, shaper_min: mn, shaper_max: mx }
}

/// The tables, built on first use (about a third of a second on 8 cores).
pub fn view_lut() -> &'static ViewLut {
    static L: OnceLock<ViewLut> = OnceLock::new();
    L.get_or_init(build)
}

/// Tetrahedral sample of `table` at `pos` in 0..1 per axis (clamped; NaN counts as 0).
pub fn sample_tetra(table: &[f32], pos: [f32; 3]) -> [f32; 3] {
    let n = SIZE;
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
    sample_tetra(&l.forward, pos)
}

/// sRGB-encoded display code (clamped 0..1, NaN -> 0) -> ACEScg through the inverse table.
#[inline]
pub fn inverse_encoded(l: &ViewLut, code: [f32; 3]) -> [f32; 3] {
    sample_tetra(&l.inverse, code).map(acescct_decode)
}
