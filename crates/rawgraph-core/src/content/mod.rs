//! Content metadata of a picture (#143): measured values such as brightness, hue, sharpness or the
//! dominant colours, stored per image in `CaptureInfo` and used for the Metadata panel, the gallery
//! sort, the Metadata Filter and the Timeline.
//!
//! Every value is measured on the same neutral picture, a [`Small`]: the RAW decoded with the as-shot
//! white balance, the default display transform and no node edits, at most [`MAX_EDGE`] px on the long
//! edge (rendered files are decoded and shrunk the same way). The maths of the basic values lives in
//! `basic`; sharpness / noise, colourfulness / palette and the similarity hash live in `detail`,
//! `colour` and `similar`.

mod basic;
pub mod colour;
pub mod detail;
pub mod similar;

use crate::color::{acescg_to_rec709, srgb_oetf, to_f32};
use crate::ImageBuf;

/// Version of the content maths. Raise it when a measurement changes so that stored values are
/// computed again once.
pub const CONTENT_VERSION: u8 = 1;
/// Version of the AI content values (persons, faces, sky, subject).
pub const AI_CONTENT_VERSION: u8 = 1;
/// Longest edge of the analysed picture.
pub const MAX_EDGE: u32 = 1024;

/// The analysed picture: display-referred sRGB 8-bit, long edge <= [`MAX_EDGE`] px.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Small {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<[u8; 3]>,
    /// CIE L* 0..100 of every pixel.
    pub lightness: Vec<f32>,
}

/// CIE L* (0..100) of an sRGB 8-bit pixel (D65).
pub fn lightness_of(rgb: [u8; 3]) -> f32 {
    let t = basic::linear_table();
    let y = 0.2126 * t[usize::from(rgb[0])] + 0.7152 * t[usize::from(rgb[1])] + 0.0722 * t[usize::from(rgb[2])];
    (116.0 * basic::lab_f(y) - 16.0).clamp(0.0, 100.0)
}

impl Small {
    /// The picture from a decoded scene-referred ACEScg image: shrunk with a box filter in linear light,
    /// then shown with a soft-highlight display transform (Rec.709 primaries, extended Reinhard with white
    /// point 8, sRGB curve). The background pass uses the viewer's own default transform instead (the core
    /// crate cannot reach it) and enters through [`Small::from_rgba8`]; this one serves tests and callers
    /// without the display crate.
    pub fn from_image(img: &ImageBuf) -> Small {
        let img = img.downscale_box(MAX_EDGE);
        let m = to_f32(&acescg_to_rec709());
        let soft = |x: f32| {
            let x = if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0e6) };
            x * (1.0 + x / 64.0) / (1.0 + x)
        };
        let mut rgba = Vec::with_capacity(img.data().len());
        for p in img.data().as_chunks::<4>().0 {
            for row in &m {
                let lin = row[0] * p[0] + row[1] * p[1] + row[2] * p[2];
                rgba.push((srgb_oetf(soft(lin)).clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
            }
            rgba.push(255);
        }
        Small::from_rgba8(img.width(), img.height(), &rgba)
    }

    /// The picture from an sRGB RGBA8 buffer, shrunk with a box filter to at most [`MAX_EDGE`] px on the
    /// long edge. A buffer that is too short or an empty size gives an empty picture.
    pub fn from_rgba8(w: u32, h: u32, rgba: &[u8]) -> Small {
        let (wu, hu) = (w as usize, h as usize);
        if w == 0 || h == 0 || rgba.len() < wu.saturating_mul(hu).saturating_mul(4) {
            return Small::default();
        }
        let f = w.max(h).div_ceil(MAX_EDGE).max(1) as usize;
        let (sw, sh) = ((wu / f).max(1), (hu / f).max(1));
        let mut rgb = Vec::with_capacity(sw * sh);
        for y in 0..sh {
            for x in 0..sw {
                let mut acc = [0u32; 3];
                let mut n = 0u32;
                for sy in (y * f)..((y * f + f).min(hu)) {
                    let row = sy * wu;
                    for sx in (x * f)..((x * f + f).min(wu)) {
                        let o = (row + sx) * 4;
                        acc[0] += u32::from(rgba[o]);
                        acc[1] += u32::from(rgba[o + 1]);
                        acc[2] += u32::from(rgba[o + 2]);
                        n += 1;
                    }
                }
                let n = n.max(1);
                rgb.push([((acc[0] + n / 2) / n) as u8, ((acc[1] + n / 2) / n) as u8, ((acc[2] + n / 2) / n) as u8]);
            }
        }
        let lightness = rgb.iter().map(|p| lightness_of(*p)).collect();
        Small { width: sw as u32, height: sh as u32, rgb, lightness }
    }

    pub fn is_empty(&self) -> bool {
        self.rgb.is_empty()
    }
}

