//! Perceptual hash (DCT pHash) of the small analysis picture.

use super::Small;

/// Two pictures whose hashes differ in at most this many of the 64 bits are
/// treated as near-duplicates (same shot re-exported, resized, slightly
/// re-exposed, or a burst frame). Unrelated pictures sit around 32 on average;
/// small exposure / size / compression changes stay in the low single digits.
pub const NEAR_DUPLICATE: u32 = 10;

const N: usize = 32;
const LOW: usize = 8;

/// 64-bit DCT perceptual hash.
///
/// L* is box-averaged to 32x32, a 2-D DCT-II is taken, the top-left 8x8
/// coefficients are kept, and every coefficient except DC becomes one bit
/// (set when above the median of those 63 AC values). Bit 0 (the DC slot) is
/// always 0. Brightness-offset and gain changes only move DC / scale all AC
/// terms equally, so the hash is stable under them. Empty input hashes to 0.
pub fn sim_hash(s: &Small) -> u64 {
    let (w, h) = (s.width as usize, s.height as usize);
    if w == 0 || h == 0 || s.lightness.len() < w * h {
        return 0;
    }
    // Area-average to 32x32 (each output cell covers at least one pixel).
    let mut img = [[0.0f32; N]; N];
    for (oy, row) in img.iter_mut().enumerate() {
        let y0 = oy * h / N;
        let y1 = ((oy + 1) * h / N).max(y0 + 1).min(h);
        for (ox, cell) in row.iter_mut().enumerate() {
            let x0 = ox * w / N;
            let x1 = ((ox + 1) * w / N).max(x0 + 1).min(w);
            let mut sum = 0.0f32;
            for y in y0..y1 {
                sum += s.lightness[y * w + x0..y * w + x1].iter().sum::<f32>();
            }
            *cell = sum / ((y1 - y0) * (x1 - x0)) as f32;
        }
    }
    // Separable DCT-II, only the first LOW frequencies per axis.
    let mut basis = [[0.0f32; N]; LOW];
    for (u, b) in basis.iter_mut().enumerate() {
        for (x, v) in b.iter_mut().enumerate() {
            *v = (((2 * x + 1) * u) as f32 * std::f32::consts::PI / (2 * N) as f32).cos();
        }
    }
    let mut tmp = [[0.0f32; LOW]; N];
    for y in 0..N {
        for u in 0..LOW {
            tmp[y][u] = (0..N).map(|x| img[y][x] * basis[u][x]).sum();
        }
    }
    let mut coef = [0.0f32; LOW * LOW];
    for v in 0..LOW {
        for u in 0..LOW {
            coef[v * LOW + u] = (0..N).map(|y| tmp[y][u] * basis[v][y]).sum();
        }
    }
    let mut ac: Vec<f32> = coef[1..].to_vec();
    ac.sort_by(|a, b| a.total_cmp(b));
    let median = ac[ac.len() / 2];
    // Small epsilon: flat pictures (all AC ~ 0) hash to 0 instead of float noise.
    let mut hash = 0u64;
    for (i, &c) in coef.iter().enumerate().skip(1) {
        if c > median + 0.5 {
            hash |= 1 << i;
        }
    }
    hash
}

/// Hamming distance of two hashes: 0 = identical, 64 = every bit differs.
pub fn distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lstar(rgb: [u8; 3]) -> f32 {
        let lin = |c: u8| {
            let c = f32::from(c) / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let y = 0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2]);
        if y > 0.008_856 { 116.0 * y.cbrt() - 16.0 } else { 903.3 * y }
    }

    /// Smooth synthetic "photo" of the given kind, brightness gain applied in 8-bit RGB.
    fn picture(kind: u32, w: u32, h: u32, gain: f32) -> Small {
        let tau = std::f32::consts::TAU;
        let mut rgb = Vec::new();
        let mut lightness = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (u, v) = ((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
                let blob = |cu: f32, cv: f32| (-((u - cu).powi(2) + (v - cv).powi(2)) / 0.03).exp();
                let c = if kind == 0 {
                    [
                        0.5 + 0.35 * (tau * (u + 0.5 * v)).cos(),
                        0.4 + 0.3 * (tau * (2.0 * u - v) + 0.5).sin() + 0.3 * blob(0.3, 0.6),
                        0.3 + 0.4 * (tau * (0.5 * u + 1.5 * v)).cos(),
                    ]
                } else {
                    [
                        0.5 + 0.35 * (tau * (1.5 * v - 0.5 * u)).sin() + 0.25 * blob(0.7, 0.3),
                        0.5 + 0.3 * (tau * (u + 2.0 * v)).cos(),
                        0.4 + 0.35 * (tau * 2.5 * u + 1.0).sin(),
                    ]
                };
                let p = c.map(|c| (c.clamp(0.0, 1.0) * 255.0 * gain).round().min(255.0) as u8);
                lightness.push(lstar(p));
                rgb.push(p);
            }
        }
        Small { width: w, height: h, rgb, lightness }
    }

    #[test]
    fn distance_basics() {
        assert_eq!(distance(5, 5), 0);
        assert_eq!(distance(0, u64::MAX), 64);
    }

    #[test]
    fn identical_pictures_hash_equal() {
        let a = picture(0, 256, 170, 1.0);
        assert_eq!(sim_hash(&a), sim_hash(&picture(0, 256, 170, 1.0)));
    }

    #[test]
    fn robust_to_exposure_and_size() {
        for kind in 0..2 {
            let base = sim_hash(&picture(kind, 512, 341, 1.0));
            let bright = sim_hash(&picture(kind, 512, 341, 1.1));
            let small = sim_hash(&picture(kind, 256, 170, 1.0));
            let odd = sim_hash(&picture(kind, 333, 222, 1.0));
            assert!(distance(base, bright) <= NEAR_DUPLICATE, "bright {}", distance(base, bright));
            assert!(distance(base, small) <= NEAR_DUPLICATE, "small {}", distance(base, small));
            assert!(distance(base, odd) <= NEAR_DUPLICATE, "odd {}", distance(base, odd));
        }
    }

    #[test]
    fn different_pictures_are_far_apart() {
        let a = sim_hash(&picture(0, 512, 341, 1.0));
        let b = sim_hash(&picture(1, 512, 341, 1.0));
        assert!(distance(a, b) > 20, "distance {}", distance(a, b));
    }

    #[test]
    fn empty_picture_hashes_to_zero() {
        let s = Small { width: 0, height: 0, rgb: Vec::new(), lightness: Vec::new() };
        assert_eq!(sim_hash(&s), 0);
    }
}
