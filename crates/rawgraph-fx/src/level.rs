//! Auto level: the tilt of the dominant near-horizontal / near-vertical lines of a picture.
//!
//! The picture is reduced to a luminance plane of at most [`WORK_EDGE`] pixels on the long edge.
//! Per block of [`BLOCK`] x [`BLOCK`] pixels the structure tensor of the Sobel gradients gives the
//! dominant edge direction and how coherent it is (1 = one straight edge, 0 = texture). Coherent,
//! strong blocks vote with their line direction, folded to the nearest axis (a vertical line counts
//! like a horizontal one), into a histogram over -`max_dev`..`max_dev`. The smoothed histogram's peak,
//! refined by the weighted mean of the votes near it, is the tilt. Without a clear peak (no lines,
//! lines in every direction) the result is `None`.

use rawgraph_core::ImageBuf;

/// Long edge of the luminance plane the analysis works on.
pub const WORK_EDGE: u32 = 1024;
/// Side of a structure-tensor block in pixels of the work plane.
const BLOCK: usize = 8;
/// Histogram bin width in degrees.
const BIN: f32 = 0.1;
/// Blocks below this coherence are texture, not lines.
const MIN_COHERENCE: f32 = 0.75;
/// Share of the accepted vote weight that must lie within +-[`PEAK_HALF`] degrees of the peak.
const MIN_PEAK_SHARE: f32 = 0.2;
const PEAK_HALF: f32 = 1.0;

/// Luminance (square root of the linear value, closer to how edges are seen) on a plane of at most
/// [`WORK_EDGE`] px: box average over `step` x `step` source pixels.
fn luma_plane(img: &ImageBuf) -> (Vec<f32>, usize, usize) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let step = (w.max(h) as u32).div_ceil(WORK_EDGE).max(1) as usize;
    let (pw, ph) = (w / step, h / step);
    let data = img.data();
    let mut out = vec![0.0f32; pw * ph];
    for py in 0..ph {
        for px in 0..pw {
            let mut sum = 0.0;
            for y in py * step..(py + 1) * step {
                for x in px * step..(px + 1) * step {
                    let i = (y * w + x) * 4;
                    let l = 0.25 * data[i] + 0.5 * data[i + 1] + 0.25 * data[i + 2];
                    sum += if l.is_finite() { l.max(0.0) } else { 0.0 };
                }
            }
            out[py * pw + px] = (sum / (step * step) as f32).sqrt();
        }
    }
    (out, pw, ph)
}

/// One vote: the line tilt off the nearest axis (degrees) and its weight.
fn votes(plane: &[f32], w: usize, h: usize, max_dev: f32) -> Vec<(f32, f32)> {
    let at = |x: usize, y: usize| plane[y * w + x];
    let mut out = Vec::new();
    if w < BLOCK + 2 || h < BLOCK + 2 {
        return out;
    }
    let mut blocks = Vec::new();
    let mut by = 1;
    while by + BLOCK < h {
        let mut bx = 1;
        while bx + BLOCK < w {
            let (mut jxx, mut jyy, mut jxy) = (0.0f32, 0.0f32, 0.0f32);
            for y in by..by + BLOCK {
                for x in bx..bx + BLOCK {
                    let gx = (at(x + 1, y - 1) + 2.0 * at(x + 1, y) + at(x + 1, y + 1)) - (at(x - 1, y - 1) + 2.0 * at(x - 1, y) + at(x - 1, y + 1));
                    let gy = (at(x - 1, y + 1) + 2.0 * at(x, y + 1) + at(x + 1, y + 1)) - (at(x - 1, y - 1) + 2.0 * at(x, y - 1) + at(x + 1, y - 1));
                    jxx += gx * gx;
                    jyy += gy * gy;
                    jxy += gx * gy;
                }
            }
            blocks.push((jxx, jyy, jxy));
            bx += BLOCK;
        }
        by += BLOCK;
    }
    // Strong blocks only: above the mean energy (flat sky and soft gradients do not vote).
    let energy: Vec<f32> = blocks.iter().map(|b| b.0 + b.1).collect();
    let mean = energy.iter().sum::<f32>() / energy.len().max(1) as f32;
    if !mean.is_finite() || mean <= 0.0 {
        return out;
    }
    for &(jxx, jyy, jxy) in &blocks {
        let e = jxx + jyy;
        if e < mean {
            continue;
        }
        let coherence = ((jxx - jyy).powi(2) + 4.0 * jxy * jxy).sqrt() / e;
        if coherence < MIN_COHERENCE {
            continue;
        }
        // Dominant gradient direction; the line runs at right angles to it (y down).
        let grad = 0.5 * (2.0 * jxy).atan2(jxx - jyy);
        let line = grad.to_degrees() + 90.0;
        let dev = line - 90.0 * (line / 90.0).round();
        if dev.abs() <= max_dev {
            out.push((dev, e * coherence * coherence));
        }
    }
    out
}

