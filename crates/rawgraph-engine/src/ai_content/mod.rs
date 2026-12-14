//! AI content values of one picture (#143): persons, faces, closed eyes, sky share and subject
//! brightness. Always measured on the SOURCE picture (a neutral decode, long edge <= [`LONG_EDGE`]),
//! never on an edited one.
//!
//! Models (all downloaded on first use through [`crate::onnx`], same folder / SHA-256 check as the
//! AI Mask models, see `docs/onnx.md`):
//! * sky share: the AI Mask sky model ([`crate::ai_mask::sky`]), % of mask pixels > 0.5;
//! * persons: the AI Mask person model, connected components of the matte (> 0.5) that cover at
//!   least [`MIN_PERSON_SHARE`] of the picture;
//! * subject brightness: the AI Mask subject model, mean L* weighted by the mask; when the mask is
//!   (nearly) empty the OVERALL mean L* is stored instead;
//! * faces: YuNet ([`face`]), run on tiles of the 2048 px picture so small faces in group shots are found;
//! * closed eyes: MediaPipe face landmarks ([`eyes`]), eye aspect ratio of both eyes < 0.2.
//!
//! [`analyse_batch`] runs the models one after the other over a batch of pictures (not picture by
//! picture) because the engine keeps ONE loaded session: five model switches per batch, not per picture.
#![cfg_attr(not(feature = "depth-model"), allow(dead_code))]

pub mod eyes;
pub mod face;

use rawgraph_core::{AiContent, ImageBuf, MaskBuf};

use crate::onnx::{self, ModelError, ModelSpec};
use crate::CancelToken;

/// Long edge of the picture the face / eye models see (small faces in group shots need more than 1024 px).
pub const LONG_EDGE: u32 = 2048;
/// Mask values above this count as selected.
pub const MASK_THRESHOLD: f32 = 0.5;
/// A person-matte component smaller than this share of the picture is not a person.
pub const MIN_PERSON_SHARE: f32 = 0.005;
/// A subject mask with less total weight than this share of the picture counts as empty.
pub const EMPTY_SUBJECT_SHARE: f32 = 0.001;

/// The analysed picture: sRGB 8-bit at up to [`LONG_EDGE`] for the models, plus the L* plane of the
/// small (<= 1024 px) analysed picture of the content pass for the brightness values.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Interleaved RGB, `width * height * 3`.
    pub rgb: Vec<u8>,
    /// CIE L* (0..100) of the small picture, `light_width * light_height` values.
    pub lightness: Vec<f32>,
    pub light_width: u32,
    pub light_height: u32,
}

impl Picture {
    /// `img` is the linear ACEScg decode; `lightness` is `Small::lightness` of the same decode.
    pub fn new(img: &ImageBuf, light_width: u32, light_height: u32, lightness: Vec<f32>) -> Result<Picture, ModelError> {
        if lightness.len() != light_width as usize * light_height as usize || lightness.is_empty() {
            return Err(crate::ai_mask::failed("invalid lightness plane"));
        }
        let planes = crate::ai_mask::srgb_planes(img.width(), img.height(), img.data())?;
        let rgb = planes.iter().map(|v| (v * 255.0 + 0.5) as u8).collect();
        Ok(Picture { width: img.width(), height: img.height(), rgb, lightness, light_width, light_height })
    }

    /// Interleaved sRGB 0..1 (the models' input format).
    pub(crate) fn srgb(&self) -> Vec<f32> {
        self.rgb.iter().map(|v| f32::from(*v) / 255.0).collect()
    }
}

/// Percentage (0..100) of mask pixels above [`MASK_THRESHOLD`].
pub fn sky_share(mask: &MaskBuf) -> f32 {
    if mask.data.is_empty() {
        return 0.0;
    }
    let sky = mask.data.iter().filter(|v| **v > MASK_THRESHOLD).count();
    sky as f32 * 100.0 / mask.data.len() as f32
}