/// The measured values of one picture (definitions: `basic` for the first eight, `detail`, `colour` and
/// `similar` for the rest).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContentStats {
    pub brightness: f32,
    pub saturation: f32,
    pub hue: f32,
    pub hue_strength: f32,
    pub contrast: f32,
    pub clip_high: f32,
    pub clip_low: f32,
    pub warmth: f32,
    pub sharpness: f32,
    pub noise: f32,
    pub colourfulness: f32,
    pub palette: [[u8; 3]; 3],
    pub sim_hash: u64,
}

/// All content values of a picture. An empty picture gives all zeros.
pub fn analyse(small: &Small) -> ContentStats {
    if small.is_empty() {
        return ContentStats::default();
    }
    let b = basic::measure(small);
    ContentStats {
        brightness: b.brightness,
        saturation: b.saturation,
        hue: b.hue,
        hue_strength: b.hue_strength,
        contrast: b.contrast,
        clip_high: b.clip_high,
        clip_low: b.clip_low,
        warmth: b.warmth,
        sharpness: detail::sharpness(small),
        noise: detail::noise(small),
        colourfulness: colour::colourfulness(small),
        palette: colour::palette(small),
        sim_hash: similar::sim_hash(small),
    }
}

/// Values found by the AI passes, always measured on the source picture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AiContent {
    pub persons: u16,
    pub faces: u16,
    /// Faces with closed eyes.
    pub eyes_closed: u16,
    pub sky_share: f32,
    pub subject_brightness: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        (0..w * h).flat_map(|_| [rgb[0], rgb[1], rgb[2], 255]).collect()
    }

    #[test]
    fn big_pictures_are_boxed_down_to_the_limit() {
        let s = Small::from_rgba8(3000, 1500, &solid(3000, 1500, [200, 120, 40]));
        assert!(s.width.max(s.height) <= MAX_EDGE, "{}x{}", s.width, s.height);
        assert_eq!(s.rgb.len(), (s.width * s.height) as usize);
        assert_eq!(s.lightness.len(), s.rgb.len());
        assert_eq!(s.rgb[0], [200, 120, 40]);
        let keep = Small::from_rgba8(640, 480, &solid(640, 480, [1, 2, 3]));
        assert_eq!((keep.width, keep.height), (640, 480));
    }

    #[test]
    fn the_box_filter_averages_blocks() {
        // 2048 x 2: factor 2, left half black, right half white: every block is uniform.
        let (w, h) = (2048u32, 2u32);
        let rgba: Vec<u8> = (0..h).flat_map(|_| (0..w).flat_map(|x| if x < 1024 { [0, 0, 0, 255] } else { [255, 255, 255, 255] })).collect();
        let s = Small::from_rgba8(w, h, &rgba);
        assert_eq!((s.width, s.height), (1024, 1));
        assert_eq!(s.rgb[0], [0, 0, 0]);
        assert_eq!(s.rgb[1023], [255, 255, 255]);
        // A checkerboard of black and white averages to mid grey.
        let rgba: Vec<u8> = (0..2).flat_map(|y| (0..2048u32).flat_map(move |x| if (x + y).is_multiple_of(2) { [0, 0, 0, 255] } else { [255, 255, 255, 255] })).collect();
        let s = Small::from_rgba8(2048, 2, &rgba);
        assert_eq!(s.rgb[0], [128, 128, 128]);
    }

    #[test]
    fn bad_buffers_give_an_empty_picture() {
        assert!(Small::from_rgba8(0, 4, &[]).is_empty());
        assert!(Small::from_rgba8(4, 4, &[0; 8]).is_empty());
        assert_eq!(analyse(&Small::default()), ContentStats::default());
    }

    #[test]
    fn lightness_of_the_extremes() {
        assert!(lightness_of([0, 0, 0]).abs() < 0.01);
        assert!((lightness_of([255, 255, 255]) - 100.0).abs() < 0.05);
        assert!((lightness_of([128, 128, 128]) - 53.6).abs() < 0.3);
    }

    #[test]
    fn a_linear_image_is_shown_before_it_is_measured() {
        // 18 % grey in ACEScg is a mid tone, white (1.0) is bright but below the clip, black is black.
        let mut img = ImageBuf::new(2, 1);
        img.set_pixel(0, 0, [0.18, 0.18, 0.18, 1.0]);
        img.set_pixel(1, 0, [0.0, 0.0, 0.0, 1.0]);
        let s = Small::from_image(&img);
        assert_eq!((s.width, s.height), (2, 1));
        assert!(s.lightness[0] > 40.0 && s.lightness[0] < 70.0, "{}", s.lightness[0]);
        assert!(s.lightness[1] < 0.5);
    }
}
