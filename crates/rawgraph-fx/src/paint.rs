//! The two non-mask paint modes of the Draw node: a full-colour layer and a liquify displacement field.
//!
//! # Colour
//! [`paint_layer`] composites the strokes, in order, onto a transparent canvas (straight alpha, linear
//! ACEScg). A stroke covers `a = flow * coverage * opacity` (coverage as in [`crate::stroke_mask`]) with its
//! colour, normal "over" blending: `a' = a + a0 (1 - a)`, `rgb' = (c a + rgb0 a0 (1 - a)) / a'`. An erase
//! stroke multiplies the canvas alpha by `1 - flow * coverage`. [`paint_over`] puts the layer over a picture.
//!
//! # Displacement (liquify)
//! The field is an RGBA image: R = dx, G = dy, B = 0, A = 1; a value of 1.0 is
//! `DISPLACE_FIELD_UNIT * long edge` pixels at the Displace node's default Amount, signed, 0 = no move
//! (the Displace map convention: `out(x) = in(x - d(x))`, so `d` is where content moves to). Every stroke is a
//! series of dabs (one per stroke point; Push uses the segment from the previous point). A dab with
//! displacement `v(x)` (content moves by `v`) updates the field by advection:
//! `d'(x) = d(x - v(x)) + v(x)`, so later strokes move content that earlier strokes already moved. This is the
//! first-order (semi-Lagrangian) approximation of composing two warps: exact for a constant `v`, and
//! accurate while `|v|` is small against the radius (the brush spacing keeps it so).
//!
//! * Push: `v = (p_i - p_{i-1}) * w`, `w` the brush falloff times flow.
//! * Twirl CW / CCW: `v = R(+-0.1 w) r - r` around the dab centre (`r = x - c`; CW on screen is +angle, y down).
//! * Bloat / Pucker: `v = +-0.06 w r` (content away from / towards the centre).
//! * Reconstruct: `d' = d (1 - 0.2 w)` (no advection); the stroke's erase flag resets harder: `d' = d (1 - w)`.

use rawgraph_core::graph::{
    BRUSH_TOOL_BLOAT, BRUSH_TOOL_PUCKER, BRUSH_TOOL_RECONSTRUCT, BRUSH_TOOL_TWIRL_CCW, BRUSH_TOOL_TWIRL_CW, DISPLACE_FIELD_UNIT,
};
use rawgraph_core::{BrushStroke, ImageBuf};
use rayon::prelude::*;

use crate::brush::paint_stroke;
use crate::util::{c01, finite_or, transparent};

const RADIUS_MIN: f32 = 0.0005;
const RADIUS_MAX: f32 = 0.5;
const COORD_LIMIT: f32 = 16.0;
/// Twirl angle per dab at full weight (radians) and bloat / pucker displacement per unit radius.
const TWIRL_STEP: f32 = 0.1;
const BLOAT_STEP: f32 = 0.06;
/// Share of the field the Reconstruct tool removes per dab at full weight.
const RECONSTRUCT_STEP: f32 = 0.2;

// ---------------------------------------------------------------- colour

/// Paints the strokes onto a transparent canvas (straight alpha). See the module documentation.
pub fn paint_layer(width: u32, height: u32, strokes: &[BrushStroke]) -> ImageBuf {
    let mut layer = transparent(width, height);
    if width == 0 || height == 0 {
        return layer;
    }
    let (w, h) = (width as usize, height as usize);
    let long_edge = width.max(height) as f32;
    for stroke in strokes {
        let c = stroke.colour.unwrap_or([1.0; 4]);
        let rgb = [finite_or(c[0], 1.0), finite_or(c[1], 1.0), finite_or(c[2], 1.0)];
        let opacity = c01(finite_or(c[3], 1.0));
        let erase = stroke.erase;
        paint_stroke(layer.data_mut(), w, h, 4, long_edge, stroke, |px, cov| {
            if erase {
                px[3] *= 1.0 - cov;
                return;
            }
            let a = cov * opacity;
            let a0 = px[3];
            let out_a = a + a0 * (1.0 - a);
            if out_a > 0.0 {
                for (o, c) in px[..3].iter_mut().zip(rgb) {
                    *o = (c * a + *o * a0 * (1.0 - a)) / out_a;
                }
            }
            px[3] = out_a;
        });
    }
    layer
}

