//! The basic content values (#143), measured on a [`Small`] (display-referred sRGB 8-bit).
//!
//! * `brightness` 0..100: mean CIE L* (D65, sRGB decoded to linear light first).
//! * `saturation` 0..100: mean HSV saturation `(max - min) / max` of the *meaningful* pixels. A pixel is
//!   meaningful when its largest channel is >= 16 and its smallest is <= 240 (near-black and near-white
//!   pixels have no usable hue or saturation). No meaningful pixel: 0.
//! * `hue` 0..360 degrees: circular mean of the HSV hue of the meaningful pixels, each weighted by its
//!   saturation. 0 when there is no dominant hue (see `hue_strength`).
//! * `hue_strength` 0..100: length of the saturation-weighted mean hue vector divided by the number of
//!   meaningful pixels. 100 = one fully saturated colour, 0 = grey or hues that cancel out. Below
//!   `MIN_HUE_STRENGTH` the Hue filter key counts the image as missing.
//! * `contrast` 0..100: p95 - p5 of the L* distribution of all pixels.
//! * `clip_high` %: share of pixels with any channel >= 254.
//! * `clip_low` %: share of pixels whose gamma-encoded Rec.709 luma is <= 2/255.
//! * `warmth` -100..100: mean CIE b* of all pixels, clamped. Negative = cool / blue, positive = warm.

use std::sync::OnceLock;

use super::Small;

/// Number of bins of the L* histogram behind the percentiles.
const BINS: usize = 1000;

/// The values of this module.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Basic {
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
pub(super) fn linear_table() -> &'static [f32; 256] {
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
pub(super) fn lab_f(t: f32) -> f32 {
    if t > 0.008_856 {
        t.cbrt()
    } else {
        7.787 * t + 16.0 / 116.0
    }
}

/// HSV hue in degrees (0..360) of a pixel with `max > min`.
fn hue_degrees(c: [u8; 3], max: u8, min: u8) -> f32 {
    let (r, g, b) = (f32::from(c[0]), f32::from(c[1]), f32::from(c[2]));
    let d = f32::from(max - min);
    let h = if max == c[0] {
        (g - b) / d
    } else if max == c[1] {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0).rem_euclid(360.0)
}