/// The tilt of the picture's dominant near-horizontal / near-vertical lines, in degrees, within
/// `max_dev_deg` of an axis: positive when such a line falls to the right (y grows to the right, i.e.
/// the picture is turned clockwise). Rotating the picture by minus this value levels it. `None`
/// without a clear dominant direction.
pub fn detect_level(img: &ImageBuf, max_dev_deg: f32) -> Option<f32> {
    let max_dev = if max_dev_deg.is_finite() { max_dev_deg.clamp(0.5, 44.0) } else { 20.0 };
    let (plane, w, h) = luma_plane(img);
    let v = votes(&plane, w, h, max_dev);
    let total: f32 = v.iter().map(|x| x.1).sum();
    if v.len() < 4 || !total.is_finite() || total <= 0.0 {
        return None;
    }
    let bins = (2.0 * max_dev / BIN).ceil() as usize + 1;
    let bin_of = |d: f32| (((d + max_dev) / BIN).round() as usize).min(bins - 1);
    let mut hist = vec![0.0f32; bins];
    for &(d, wt) in &v {
        hist[bin_of(d)] += wt;
    }
    // Gaussian smoothing (sigma 3 bins = 0.3 degrees).
    let kernel: Vec<f32> = (-9i32..=9).map(|k| (-(k * k) as f32 / 18.0).exp()).collect();
    let smooth: Vec<f32> = (0..bins)
        .map(|i| {
            kernel
                .iter()
                .enumerate()
                .filter_map(|(k, kw)| (i + k).checked_sub(9).filter(|j| *j < bins).map(|j| hist[j] * kw))
                .sum()
        })
        .collect();
    let peak_bin = smooth.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(i, _)| i)?;
    let peak = peak_bin as f32 * BIN - max_dev;
    let near: Vec<&(f32, f32)> = v.iter().filter(|x| (x.0 - peak).abs() <= PEAK_HALF).collect();
    let near_w: f32 = near.iter().map(|x| x.1).sum();
    if near_w < MIN_PEAK_SHARE * total {
        return None;
    }
    // Refine: weighted mean of the votes within half a degree of the peak.
    let close: Vec<&&(f32, f32)> = near.iter().filter(|x| (x.0 - peak).abs() <= 0.5).collect();
    let cw: f32 = close.iter().map(|x| x.1).sum();
    let refined = if cw > 0.0 { close.iter().map(|x| x.0 * x.1).sum::<f32>() / cw } else { peak };
    refined.is_finite().then_some(refined)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Grey stripes whose lines run at `angle_deg` (y down; positive falls to the right).
    fn stripes(w: u32, h: u32, angle_deg: f32, period: f32) -> ImageBuf {
        let (s, c) = angle_deg.to_radians().sin_cos();
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                // Distance across the lines (the normal of a line along (c, s) is (-s, c)).
                let d = -s * x as f32 + c * y as f32;
                let v = 0.3 + 0.25 * (std::f32::consts::TAU * d / period).sin();
                data.extend_from_slice(&[v, v, v, 1.0]);
            }
        }
        ImageBuf::from_rgba(w, h, data).unwrap()
    }

    // Periods of 40+ px on the work plane keep the Sobel orientation bias well under 0.1 degree.
    #[test]
    fn a_rotated_stripe_pattern_gives_its_angle_back() {
        for angle in [3.0f32, -7.5, 0.0, 12.3, -1.7] {
            let got = detect_level(&stripes(640, 480, angle, 48.0), 20.0).expect("lines found");
            assert!((got - angle).abs() < 0.2, "angle {angle}: got {got}");
        }
    }

    #[test]
    fn near_vertical_lines_count_like_horizontal_ones() {
        let got = detect_level(&stripes(480, 640, 92.0, 48.0), 20.0).expect("lines found");
        assert!((got - 2.0).abs() < 0.2, "got {got}");
        let got = detect_level(&stripes(480, 640, -86.0, 48.0), 20.0).expect("lines found");
        assert!((got - 4.0).abs() < 0.2, "got {got}");
    }

    #[test]
    fn a_large_picture_is_reduced_first_and_still_measured() {
        let got = detect_level(&stripes(2200, 1400, -4.0, 150.0), 20.0).expect("lines found");
        assert!((got + 4.0).abs() < 0.2, "got {got}");
    }

    #[test]
    fn no_lines_or_lines_beyond_the_range_give_nothing() {
        // Noise (a simple LCG): no direction wins.
        let (w, h) = (320u32, 240u32);
        let mut seed = 12345u32;
        let mut data = Vec::new();
        for _ in 0..w * h {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let v = (seed >> 16) as f32 / 65536.0;
            data.extend_from_slice(&[v, v, v, 1.0]);
        }
        assert_eq!(detect_level(&ImageBuf::from_rgba(w, h, data).unwrap(), 20.0), None);
        // A flat picture.
        let flat = ImageBuf::from_rgba(64, 64, vec![0.5; 64 * 64 * 4]).unwrap();
        assert_eq!(detect_level(&flat, 20.0), None);
        // Diagonal lines (30 degrees) are outside +-20.
        assert_eq!(detect_level(&stripes(400, 300, 30.0, 20.0), 20.0), None);
        // A tiny picture.
        assert_eq!(detect_level(&ImageBuf::from_rgba(4, 4, vec![0.5; 64]).unwrap(), 20.0), None);
    }
}
