//! Content statistics of a picture (#143): brightness, saturation, dominant hue, contrast, clipping and
//! warmth, computed from an 8-bit sRGB RGBA buffer (the unedited preview / thumbnail of an image).
//!
//! Definitions (all measured on a copy downscaled to at most [`MAX_EDGE`] px on the long edge, by
//! nearest-neighbour sampling, so the cost does not depend on the picture size):
//!
//! * `brightness` 0..100: mean CIE L* (perceptual lightness, D65, sRGB decoded to linear light first).
//! * `saturation` 0..100: mean HSV saturation `(max - min) / max` of the *meaningful* pixels. A pixel is
//!   meaningful when its largest channel is >= 16 and its smallest is <= 240 (near-black and near-white
//!   pixels have no usable hue or saturation). No meaningful pixel: 0.
//! * `hue` 0..360 degrees: circular mean of the HSV hue of the meaningful pixels, each weighted by its
//!   saturation. 0 when there is no dominant hue (see `hue_strength`).
//! * `hue_strength` 0..100: length of the saturation-weighted mean hue vector, divided by the number of
//!   meaningful pixels. 100 = one fully saturated colour, 0 = grey or hues that cancel out.
//! * `contrast` 0..100: p95 - p5 of the L* distribution of all pixels.
//! * `clip_high` %: share of pixels with any channel >= 254.
//! * `clip_low` %: share of pixels whose gamma-encoded Rec.709 luma is <= 2/255.
//! * `warmth` -100..100: mean CIE b* (blue-yellow axis) of all pixels, clamped. Negative = cool / blue,
//!   positive = warm / yellow-orange.

use std::sync::OnceLock;

/// Longest edge of the buffer the statistics are measured on.
pub const MAX_EDGE: usize = 256;

/// Number of bins of the L* histogram behind the percentiles.
const BINS: usize = 1000;

/// The content statistics of one picture (see the module docs for each definition).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ContentStats {
    pub brightness: f32,
    pub saturation: f32,
    pub hue: f32,
    pub hue_strength: f32,
    pub contrast: f32,
    pub clip_high: f32,
    pub clip_low: f32,
    pub warmth: f32,
}

/// sRGB byte -> linear light.
fn linear_table() -> &'static [f32; 256] {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0.0f32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let c = i as f32 / 255.0;
            *v = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        }
        t
    })
}

/// The CIE Lab helper `f(t)`.
fn lab_f(t: f32) -> f32 {
    if t > 0.008_856 {
        t.cbrt()
    } else {
        7.787 * t + 16.0 / 116.0
    }
}

/// HSV hue in degrees (0..360) of a pixel with `max > min`.
fn hue_degrees(r: f32, g: f32, b: f32, max: f32, min: f32) -> f32 {
    let d = max - min;
    let h = if max == r {
        (g - b) / d
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0).rem_euclid(360.0)
}

