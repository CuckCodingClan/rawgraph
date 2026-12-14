//! Colour measures on the small analysis picture: colourfulness and palette.

use super::Small;

/// Hasler & Suesstrunk (2003) colourfulness, scaled to 0..100.
///
/// With `rg = R - G` and `yb = 0.5 (R + G) - B` (8-bit values):
/// `M = sqrt(sd_rg^2 + sd_yb^2) + 0.3 * sqrt(mean_rg^2 + mean_yb^2)`.
/// The result is `M / 109 * 100`, clamped to 0..100 (109 is the paper's
/// "extremely colourful" anchor). Grey scores 0.
pub fn colourfulness(s: &Small) -> f32 {
    let n = s.rgb.len();
    if n == 0 {
        return 0.0;
    }
    let (mut srg, mut syb, mut srg2, mut syb2) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for p in &s.rgb {
        let (r, g, b) = (f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
        let rg = r - g;
        let yb = 0.5 * (r + g) - b;
        srg += rg;
        syb += yb;
        srg2 += rg * rg;
        syb2 += yb * yb;
    }
    let nf = n as f64;
    let (mrg, myb) = (srg / nf, syb / nf);
    let vrg = (srg2 / nf - mrg * mrg).max(0.0);
    let vyb = (syb2 / nf - myb * myb).max(0.0);
    let m = (vrg + vyb).sqrt() + 0.3 * (mrg * mrg + myb * myb).sqrt();
    (m / 109.0 * 100.0).clamp(0.0, 100.0) as f32
}

const SAMPLES: usize = 4096;
const K: usize = 5;
const ITERATIONS: usize = 10;
/// Clusters whose means are closer than this (Euclidean, 8-bit RGB) are merged.
const MERGE_DISTANCE: f32 = 40.0;

fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (x, y, z) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    x * x + y * y + z * z
}

/// Three dominant colours, most frequent first.
///
/// K-means (k = 5, at most 10 iterations) on an evenly strided subsample of
/// at most 4096 pixels. Seeds are the pixels at the 10/30/50/70/90 % ranks of
/// the subsample sorted by green-weighted brightness, so the run is fully
/// deterministic. Clusters with means closer than 40 (RGB units) are merged
/// (count-weighted). The 3 largest clusters are returned by size; if fewer
/// than 3 distinct colours exist the list is padded with the last colour.
/// An empty picture gives black.
pub fn palette(s: &Small) -> [[u8; 3]; 3] {
    let n = s.rgb.len();
    if n == 0 {
        return [[0; 3]; 3];
    }
    let count = n.min(SAMPLES);
    let mut pts: Vec<[f32; 3]> = (0..count)
        .map(|i| {
            let p = s.rgb[i * n / count];
            [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])]
        })
        .collect();
    let key = |p: &[f32; 3]| 0.3 * p[0] + 0.59 * p[1] + 0.11 * p[2];
    pts.sort_by(|a, b| key(a).total_cmp(&key(b)));
    let mut centres: Vec<[f32; 3]> = (0..K).map(|c| pts[(2 * c + 1) * count / (2 * K)]).collect();
    let mut sizes = [0usize; K];
    let mut assign = vec![0usize; count];
    for iter in 0..ITERATIONS {
        let mut changed = false;
        let mut sum = [[0.0f32; 3]; K];
        sizes = [0; K];
        for (i, p) in pts.iter().enumerate() {
            let mut best = 0;
            let mut bd = f32::MAX;
            for (c, ctr) in centres.iter().enumerate() {
                let d = dist2(*p, *ctr);
                if d < bd {
                    bd = d;
                    best = c;
                }
            }
            if assign[i] != best || iter == 0 {
                changed = true;
                assign[i] = best;
            }
            sizes[best] += 1;
            for ch in 0..3 {
                sum[best][ch] += p[ch];
            }
        }
        for c in 0..K {
            if sizes[c] > 0 {
                let m = sizes[c] as f32;
                centres[c] = [sum[c][0] / m, sum[c][1] / m, sum[c][2] / m];
            }
        }
        if !changed {
            break;
        }
    }

    // Largest first (ties: lower index), then merge near-duplicates.
    let mut order: Vec<usize> = (0..K).filter(|&c| sizes[c] > 0).collect();
    order.sort_by(|&a, &b| sizes[b].cmp(&sizes[a]).then(a.cmp(&b)));
    let mut merged: Vec<([f32; 3], f32)> = Vec::new();
    for c in order {
        let w = sizes[c] as f32;
        if let Some(m) = merged
            .iter_mut()
            .find(|m| dist2(m.0, centres[c]) < MERGE_DISTANCE * MERGE_DISTANCE)
        {
            let t = m.1 + w;
            for ch in 0..3 {
                m.0[ch] = (m.0[ch] * m.1 + centres[c][ch] * w) / t;
            }
            m.1 = t;
        } else {
            merged.push((centres[c], w));
        }
    }
    merged.sort_by(|a, b| b.1.total_cmp(&a.1));
    let to_u8 = |c: [f32; 3]| [0, 1, 2].map(|i| c[i].round().clamp(0.0, 255.0) as u8);
    let mut out = [[0u8; 3]; 3];
    for (i, o) in out.iter_mut().enumerate() {
        let m = merged.get(i).or_else(|| merged.last());
        *o = m.map_or([0; 3], |m| to_u8(m.0));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> Small {
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                rgb.push(f(x, y));
            }
        }
        let lightness = rgb.iter().map(|p| f32::from(p[1]) / 2.55).collect();
        Small { width: w, height: h, rgb, lightness }
    }

    #[test]
    fn grey_is_not_colourful_vivid_is() {
        let grey = solid(32, 32, |x, _| [(x * 8) as u8; 3]);
        let vivid = solid(32, 32, |x, y| match (x / 4 + y / 4) % 4 {
            0 => [255, 0, 0],
            1 => [0, 255, 0],
            2 => [0, 0, 255],
            _ => [255, 255, 0],
        });
        let g = colourfulness(&grey);
        let v = colourfulness(&vivid);
        assert!(g < 1.0, "grey = {g}");
        assert!(v > 60.0, "vivid = {v}");
        assert!(v <= 100.0);
    }

    #[test]
    fn palette_orders_by_frequency() {
        // 75 % red, 25 % blue.
        let s = solid(40, 40, |x, _| if x < 30 { [200, 30, 30] } else { [20, 30, 210] });
        let p = palette(&s);
        assert!(p[0][0] > 150 && p[0][2] < 80, "{p:?}");
        assert!(p.iter().any(|c| c[2] > 150 && c[0] < 80), "{p:?}");
        // Same image with the proportions swapped flips the order.
        let s = solid(40, 40, |x, _| if x < 10 { [200, 30, 30] } else { [20, 30, 210] });
        let p = palette(&s);
        assert!(p[0][2] > 150 && p[0][0] < 80, "{p:?}");
    }

    #[test]
    fn palette_is_deterministic_and_pads_flat_images() {
        let s = solid(16, 16, |_, _| [10, 120, 60]);
        assert_eq!(palette(&s), [[10, 120, 60]; 3]);
        let t = solid(50, 50, |x, y| [(x * 5) as u8, (y * 5) as u8, 90]);
        assert_eq!(palette(&t), palette(&t));
    }
}
