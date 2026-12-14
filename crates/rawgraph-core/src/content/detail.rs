//! Detail measures on the small analysis picture: sharpness and noise.
//!
//! Both work on CIE L* (`Small::lightness`) over an 8x8 tile grid of the
//! interior pixels (a 1 px border is skipped because the kernels are 3x3).

use super::Small;

const GRID: usize = 8;

/// Per-tile accumulators.
#[derive(Clone, Copy, Default)]
struct Tile {
    n: f64,
    lap_sum: f64,
    lap_sq: f64,
    /// Sum of |Immerkaer kernel response|.
    imm_abs: f64,
    /// Sum of |Sobel gx| + |Sobel gy|.
    grad: f64,
}

fn tiles(s: &Small) -> Option<Vec<Tile>> {
    let (w, h) = (s.width as usize, s.height as usize);
    if w < 3 || h < 3 || s.lightness.len() < w * h {
        return None;
    }
    let (iw, ih) = (w - 2, h - 2);
    let l = &s.lightness;
    let mut acc = vec![Tile::default(); GRID * GRID];
    for y in 1..h - 1 {
        let ty = (y - 1) * GRID / ih;
        let (r0, r1, r2) = (&l[(y - 1) * w..y * w], &l[y * w..(y + 1) * w], &l[(y + 1) * w..(y + 2) * w]);
        for x in 1..w - 1 {
            let (a, b, c) = (f64::from(r0[x - 1]), f64::from(r0[x]), f64::from(r0[x + 1]));
            let (d, e, f) = (f64::from(r1[x - 1]), f64::from(r1[x]), f64::from(r1[x + 1]));
            let (g, hh, i) = (f64::from(r2[x - 1]), f64::from(r2[x]), f64::from(r2[x + 1]));
            let lap = 4.0 * e - b - d - f - hh;
            let imm = (a + c + g + i) - 2.0 * (b + d + f + hh) + 4.0 * e;
            let gx = (c + 2.0 * f + i) - (a + 2.0 * d + g);
            let gy = (g + 2.0 * hh + i) - (a + 2.0 * b + c);
            let t = &mut acc[ty * GRID + (x - 1) * GRID / iw];
            t.n += 1.0;
            t.lap_sum += lap;
            t.lap_sq += lap * lap;
            t.imm_abs += imm.abs();
            t.grad += gx.abs() + gy.abs();
        }
    }
    acc.retain(|t| t.n > 0.0);
    Some(acc)
}

/// Focus / motion-blur score, 0 (no detail) .. 100 (very crisp).
///
/// For each of the 8x8 tiles the variance of the 4-neighbour Laplacian of L*
/// is computed. The score uses the mean of the top 10 % of tile variances
/// (at least one tile), so a sharp subject on a blurred background still
/// scores high. Mapping (log curve): `100 * ln(1 + v) / ln(1 + 10_000)`,
/// clamped to 0..100. Roughly: v = 10 -> 26, 100 -> 50, 1000 -> 75.
pub fn sharpness(s: &Small) -> f32 {
    let Some(tiles) = tiles(s) else { return 0.0 };
    if tiles.is_empty() {
        return 0.0;
    }
    let mut vars: Vec<f64> = tiles
        .iter()
        .map(|t| (t.lap_sq / t.n - (t.lap_sum / t.n).powi(2)).max(0.0))
        .collect();
    vars.sort_by(|a, b| b.total_cmp(a));
    let k = vars.len().div_ceil(10).max(1);
    let v = vars[..k].iter().sum::<f64>() / k as f64;
    let score = 100.0 * (1.0 + v).ln() / 10_001f64.ln();
    score.clamp(0.0, 100.0) as f32
}