/// The basic values of a picture (all zeros for an empty one).
pub(super) fn measure(small: &Small) -> Basic {
    let n = small.rgb.len().min(small.lightness.len());
    if n == 0 {
        return Basic::default();
    }
    let lin = linear_table();
    let (mut n_meaningful, mut n_high, mut n_low) = (0u32, 0u32, 0u32);
    let (mut sum_l, mut sum_b, mut sum_sat) = (0.0f64, 0.0f64, 0.0f64);
    let (mut vx, mut vy) = (0.0f64, 0.0f64);
    let mut hist = [0u32; BINS];

    for (px, l_star) in small.rgb.iter().zip(&small.lightness) {
        let (r8, g8, b8) = (px[0], px[1], px[2]);
        if r8 >= 254 || g8 >= 254 || b8 >= 254 {
            n_high += 1;
        }
        // Rec.709 luma of the encoded values in units of 1/10000 of a code value.
        if 2126 * u32::from(r8) + 7152 * u32::from(g8) + 722 * u32::from(b8) <= 20_000 {
            n_low += 1;
        }
        let (lr, lg, lb) = (lin[usize::from(r8)], lin[usize::from(g8)], lin[usize::from(b8)]);
        let y_lin = 0.2126 * lr + 0.7152 * lg + 0.0722 * lb;
        let z_lin = 0.0193 * lr + 0.1192 * lg + 0.9505 * lb;
        sum_b += f64::from(200.0 * (lab_f(y_lin) - lab_f(z_lin / 1.088_83)));
        sum_l += f64::from(*l_star);
        let bin = ((l_star / 100.0) * (BINS - 1) as f32).round().clamp(0.0, (BINS - 1) as f32) as usize;
        hist[bin] += 1;

        let (max, min) = (r8.max(g8).max(b8), r8.min(g8).min(b8));
        if max >= 16 && min <= 240 {
            n_meaningful += 1;
            if max > min {
                let sat = f64::from(max - min) / f64::from(max);
                sum_sat += sat;
                let h = f64::from(hue_degrees(*px, max, min)).to_radians();
                vx += sat * h.cos();
                vy += sat * h.sin();
            }
        }
    }

    let nf = n as f64;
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

    Basic {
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

    fn small_of(w: u32, h: u32, px: impl Fn(u32, u32) -> [u8; 3]) -> Small {
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let p = px(x, y);
                rgba.extend([p[0], p[1], p[2], 255]);
            }
        }
        Small::from_rgba8(w, h, &rgba)
    }

    fn solid(w: u32, h: u32, rgb: [u8; 3]) -> Small {
        small_of(w, h, |_, _| rgb)
    }

    fn near(a: f32, b: f32, tol: f32) -> bool {
        (a - b).abs() <= tol
    }

    #[test]
    fn black_is_dark_clipped_low_and_colourless() {
        let s = measure(&solid(8, 8, [0, 0, 0]));
        assert!(near(s.brightness, 0.0, 0.01));
        assert!(near(s.saturation, 0.0, 0.01) && near(s.hue_strength, 0.0, 0.01));
        assert!(near(s.clip_low, 100.0, 0.01) && near(s.clip_high, 0.0, 0.01));
        assert!(near(s.contrast, 0.0, 0.2) && near(s.warmth, 0.0, 0.5));
    }

    #[test]
    fn white_is_bright_clipped_high_and_colourless() {
        let s = measure(&solid(8, 8, [255, 255, 255]));
        assert!(near(s.brightness, 100.0, 0.05));
        assert!(near(s.clip_high, 100.0, 0.01) && near(s.clip_low, 0.0, 0.01));
        assert!(near(s.saturation, 0.0, 0.01) && near(s.hue_strength, 0.0, 0.01));
        assert!(near(s.warmth, 0.0, 0.5));
    }

    #[test]
    fn mid_grey_has_perceptual_lightness_and_no_hue() {
        let s = measure(&solid(16, 16, [128, 128, 128]));
        assert!(near(s.brightness, 53.6, 0.3), "{}", s.brightness);
        assert!(near(s.saturation, 0.0, 0.01) && near(s.hue_strength, 0.0, 0.01));
        assert!(near(s.clip_high, 0.0, 0.01) && near(s.clip_low, 0.0, 0.01));
        assert!(near(s.contrast, 0.0, 0.2));
    }

    #[test]
    fn pure_red_is_saturated_hue_zero_and_warm() {
        let s = measure(&solid(8, 8, [255, 0, 0]));
        assert!(near(s.brightness, 53.2, 0.3), "{}", s.brightness);
        assert!(near(s.saturation, 100.0, 0.01) && near(s.hue_strength, 100.0, 0.01));
        assert!(near(s.hue, 0.0, 0.01), "{}", s.hue);
        assert!(s.warmth > 50.0, "{}", s.warmth);
        assert!(near(s.clip_high, 100.0, 0.01));
    }

    #[test]
    fn pure_blue_is_hue_240_and_cool() {
        let s = measure(&solid(8, 8, [0, 0, 255]));
        assert!(near(s.hue, 240.0, 0.01), "{}", s.hue);
        assert!(s.warmth < -50.0 && s.warmth >= -100.0, "{}", s.warmth);
    }

    #[test]
    fn half_red_half_blue_has_a_weak_mean_hue() {
        let s = measure(&small_of(10, 4, |x, _| if x < 5 { [255, 0, 0] } else { [0, 0, 255] }));
        assert!(near(s.saturation, 100.0, 0.01));
        assert!(near(s.hue_strength, 50.0, 0.1), "{}", s.hue_strength);
        assert!(near(s.hue, 300.0, 0.1), "{}", s.hue);
    }

    #[test]
    fn opposite_hues_cancel_out() {
        let s = measure(&small_of(2, 1, |x, _| if x == 0 { [255, 0, 0] } else { [0, 255, 255] }));
        assert!(near(s.hue_strength, 0.0, 0.1), "{}", s.hue_strength);
        assert!(near(s.saturation, 100.0, 0.01));
    }

    #[test]
    fn gradient_has_mid_brightness_and_wide_contrast() {
        let s = measure(&small_of(256, 4, |x, _| [x as u8; 3]));
        assert!(s.brightness > 40.0 && s.brightness < 60.0, "{}", s.brightness);
        assert!(s.contrast > 75.0, "{}", s.contrast);
        assert!(near(s.saturation, 0.0, 0.01));
        assert!(s.clip_high > 0.5 && s.clip_high < 2.0, "{}", s.clip_high);
        assert!(s.clip_low > 0.5 && s.clip_low < 3.0, "{}", s.clip_low);
    }

    #[test]
    fn clipped_share_is_measured() {
        let s = measure(&small_of(10, 10, |x, y| if y * 10 + x < 25 { [255, 255, 254] } else { [100, 100, 100] }));
        assert!(near(s.clip_high, 25.0, 0.01), "{}", s.clip_high);
        assert!(near(s.clip_low, 0.0, 0.01));
    }

    #[test]
    fn dark_and_bright_extremes_do_not_count_towards_colour() {
        // A near-black "red" pixel and a near-white "pink" one carry no hue; the one orange pixel does.
        let px = [[12u8, 0, 0], [255, 250, 250], [200, 100, 0]];
        let s = measure(&small_of(3, 1, |x, _| px[x as usize]));
        assert!(near(s.hue_strength, 100.0, 0.1), "{}", s.hue_strength);
        assert!(near(s.saturation, 100.0, 0.1), "{}", s.saturation);
    }

    #[test]
    fn orange_is_warm_with_a_hue_of_30() {
        // HSV hue of (200, 120, 40): max = R, so 60 * (G - B) / (max - min) = 60 * 80 / 160 = 30 degrees.
        let s = measure(&solid(30, 20, [200, 120, 40]));
        assert!(near(s.hue, 30.0, 0.01), "{}", s.hue);
        assert!(s.warmth > 20.0);
    }

    #[test]
    fn an_empty_picture_gives_zeros() {
        assert_eq!(measure(&Small::default()), Basic::default());
    }
}