/// `layer` (straight alpha, same size) over `base`; the base keeps its size. A layer of another size is
/// ignored.
pub fn paint_over(base: &ImageBuf, layer: &ImageBuf) -> ImageBuf {
    let mut out = base.clone();
    if (base.width(), base.height()) != (layer.width(), layer.height()) {
        return out;
    }
    out.data_mut().par_chunks_exact_mut(4).zip(layer.data().par_chunks_exact(4)).for_each(|(px, l)| {
        let la = l[3];
        if la <= 0.0 {
            return;
        }
        let ba = px[3];
        let out_a = la + ba * (1.0 - la);
        for (o, c) in px[..3].iter_mut().zip(&l[..3]) {
            *o = (c * la + *o * ba * (1.0 - la)) / out_a;
        }
        px[3] = out_a;
    });
    out
}

// ---------------------------------------------------------------- liquify

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Push,
    Twirl(i8),
    Bloat(i8),
    Reconstruct,
    Reset,
}

/// One dab: centre and brush in pixels, the strength, the kind and (Push) the pointer movement in pixels.
struct Dab {
    cx: f32,
    cy: f32,
    r: f32,
    inner: f32,
    inv_fall: f32,
    flow: f32,
    kind: Kind,
    push: [f32; 2],
}

/// A zero field (no displacement) of the given size.
pub fn field_zero(width: u32, height: u32) -> ImageBuf {
    ImageBuf::new(width, height)
}

/// The field after all `strokes` on a zero field.
pub fn liquify_field(width: u32, height: u32, strokes: &[BrushStroke]) -> ImageBuf {
    let mut field = field_zero(width, height);
    liquify_apply(&mut field, strokes, 0, 0);
    field
}

/// Where to continue when a field that already holds the strokes `old` should become the field of `new`:
/// `(first stroke, first point of it)` still to apply, or `None` when it must be rebuilt (a changed or removed
/// stroke). Handles a new stroke list (appended strokes) and a stroke that grows while it is painted.
pub fn liquify_resume(old: &[BrushStroke], new: &[BrushStroke]) -> Option<(usize, usize)> {
    let k = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    if k == old.len() {
        return Some((k, 0));
    }
    if k + 1 == old.len() && k < new.len() {
        let (o, n) = (&old[k], &new[k]);
        let same = o.radius == n.radius && o.hardness == n.hardness && o.flow == n.flow && o.erase == n.erase && o.tool == n.tool;
        if same && n.points.len() >= o.points.len() && n.points[..o.points.len()] == o.points[..] {
            return Some((k, o.points.len()));
        }
    }
    None
}

/// Applies `strokes[first_stroke..]` to `field`, the first of them from its point `first_point` on.
pub fn liquify_apply(field: &mut ImageBuf, strokes: &[BrushStroke], first_stroke: usize, first_point: usize) {
    for (i, stroke) in strokes.iter().enumerate().skip(first_stroke) {
        apply_stroke(field, stroke, if i == first_stroke { first_point } else { 0 });
    }
}

fn apply_stroke(field: &mut ImageBuf, stroke: &BrushStroke, from: usize) {
    let (w, h) = (field.width() as usize, field.height() as usize);
    if w == 0 || h == 0 {
        return;
    }
    let long_edge = w.max(h) as f32;
    let r = finite_or(stroke.radius, 0.0).clamp(RADIUS_MIN, RADIUS_MAX) * long_edge;
    let hardness = c01(finite_or(stroke.hardness, 1.0));
    let flow = c01(finite_or(stroke.flow, 1.0));
    if flow <= 0.0 {
        return;
    }
    let inner = (hardness * r).min((r - 1.0).max(0.0));
    let inv_fall = 1.0 / (r - inner).max(1e-6);
    let unit_px = DISPLACE_FIELD_UNIT * long_edge;
    let pt = |i: usize| -> Option<(f32, f32)> {
        let p = stroke.points.get(i)?;
        (p[0].is_finite() && p[1].is_finite()).then(|| (p[0].clamp(-COORD_LIMIT, COORD_LIMIT) * w as f32, p[1].clamp(-COORD_LIMIT, COORD_LIMIT) * h as f32))
    };
    let kind = if stroke.erase {
        Kind::Reset
    } else {
        match stroke.tool {
            BRUSH_TOOL_TWIRL_CW => Kind::Twirl(1),
            BRUSH_TOOL_TWIRL_CCW => Kind::Twirl(-1),
            BRUSH_TOOL_BLOAT => Kind::Bloat(1),
            BRUSH_TOOL_PUCKER => Kind::Bloat(-1),
            BRUSH_TOOL_RECONSTRUCT => Kind::Reconstruct,
            _ => Kind::Push,
        }
    };
    for i in from..stroke.points.len() {
        let Some((cx, cy)) = pt(i) else { continue };
        let mut push = [0.0, 0.0];
        if kind == Kind::Push {
            let Some((ax, ay)) = i.checked_sub(1).and_then(pt) else { continue };
            push = [cx - ax, cy - ay];
            if push == [0.0, 0.0] {
                continue;
            }
        }
        apply_dab(field.data_mut(), w, h, unit_px, &Dab { cx, cy, r, inner, inv_fall, flow, kind, push });
    }
}