/// Estimated noise level, 0 (clean) .. 100 (very noisy).
///
/// Immerkaer's fast noise estimate on L*, evaluated per tile as
/// `sigma = sqrt(pi/2) / 6 * mean|I * N|` with `N = [1 -2 1; -2 4 -2; 1 -2 1]`,
/// then averaged over the flattest 20 % of tiles (lowest mean Sobel gradient,
/// at least one tile) so that texture and edges do not count as noise.
/// `sigma` is in L* units. Mapping: `100 * (1 - exp(-sigma / 4))`
/// (sigma 1 -> 22, 2 -> 39, 4 -> 63, 8 -> 86).
pub fn noise(s: &Small) -> f32 {
    let Some(mut tiles) = tiles(s) else { return 0.0 };
    if tiles.is_empty() {
        return 0.0;
    }
    tiles.sort_by(|a, b| (a.grad / a.n).total_cmp(&(b.grad / b.n)));
    let k = tiles.len().div_ceil(5).max(1);
    let k_scale = std::f64::consts::FRAC_PI_2.sqrt() / 6.0;
    let sigma = tiles[..k].iter().map(|t| k_scale * t.imm_abs / t.n).sum::<f64>() / k as f64;
    (100.0 * (1.0 - (-sigma / 4.0).exp())).clamp(0.0, 100.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_lightness(w: u32, h: u32, lightness: Vec<f32>) -> Small {
        let rgb = lightness
            .iter()
            .map(|&l| {
                let g = (l * 2.55).round().clamp(0.0, 255.0) as u8;
                [g, g, g]
            })
            .collect();
        Small { width: w, height: h, rgb, lightness }
    }

    fn checker(w: usize, h: usize, cell: usize) -> Vec<f32> {
        (0..w * h)
            .map(|i| if ((i % w) / cell + (i / w) / cell).is_multiple_of(2) { 90.0 } else { 10.0 })
            .collect()
    }

    fn blur(l: &[f32], w: usize, h: usize) -> Vec<f32> {
        let mut out = vec![0.0; w * h];
        for y in 0..h {
            for x in 0..w {
                let mut s = 0.0;
                for (dy, wy) in [(-1i32, 1.0), (0, 2.0), (1, 1.0)] {
                    for (dx, wx) in [(-1i32, 1.0), (0, 2.0), (1, 1.0)] {
                        let yy = (y as i32 + dy).clamp(0, h as i32 - 1) as usize;
                        let xx = (x as i32 + dx).clamp(0, w as i32 - 1) as usize;
                        s += wy * wx * l[yy * w + xx];
                    }
                }
                out[y * w + x] = s / 16.0;
            }
        }
        out
    }

    #[test]
    fn flat_grey_has_no_detail_or_noise() {
        let s = from_lightness(64, 64, vec![50.0; 64 * 64]);
        assert!(sharpness(&s) < 1.0);
        assert!(noise(&s) < 1.0);
    }

    #[test]
    fn checkerboard_is_sharp_and_blur_lowers_it() {
        let (w, h) = (64usize, 64usize);
        let sharp = checker(w, h, 4);
        let mut soft = sharp.clone();
        for _ in 0..3 {
            soft = blur(&soft, w, h);
        }
        let a = sharpness(&from_lightness(64, 64, sharp));
        let b = sharpness(&from_lightness(64, 64, soft));
        assert!(a > 80.0, "sharp = {a}");
        assert!(b < a - 5.0, "blurred = {b}, sharp = {a}");
    }

    #[test]
    fn sharp_subject_on_blurred_background_scores_high() {
        let (w, h) = (64usize, 64usize);
        let mut l = vec![50.0; w * h];
        for y in 0..16 {
            for x in 0..16 {
                l[y * w + x] = if (x / 2 + y / 2) % 2 == 0 { 90.0 } else { 10.0 };
            }
        }
        let a = sharpness(&from_lightness(64, 64, l));
        assert!(a > 60.0, "score = {a}");
    }

    #[test]
    fn added_noise_raises_noise() {
        let (w, h) = (64usize, 64usize);
        let mut seed = 12345u32;
        let l: Vec<f32> = (0..w * h)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                50.0 + ((seed >> 8) as f32 / 16_777_216.0 - 0.5) * 8.0
            })
            .collect();
        let n = noise(&from_lightness(64, 64, l));
        assert!(n > 15.0, "noise = {n}");
        assert!(n > noise(&from_lightness(64, 64, vec![50.0; w * h])) + 10.0);
    }

    #[test]
    fn tiny_images_do_not_panic() {
        let s = from_lightness(2, 2, vec![10.0; 4]);
        assert!(sharpness(&s).abs() < f32::EPSILON);
        assert!(noise(&s).abs() < f32::EPSILON);
    }
}
