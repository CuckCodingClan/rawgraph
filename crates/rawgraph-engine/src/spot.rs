//! Spot Removal on the CPU: clone and heal spots (sensor dust, blemishes).
//!
//! A spot replaces the disc around `dst` with the disc around `src`. All positions are normalised to the
//! image (0..1) and the radius is a fraction of the short side, so the result is the same at every render
//! resolution. Clone blends the source disc in as it is. Heal keeps the texture of the source and takes
//! the low frequencies from around the destination: the difference `dst - src` is measured on a ring just
//! outside the disc and spread over the disc as a smooth membrane (mean-value coordinates, the harmonic
//! interpolation of the boundary values), then added to the source texture.

use rawgraph_core::{ImageBuf, Spot, SpotMode};

use std::f32::consts::TAU;

/// Vertices of the ring the heal membrane is measured on.
const RING: usize = 32;

/// Applies the spots in order; each one sees the result of the one before.
pub fn apply_spots(img: &mut ImageBuf, spots: &[Spot]) {
    for s in spots {
        apply_spot(img, s);
    }
}

/// Bilinear colour at the continuous position (`x`, `y`) in pixels (pixel centres at +0.5), edges clamped.
pub(crate) fn sample(img: &ImageBuf, x: f32, y: f32) -> [f32; 3] {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let fx = (x - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (y - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let d = img.data();
    let px = |xx: usize, yy: usize| -> [f32; 3] {
        let i = (yy * w + xx) * 4;
        [d[i], d[i + 1], d[i + 2]]
    };
    let (a, b, c, e) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
    let mut out = [0.0; 3];
    for (k, o) in out.iter_mut().enumerate() {
        let top = a[k] + (b[k] - a[k]) * tx;
        let bottom = c[k] + (e[k] - c[k]) * tx;
        *o = top + (bottom - top) * ty;
    }
    out
}

/// `n` points on the circle of `radius` around `c`, starting at angle `phase` (in steps).
pub(crate) fn ring_points(c: [f32; 2], radius: f32, n: usize, phase: f32) -> impl Iterator<Item = [f32; 2]> {
    (0..n).map(move |i| {
        let a = TAU * (i as f32 + phase) / n as f32;
        [c[0] + radius * a.cos(), c[1] + radius * a.sin()]
    })
}

/// Opacity profile of a disc: 1 up to `inner`, smoothly 0 at `r`.
fn edge(d: f32, inner: f32, r: f32) -> f32 {
    if d <= inner {
        1.0
    } else if d >= r {
        0.0
    } else {
        let t = (r - d) / (r - inner);
        t * t * (3.0 - 2.0 * t)
    }
}

fn apply_spot(img: &mut ImageBuf, s: &Spot) {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 || s.opacity <= 0.0 {
        return;
    }
    let r = (s.radius * w.min(h) as f32).max(1.0);
    let (cx, cy) = (s.dst[0] * w as f32, s.dst[1] * h as f32);
    let off = [s.src[0] * w as f32 - cx, s.src[1] * h as f32 - cy];
    let membrane = (s.mode == SpotMode::Heal).then(|| Membrane::new(img, [cx, cy], r, off));
    let width = (r * s.feather).clamp(1.0, r);
    let inner = r - width;
    let (x0, x1) = ((cx - r).floor().max(0.0) as u32, ((cx + r).ceil().max(0.0) as u32).min(w));
    let (y0, y1) = ((cy - r).floor().max(0.0) as u32, ((cy + r).ceil().max(0.0) as u32).min(h));
    // Read everything from the picture as it was, then write: a source overlapping the disc stays stable.
    let mut writes: Vec<(usize, [f32; 3])> = Vec::new();
    for y in y0..y1 {
        for x in x0..x1 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let alpha = s.opacity * edge((px - cx).hypot(py - cy), inner, r);
            if alpha <= 0.0 {
                continue;
            }
            let mut v = sample(img, px + off[0], py + off[1]);
            if let Some(m) = &membrane {
                for (c, k) in v.iter_mut().zip(m.at([px, py])) {
                    *c += k;
                }
            }
            let i = (y as usize * w as usize + x as usize) * 4;
            let old = &img.data()[i..i + 3];
            let mixed = [0, 1, 2].map(|k| (old[k] + (v[k].max(0.0) - old[k]) * alpha).max(0.0));
            writes.push((i, mixed));
        }
    }
    let data = img.data_mut();
    for (i, v) in writes {
        data[i..i + 3].copy_from_slice(&v);
    }
}

/// Mean of a 3x3 patch of samples around `p`, `step` pixels apart.
fn patch_mean(img: &ImageBuf, p: [f32; 2], step: f32) -> [f32; 3] {
    let mut acc = [0.0f32; 3];
    for j in -1..=1 {
        for i in -1..=1 {
            let v = sample(img, p[0] + i as f32 * step, p[1] + j as f32 * step);
            for (a, c) in acc.iter_mut().zip(v) {
                *a += c / 9.0;
            }
        }
    }
    acc
}

/// The smooth colour correction of a heal spot: the boundary differences `dst - src` on a ring around the
/// disc, interpolated inside with mean-value coordinates.
struct Membrane {
    verts: [[f32; 2]; RING],
    diffs: [[f32; 3]; RING],
}

impl Membrane {
    fn new(img: &ImageBuf, centre: [f32; 2], r: f32, off: [f32; 2]) -> Self {
        // Slightly outside the disc, and wide enough that the polygon contains the whole disc.
        let rb = r * 1.1 + 1.5;
        let step = (r * 0.1).max(1.0);
        let mut verts = [[0.0; 2]; RING];
        let mut diffs = [[0.0; 3]; RING];
        for (i, v) in ring_points(centre, rb, RING, 0.0).enumerate() {
            let (here, there) = (patch_mean(img, v, step), patch_mean(img, [v[0] + off[0], v[1] + off[1]], step));
            verts[i] = v;
            diffs[i] = [here[0] - there[0], here[1] - there[1], here[2] - there[2]];
        }
        Self { verts, diffs }
    }

    /// Correction at `p` (inside the ring).
    fn at(&self, p: [f32; 2]) -> [f32; 3] {
        // Vector and length from p to every ring vertex.
        let d: [[f32; 3]; RING] = std::array::from_fn(|k| {
            let (dx, dy) = (self.verts[k][0] - p[0], self.verts[k][1] - p[1]);
            [dx, dy, dx.hypot(dy)]
        });
        if let Some(k) = d.iter().position(|v| v[2] < 1e-3) {
            return self.diffs[k];
        }
        // tan(half the angle) between vertex i and i + 1 as seen from p.
        let tans: [f32; RING] = std::array::from_fn(|i| {
            let (a, b) = (d[i], d[(i + 1) % RING]);
            let cross = a[0] * b[1] - a[1] * b[0];
            let dot = a[0] * b[0] + a[1] * b[1];
            cross / (a[2] * b[2] + dot).max(1e-6)
        });
        let (mut sum, mut acc) = (0.0f32, [0.0f32; 3]);
        for (i, (dv, diff)) in d.iter().zip(&self.diffs).enumerate() {
            let w = (tans[(i + RING - 1) % RING] + tans[i]) / dv[2];
            sum += w;
            for (a, c) in acc.iter_mut().zip(diff) {
                *a += w * c;
            }
        }
        if !sum.is_finite() || sum.abs() < 1e-9 || acc.iter().any(|v| !v.is_finite()) {
            return self.mean();
        }
        [acc[0] / sum, acc[1] / sum, acc[2] / sum]
    }

    /// Fallback: the mean boundary difference.
    fn mean(&self) -> [f32; 3] {
        let mut acc = [0.0f32; 3];
        for d in &self.diffs {
            for (a, c) in acc.iter_mut().zip(d) {
                *a += c / RING as f32;
            }
        }
        acc
    }
}
