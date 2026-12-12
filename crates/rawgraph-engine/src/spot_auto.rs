//! Automatic source finding for Spot Removal.

use rawgraph_core::ImageBuf;

use crate::spot::{ring_points, sample};

/// Ring radii tried, in spot radii (the task: 2.5 r .. 6 r).
const RING_RADII: [f32; 4] = [2.5, 3.5, 4.75, 6.0];
/// Angles per ring.
const ANGLES: usize = 24;
/// Samples on the boundary ring and on the inner ring used for the texture check.
const BOUNDARY: usize = 16;
/// Radius of the boundary ring in spot radii (just outside the disc).
const BOUNDARY_R: f32 = 1.25;

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Sum of squared colour differences of the boundary rings around `a` and `b` (pixels).
fn boundary_ssd(img: &ImageBuf, a: [f32; 2], b: [f32; 2], r: f32) -> f32 {
    let pa = ring_points(a, r * BOUNDARY_R, BOUNDARY, 0.0);
    let pb = ring_points(b, r * BOUNDARY_R, BOUNDARY, 0.0);
    pa.zip(pb)
        .map(|(p, q)| {
            let (u, v) = (sample(img, p[0], p[1]), sample(img, q[0], q[1]));
            (0..3).map(|k| (u[k] - v[k]).powi(2)).sum::<f32>()
        })
        .sum::<f32>()
        / BOUNDARY as f32
}

/// Standard deviation of the luminance on the boundary ring around `c`: a measure of the texture there.
fn ring_texture(img: &ImageBuf, c: [f32; 2], r: f32) -> f32 {
    let vals: Vec<f32> = ring_points(c, r * BOUNDARY_R, BOUNDARY, 0.0).map(|p| luma(sample(img, p[0], p[1]))).collect();
    let mean = vals.iter().sum::<f32>() / vals.len() as f32;
    (vals.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / vals.len() as f32).sqrt()
}

/// Finds a good source position for a spot at `dst` (normalised, 0..1) with `radius` (fraction of the
/// short side). Candidates lie on rings 2.5 r to 6 r around `dst`; a candidate must not overlap the
/// destination disc and must lie wholly inside the image. The best one minimises the colour difference of
/// the rings around both, the difference of their texture strength and, slightly, the distance. Run it on a
/// preview-sized image; the result is normalised so it holds at every resolution. When no candidate fits
/// (tiny image, spot in a corner) the nearest in-bounds position away from `dst` is returned.
pub fn auto_source(image: &ImageBuf, dst: [f32; 2], radius: f32) -> [f32; 2] {
    let (w, h) = (image.width() as f32, image.height() as f32);
    if w < 1.0 || h < 1.0 {
        return dst;
    }
    let r = (radius * w.min(h)).max(1.0);
    let d = [dst[0] * w, dst[1] * h];
    let margin = r * BOUNDARY_R + 1.0;
    let inside = |p: [f32; 2]| p[0] >= margin && p[1] >= margin && p[0] <= w - margin && p[1] <= h - margin;
    let here_texture = ring_texture(image, d, r);
    let mut best: Option<(f32, [f32; 2])> = None;
    for (ri, ring) in RING_RADII.iter().enumerate() {
        for c in ring_points(d, ring * r, ANGLES, ri as f32 * 0.5) {
            // Never overlap the destination disc (the rings start at 2.5 r, this guards the maths).
            if !inside(c) || (c[0] - d[0]).hypot(c[1] - d[1]) < 2.0 * r {
                continue;
            }
            let cost = boundary_ssd(image, d, c, r) + (ring_texture(image, c, r) - here_texture).powi(2) + 0.0005 * ring;
            if best.is_none_or(|(b, _)| cost < b) {
                best = Some((cost, c));
            }
        }
    }
    let p = match best {
        Some((_, p)) => p,
        None => {
            // Step away from the nearer side, then clamp into the image.
            let dir = if d[0] < w * 0.5 { 1.0 } else { -1.0 };
            [(d[0] + dir * 3.0 * r).clamp(margin.min(w * 0.5), (w - margin).max(w * 0.5)), d[1]]
        }
    };
    [(p[0] / w).clamp(0.0, 1.0), (p[1] / h).clamp(0.0, 1.0)]
}