/// Statistics of a `width` x `height` RGBA8 picture (sRGB). A buffer shorter than `width * height * 4`
/// or an empty picture gives all zeros.
pub fn content_stats(width: usize, height: usize, rgba8: &[u8]) -> ContentStats {
    if width == 0 || height == 0 || rgba8.len() < width.saturating_mul(height).saturating_mul(4) {
        return ContentStats::default();
    }
    let long = width.max(height);
    let (sw, sh) = if long <= MAX_EDGE { (width, height) } else { ((width * MAX_EDGE / long).max(1), (height * MAX_EDGE / long).max(1)) };
    let lin = linear_table();

    let (mut n, mut n_meaningful, mut n_high, mut n_low) = (0u32, 0u32, 0u32, 0u32);
    let (mut sum_l, mut sum_b, mut sum_sat) = (0.0f64, 0.0f64, 0.0f64);
    let (mut vx, mut vy) = (0.0f64, 0.0f64);
    let mut hist = [0u32; BINS];

    for sy in 0..sh {
        let y = ((sy * 2 + 1) * height / (sh * 2)).min(height - 1);
        for sx in 0..sw {
            let x = ((sx * 2 + 1) * width / (sw * 2)).min(width - 1);
            let o = (y * width + x) * 4;
            let (r8, g8, b8) = (rgba8[o], rgba8[o + 1], rgba8[o + 2]);
            n += 1;
            if r8 >= 254 || g8 >= 254 || b8 >= 254 {
                n_high += 1;
            }
            // Rec.709 luma of the encoded values, in units of 1/10000 of a code value.
            if 2126 * u32::from(r8) + 7152 * u32::from(g8) + 722 * u32::from(b8) <= 20_000 {
                n_low += 1;
            }
            let (lr, lg, lb) = (lin[usize::from(r8)], lin[usize::from(g8)], lin[usize::from(b8)]);
            let y_lin = 0.2126 * lr + 0.7152 * lg + 0.0722 * lb;
            let z_lin = 0.0193 * lr + 0.1192 * lg + 0.9505 * lb;
            let fy = lab_f(y_lin);
            let l_star = 116.0 * fy - 16.0;
            let b_star = 200.0 * (fy - lab_f(z_lin / 1.088_83));
            sum_l += f64::from(l_star);
            sum_b += f64::from(b_star);
            let bin = ((l_star / 100.0) * (BINS - 1) as f32).round().clamp(0.0, (BINS - 1) as f32) as usize;
            hist[bin] += 1;

            let (r, g, b) = (f32::from(r8), f32::from(g8), f32::from(b8));
            let (max, min) = (r.max(g).max(b), r.min(g).min(b));
            if max >= 16.0 && min <= 240.0 {
                n_meaningful += 1;
                if max > min {
                    let sat = (max - min) / max;
                    sum_sat += f64::from(sat);
                    let h = hue_degrees(r, g, b, max, min).to_radians();
                    vx += f64::from(sat) * f64::from(h.cos());
                    vy += f64::from(sat) * f64::from(h.sin());
                }
            }
        }
    }

    let nf = f64::from(n);
    let percentile = |p: f64| -> f32 {
        let target = (p * nf).ceil().max(1.0) as u32;
        let mut acc = 0u32;
        for (i, c) in hist.iter().enumerate() {
            acc += *c;
            if acc >= target {
                return i as f32 / (BINS - 1) as f32 * 100.0;
            }
        }
        100.0
    };

    let (saturation, hue, hue_strength) = if n_meaningful == 0 {
        (0.0, 0.0, 0.0)
    } else {
        let m = f64::from(n_meaningful);
        let strength = ((vx * vx + vy * vy).sqrt() / m * 100.0).clamp(0.0, 100.0);
        let hue = if strength > 1e-9 { vy.atan2(vx).to_degrees().rem_euclid(360.0) } else { 0.0 };
        ((sum_sat / m * 100.0).clamp(0.0, 100.0) as f32, hue as f32, strength as f32)
    };

    ContentStats {
        brightness: (sum_l / nf).clamp(0.0, 100.0) as f32,
        saturation,
        hue,
        hue_strength,
        contrast: (percentile(0.95) - percentile(0.05)).clamp(0.0, 100.0),
        clip_high: (f64::from(n_high) / nf * 100.0) as f32,
        clip_low: (f64::from(n_low) / nf * 100.0) as f32,
        warmth: (sum_b / nf).clamp(-100.0, 100.0) as f32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, rgb: [u8; 3]) -> Vec<u8> {
        (0..w * h).flat_map(|_| [rgb[0], rgb[1], rgb[2], 255]).collect()
    }

    fn near(a: f32, b: f32, tol: f32) -> bool {
        (a - b).abs() <= tol
    }

    #[test]
    fn black_is_dark_clipped_low_and_colourless() {
        let s = content_stats(8, 8, &solid(8, 8, [0, 0, 0]));
        assert!(near(s.brightness, 0.0, 0.01));
        assert!(near(s.saturation, 0.0, 0.01) && near(s.hue_strength, 0.0, 0.01));
        assert!(near(s.clip_low, 100.0, 0.01) && near(s.clip_high, 0.0, 0.01));
        assert!(near(s.contrast, 0.0, 0.2) && near(s.warmth, 0.0, 0.5));
    }

    #[test]
    fn white_is_bright_clipped_high_and_colourless() {
        let s = content_stats(8, 8, &solid(8, 8, [255, 255, 255]));
        assert!(near(s.brightness, 100.0, 0.05));
        assert!(near(s.clip_high, 100.0, 0.01) && near(s.clip_low, 0.0, 0.01));
        assert!(near(s.saturation, 0.0, 0.01) && near(s.hue_strength, 0.0, 0.01));
        assert!(near(s.warmth, 0.0, 0.5));
    }

    #[test]
    fn mid_grey_has_perceptual_lightness_and_no_hue() {
        let s = content_stats(16, 16, &solid(16, 16, [128, 128, 128]));
        assert!(near(s.brightness, 53.6, 0.3), "{}", s.brightness);
        assert!(near(s.saturation, 0.0, 0.01) && near(s.hue_strength, 0.0, 0.01));
        assert!(near(s.clip_high, 0.0, 0.01) && near(s.clip_low, 0.0, 0.01));
        assert!(near(s.contrast, 0.0, 0.2));
    }

    #[test]
    fn pure_red_is_saturated_hue_zero_and_warm() {
        let s = content_stats(8, 8, &solid(8, 8, [255, 0, 0]));
        assert!(near(s.brightness, 53.2, 0.3), "{}", s.brightness);
        assert!(near(s.saturation, 100.0, 0.01) && near(s.hue_strength, 100.0, 0.01));
        assert!(near(s.hue, 0.0, 0.01), "{}", s.hue);
        assert!(s.warmth > 50.0, "{}", s.warmth);
        assert!(near(s.clip_high, 100.0, 0.01));
    }

    #[test]
    fn pure_blue_is_hue_240_and_cool() {
        let s = content_stats(8, 8, &solid(8, 8, [0, 0, 255]));
        assert!(near(s.hue, 240.0, 0.01), "{}", s.hue);
        assert!(s.warmth < -50.0, "{}", s.warmth);
        assert!(near(s.warmth.abs(), s.warmth.abs().min(100.0), 1e-6), "stays within -100..100");
    }

    #[test]
    fn half_red_half_blue_has_a_weak_mean_hue() {
        let (w, h) = (10, 4);
        let mut px = Vec::new();
        for _ in 0..h {
            for x in 0..w {
                px.extend(if x < w / 2 { [255, 0, 0, 255] } else { [0, 0, 255, 255] });
            }
        }
        let s = content_stats(w, h, &px);
        assert!(near(s.saturation, 100.0, 0.01));
        assert!(near(s.hue_strength, 50.0, 0.1), "{}", s.hue_strength);
        assert!(near(s.hue, 300.0, 0.1), "{}", s.hue);
    }

    #[test]
    fn opposite_hues_cancel_out() {
        // Red and cyan: the vectors cancel, so there is no dominant hue.
        let px: Vec<u8> = [[255u8, 0, 0, 255], [0, 255, 255, 255]].concat();
        let s = content_stats(2, 1, &px);
        assert!(near(s.hue_strength, 0.0, 0.1), "{}", s.hue_strength);
        assert!(near(s.saturation, 100.0, 0.01));
    }

    #[test]
    fn gradient_has_mid_brightness_and_wide_contrast() {
        let (w, h) = (256usize, 4usize);
        let mut px = Vec::new();
        for _ in 0..h {
            for x in 0..w {
                px.extend([x as u8, x as u8, x as u8, 255]);
            }
        }
        let s = content_stats(w, h, &px);
        assert!(s.brightness > 40.0 && s.brightness < 60.0, "{}", s.brightness);
        assert!(s.contrast > 75.0, "{}", s.contrast);
        assert!(near(s.saturation, 0.0, 0.01));
        assert!(s.clip_high > 0.5 && s.clip_high < 2.0, "{}", s.clip_high);
        assert!(s.clip_low > 0.5 && s.clip_low < 3.0, "{}", s.clip_low);
    }

    #[test]
    fn clipped_share_is_measured() {
        let mut px = solid(10, 10, [100, 100, 100]);
        for p in px.chunks_mut(4).take(25) {
            p[0] = 255;
            p[1] = 255;
            p[2] = 254;
        }
        let s = content_stats(10, 10, &px);
        assert!(near(s.clip_high, 25.0, 0.01), "{}", s.clip_high);
        assert!(near(s.clip_low, 0.0, 0.01));
    }

    #[test]
    fn large_pictures_are_downscaled_without_changing_the_result() {
        let big = content_stats(2000, 1000, &solid(2000, 1000, [200, 120, 40]));
        let small = content_stats(20, 10, &solid(20, 10, [200, 120, 40]));
        assert!(near(big.brightness, small.brightness, 0.01));
        assert!(near(big.hue, small.hue, 0.01) && near(big.saturation, small.saturation, 0.01));
        assert!(near(big.hue, 28.0, 1.0), "orange: {}", big.hue);
        assert!(big.warmth > 20.0);
    }

    #[test]
    fn dark_and_bright_extremes_do_not_count_towards_colour() {
        // A near-black "red" pixel and a near-white "pink" one carry no hue; the one orange pixel does.
        let px: Vec<u8> = [[12u8, 0, 0, 255], [255, 250, 250, 255], [200, 100, 0, 255]].concat();
        let s = content_stats(3, 1, &px);
        assert!(near(s.hue_strength, 100.0, 0.1), "{}", s.hue_strength);
        assert!(near(s.saturation, 100.0, 0.1), "{}", s.saturation);
    }

    #[test]
    fn bad_buffers_give_zeros() {
        assert_eq!(content_stats(0, 4, &[]), ContentStats::default());
        assert_eq!(content_stats(4, 4, &[0; 8]), ContentStats::default());
    }
}