/// Bilinear sample of the two field channels of a snapshot region (`rw` x `rh` pixels, origin `(ox, oy)`).
#[inline]
fn sample_region(snap: &[f32], rw: usize, rh: usize, x: f32, y: f32) -> (f32, f32) {
    let x = x.max(0.0).min((rw - 1) as f32);
    let y = y.max(0.0).min((rh - 1) as f32);
    let (x0, y0) = (x as usize, y as usize);
    let (x1, y1) = ((x0 + 1).min(rw - 1), (y0 + 1).min(rh - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let at = |xx: usize, yy: usize, c: usize| snap[(yy * rw + xx) * 4 + c];
    let ch = |c: usize| {
        let top = at(x0, y0, c) + (at(x1, y0, c) - at(x0, y0, c)) * fx;
        let bot = at(x0, y1, c) + (at(x1, y1, c) - at(x0, y1, c)) * fx;
        top + (bot - top) * fy
    };
    (ch(0), ch(1))
}

fn apply_dab(data: &mut [f32], w: usize, h: usize, unit_px: f32, d: &Dab) {
    // Region of the dab plus a margin for the advection lookups (they reach as far as the displacement).
    let reach = match d.kind {
        Kind::Push => (d.push[0].hypot(d.push[1])) * d.flow,
        _ => d.r * 0.2,
    };
    let margin = 2.0 + reach;
    let x0 = (d.cx - d.r - margin).floor().max(0.0) as usize;
    let y0 = (d.cy - d.r - margin).floor().max(0.0) as usize;
    let x1 = ((d.cx + d.r + margin).ceil().max(0.0) as usize).min(w);
    let y1 = ((d.cy + d.r + margin).ceil().max(0.0) as usize).min(h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let (rw, rh) = (x1 - x0, y1 - y0);
    let mut snap = Vec::with_capacity(rw * rh * 4);
    for y in y0..y1 {
        snap.extend_from_slice(&data[(y * w + x0) * 4..(y * w + x1) * 4]);
    }
    let snap = &snap;
    let r2 = d.r * d.r;
    data[y0 * w * 4..y1 * w * 4].par_chunks_mut(w * 4).enumerate().for_each(|(i, row)| {
        let y = y0 + i;
        let dy = y as f32 + 0.5 - d.cy;
        for (k, px) in row[x0 * 4..x1 * 4].chunks_exact_mut(4).enumerate() {
            let x = x0 + k;
            let dx = x as f32 + 0.5 - d.cx;
            let d2 = dx * dx + dy * dy;
            if d2 >= r2 {
                continue;
            }
            let dist = d2.sqrt();
            let cov = if dist <= d.inner {
                1.0
            } else {
                let s = (d.r - dist) * d.inv_fall;
                s * s * (3.0 - 2.0 * s)
            };
            let wgt = d.flow * cov;
            let v = match d.kind {
                Kind::Push => [d.push[0] * wgt, d.push[1] * wgt],
                Kind::Twirl(sign) => {
                    let (s, c) = (sign as f32 * TWIRL_STEP * wgt).sin_cos();
                    [dx * c - dy * s - dx, dx * s + dy * c - dy]
                }
                Kind::Bloat(sign) => [dx * sign as f32 * BLOAT_STEP * wgt, dy * sign as f32 * BLOAT_STEP * wgt],
                Kind::Reconstruct | Kind::Reset => {
                    let keep = 1.0 - if d.kind == Kind::Reset { wgt } else { RECONSTRUCT_STEP * wgt };
                    px[0] *= keep;
                    px[1] *= keep;
                    continue;
                }
            };
            // d'(x) = d(x - v) + v; v in pixels, the field in units of `unit_px`.
            let (ox, oy) = sample_region(snap, rw, rh, (x - x0) as f32 - v[0], (y - y0) as f32 - v[1]);
            px[0] = ox + v[0] / unit_px;
            px[1] = oy + v[1] / unit_px;
        }
    });
}