/// Number of 4-connected components of `mask > 0.5` whose area is at least `min_share` of the mask
/// (`0.0` counts every component, single pixels included).
pub fn count_components(mask: &MaskBuf, min_share: f32) -> u16 {
    let (w, h) = (mask.width as usize, mask.height as usize);
    if w == 0 || h == 0 || mask.data.len() != w * h {
        return 0;
    }
    let min_area = (w * h) as f32 * min_share;
    let mut seen = vec![false; w * h];
    let mut stack: Vec<usize> = Vec::new();
    let mut count = 0_u16;
    for start in 0..w * h {
        if seen[start] || mask.data[start] <= MASK_THRESHOLD {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let mut area = 0_usize;
        while let Some(i) = stack.pop() {
            area += 1;
            let (x, y) = (i % w, i / w);
            let mut neighbours = [usize::MAX; 4];
            if x > 0 {
                neighbours[0] = i - 1;
            }
            if x + 1 < w {
                neighbours[1] = i + 1;
            }
            if y > 0 {
                neighbours[2] = i - w;
            }
            if y + 1 < h {
                neighbours[3] = i + w;
            }
            for j in neighbours {
                if j != usize::MAX && !seen[j] && mask.data[j] > MASK_THRESHOLD {
                    seen[j] = true;
                    stack.push(j);
                }
            }
        }
        if area as f32 >= min_area {
            count = count.saturating_add(1);
        }
    }
    count
}

/// Mean L* weighted by `mask` (both one value per pixel of the same plane). A mask with (almost) no
/// weight, or one of another size, gives the overall mean L* instead.
pub fn subject_brightness(mask: &[f32], lightness: &[f32]) -> f32 {
    let n = lightness.len();
    if n == 0 {
        return 0.0;
    }
    let overall = (lightness.iter().map(|l| f64::from(*l)).sum::<f64>() / n as f64) as f32;
    if mask.len() != n {
        return overall;
    }
    let weight_of = |m: f32| if m.is_finite() { f64::from(m.clamp(0.0, 1.0)) } else { 0.0 };
    let weight: f64 = mask.iter().map(|m| weight_of(*m)).sum();
    if weight < n as f64 * f64::from(EMPTY_SUBJECT_SHARE) {
        return overall;
    }
    let sum: f64 = mask.iter().zip(lightness).map(|(m, l)| weight_of(*m) * f64::from(*l)).sum();
    (sum / weight) as f32
}

/// Whether the model file is on disk with its exact size (cheap; no hash, never downloads).
pub fn model_present(spec: &ModelSpec) -> bool {
    std::fs::metadata(onnx::model_path(spec)).is_ok_and(|m| m.len() == spec.size)
}

/// The three AI Mask models the sky / person / subject values need are downloaded (the user has
/// used an AI Mask node). The small face models are fetched by the first analysis itself.
pub fn mask_models_present() -> bool {
    [crate::ai_mask::sky::MODEL, crate::ai_mask::person::MODEL, crate::ai_mask::subject::MODEL].iter().all(model_present)
}

#[cfg(feature = "depth-model")]
fn checkpoint(pause: &dyn Fn(), cancel: &CancelToken) -> Result<(), ModelError> {
    pause();
    if cancel.is_cancelled() {
        Err(ModelError::Cancelled)
    } else {
        Ok(())
    }
}

/// Runs `spec` on one input tensor and returns every output as (name, flat data).
#[cfg(feature = "depth-model")]
pub(crate) fn run_named(spec: &ModelSpec, cancel: &CancelToken, shape: [usize; 4], input: Vec<f32>) -> Result<Vec<(String, Vec<f32>)>, ModelError> {
    use crate::ai_mask::failed;
    onnx::with_session(spec, cancel, |session| {
        let name = session.inputs().first().ok_or_else(|| failed("the model has no input"))?.name().to_owned();
        let names: Vec<String> = session.outputs().iter().map(|o| o.name().to_owned()).collect();
        let tensor = ort::value::Tensor::from_array((shape, input)).map_err(|e| failed(format!("cannot prepare the input: {e}")))?;
        let guard = onnx::CancelGuard::new(cancel)?;
        let result = match session.run_with_options(ort::inputs![name.as_str() => tensor], guard.options()) {
            Ok(o) => o,
            Err(_) if cancel.is_cancelled() => return Err(ModelError::Cancelled),
            Err(e) => return Err(failed(format!("inference failed: {e}"))),
        };
        let mut out = Vec::with_capacity(names.len());
        for (i, n) in names.into_iter().enumerate() {
            let data = result[i].try_extract_tensor::<f32>().map(|(_, d)| d.to_vec()).map_err(|e| failed(format!("unexpected model output: {e}")))?;
            out.push((n, data));
        }
        Ok(out)
    })
}

/// Measures every picture of the batch. `pause` is called before each model run (the caller waits
/// there while the user renders). Any model failure (download, load, inference) fails the batch.
#[cfg(feature = "depth-model")]
pub fn analyse_batch(pictures: &[Picture], cancel: &CancelToken, pause: &dyn Fn()) -> Result<Vec<AiContent>, ModelError> {
    use crate::ai_mask::{person, sky, subject};
    let mut out: Vec<AiContent> = pictures.iter().map(|_| AiContent::default()).collect();
    for (p, o) in pictures.iter().zip(out.iter_mut()) {
        checkpoint(pause, cancel)?;
        let mask = sky::run(&p.srgb(), p.width as usize, p.height as usize, cancel)?;
        o.sky_share = sky_share(&mask);
    }
    for (p, o) in pictures.iter().zip(out.iter_mut()) {
        checkpoint(pause, cancel)?;
        let mask = person::run(&p.srgb(), p.width as usize, p.height as usize, 1, cancel)?;
        o.persons = count_components(&mask, MIN_PERSON_SHARE);
    }
    for (p, o) in pictures.iter().zip(out.iter_mut()) {
        checkpoint(pause, cancel)?;
        let mask = subject::run(&p.srgb(), p.width as usize, p.height as usize, 1, cancel)?;
        let mask = rawgraph_fx::resize_mask(&mask, p.light_width, p.light_height);
        o.subject_brightness = subject_brightness(&mask.data, &p.lightness);
    }
    let mut faces: Vec<Vec<face::Face>> = Vec::with_capacity(pictures.len());
    for (p, o) in pictures.iter().zip(out.iter_mut()) {
        let found = face::detect(p, cancel, pause)?;
        o.faces = u16::try_from(found.len()).unwrap_or(u16::MAX);
        faces.push(found);
    }
    for ((p, o), f) in pictures.iter().zip(out.iter_mut()).zip(&faces) {
        o.eyes_closed = eyes::count_closed(p, f, cancel, pause)?;
    }
    Ok(out)
}

/// Without the `depth-model` feature there is no model: always an error.
#[cfg(not(feature = "depth-model"))]
pub fn analyse_batch(_pictures: &[Picture], _cancel: &CancelToken, _pause: &dyn Fn()) -> Result<Vec<AiContent>, ModelError> {
    Err(ModelError::Failed(crate::ai_mask::UNAVAILABLE.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(w: u32, h: u32, on: &[(u32, u32)]) -> MaskBuf {
        let mut m = MaskBuf::new(w, h, 0.0);
        for &(x, y) in on {
            m.data[(y * w + x) as usize] = 1.0;
        }
        m
    }

    fn block(m: &mut MaskBuf, x0: u32, y0: u32, bw: u32, bh: u32) {
        for y in y0..y0 + bh {
            for x in x0..x0 + bw {
                m.data[(y * m.width + x) as usize] = 0.9;
            }
        }
    }

    #[test]
    fn sky_share_is_the_percentage_above_one_half() {
        let mut m = MaskBuf::new(10, 10, 0.0);
        for v in m.data.iter_mut().take(25) {
            *v = 0.51;
        }
        for v in m.data.iter_mut().skip(25).take(10) {
            *v = 0.5; // not above
        }
        assert!((sky_share(&m) - 25.0).abs() < 1e-4);
        assert_eq!(sky_share(&MaskBuf::new(0, 0, 0.0)), 0.0);
        assert!((sky_share(&MaskBuf::new(4, 4, 1.0)) - 100.0).abs() < 1e-4);
    }

    #[test]
    fn components_are_counted_by_size() {
        let mut m = MaskBuf::new(100, 100, 0.0);
        block(&mut m, 5, 5, 20, 30); // 600 px = 6 %
        block(&mut m, 60, 10, 15, 15); // 225 px = 2.25 %
        block(&mut m, 80, 80, 6, 6); // 36 px = 0.36 %: too small
        assert_eq!(count_components(&m, MIN_PERSON_SHARE), 2);
        assert_eq!(count_components(&m, 0.0), 3);
        assert_eq!(count_components(&MaskBuf::new(10, 10, 0.0), MIN_PERSON_SHARE), 0);
        // Exactly 0.5 % (50 of 10 000 px) counts, one pixel less does not.
        let mut edge = MaskBuf::new(100, 100, 0.0);
        block(&mut edge, 0, 0, 10, 5);
        block(&mut edge, 50, 50, 7, 7); // 49 px
        assert_eq!(count_components(&edge, MIN_PERSON_SHARE), 1);
    }

    #[test]
    fn diagonal_pixels_are_not_connected_and_a_ring_is_one_component() {
        let m = mask(4, 4, &[(0, 0), (1, 1), (2, 2), (3, 3)]);
        assert_eq!(count_components(&m, 0.0), 4);
        let mut ring = MaskBuf::new(20, 20, 0.0);
        block(&mut ring, 2, 2, 16, 16);
        for y in 6..14 {
            for x in 6..14 {
                ring.data[y * 20 + x] = 0.0;
            }
        }
        assert_eq!(count_components(&ring, MIN_PERSON_SHARE), 1);
    }

    #[test]
    fn wrong_sized_masks_count_nothing() {
        let m = MaskBuf { width: 4, height: 4, data: vec![1.0; 3] };
        assert_eq!(count_components(&m, 0.0), 0);
    }

    #[test]
    fn subject_brightness_is_weighted_by_the_mask() {
        let lightness = [10.0, 20.0, 60.0, 90.0];
        // Only the last two pixels, the 60 at half weight: (0.5 * 60 + 90) / 1.5 = 80.
        let b = subject_brightness(&[0.0, 0.0, 0.5, 1.0], &lightness);
        assert!((b - 80.0).abs() < 1e-3, "{b}");
        // A full mask is the plain mean.
        let all = subject_brightness(&[1.0; 4], &lightness);
        assert!((all - 45.0).abs() < 1e-3, "{all}");
    }

    #[test]
    fn an_empty_or_mismatched_subject_mask_gives_the_overall_brightness() {
        let lightness = [10.0, 20.0, 60.0, 90.0];
        assert!((subject_brightness(&[0.0; 4], &lightness) - 45.0).abs() < 1e-3);
        assert!((subject_brightness(&[1.0; 3], &lightness) - 45.0).abs() < 1e-3);
        assert!((subject_brightness(&[f32::NAN; 4], &lightness) - 45.0).abs() < 1e-3);
        assert_eq!(subject_brightness(&[], &[]), 0.0);
    }

    #[test]
    fn the_picture_checks_its_lightness_plane() {
        let img = ImageBuf::new(2, 2);
        assert!(Picture::new(&img, 2, 2, vec![50.0; 3]).is_err());
        let p = Picture::new(&img, 2, 2, vec![50.0; 4]).unwrap();
        assert_eq!((p.width, p.height, p.rgb.len()), (2, 2, 12));
        assert_eq!(p.srgb().len(), 12);
    }

    #[cfg(not(feature = "depth-model"))]
    #[test]
    fn without_the_feature_the_analysis_is_unavailable() {
        assert!(analyse_batch(&[], &CancelToken::new(), &|| {}).is_err());
    }
}
