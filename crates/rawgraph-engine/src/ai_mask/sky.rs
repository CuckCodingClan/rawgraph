//! Sky model: EoMT-S panoptic segmentation (COCO, 133 classes), ONNX export by `jessolmstead`
//! of the published `tue-mps` weights (MIT). The sky mask is the semantic score of the class
//! `sky-other-merged` (index 119): `sum_q softmax(class_logits[q])[119] * sigmoid(mask_logits[q])`.
//!
//! Input `pixel_values` 1x3x640x640: the picture letterboxed to 640 on its long side, black
//! padding at the bottom / right, ImageNet mean / std. Outputs: class logits 1x200x134 and mask
//! logits 1x200x160x160 (one quarter of the input). The input size is fixed by the export, so
//! Quality does not apply to Sky.
#![cfg_attr(not(feature = "depth-model"), allow(dead_code))]

use rawgraph_core::MaskBuf;

use super::failed;
use crate::depth::resize_bicubic;
use crate::onnx::{ModelError, ModelSpec};
#[cfg(feature = "depth-model")]
use crate::CancelToken;

/// EoMT-S COCO panoptic 640 (MIT), pinned revision `c30732066a8e738b971a458906af01ca02174728`.
pub const EOMT_S_COCO_640: ModelSpec = ModelSpec {
    id: "eomt-s-coco-640",
    name: "EoMT-S COCO (sky)",
    license: "MIT",
    url: "https://huggingface.co/jessolmstead/greycard-sky/resolve/c30732066a8e738b971a458906af01ca02174728/eomt-s-coco-640.onnx",
    file_name: "eomt-s-coco-640-c307320.onnx",
    size: 96_025_182,
    sha256: "805ed0fb363784811a7f3979335c2c64a7d40f91ae943326f79a56ff477f372d",
};

pub const MODEL: ModelSpec = EOMT_S_COCO_640;

const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];
pub const INPUT: usize = 640;
pub const QUERIES: usize = 200;
/// 133 COCO panoptic classes plus "no object".
pub const CLASSES: usize = 134;
/// Side of the mask logits.
pub const MASK_SIDE: usize = 160;
/// `sky-other-merged` in the model's `id2label`.
pub const SKY_CLASS: usize = 119;

/// Size the picture gets inside the 640 square (long side 640, aspect preserved).
pub fn letterbox_size(w: usize, h: usize) -> (usize, usize) {
    let scale = INPUT as f64 / w.max(h).max(1) as f64;
    let fit = |side: usize| ((side as f64 * scale).round() as usize).clamp(1, INPUT);
    (fit(w), fit(h))
}

/// Interleaved sRGB (`w` x `h`) -> NCHW 640 x 640 input, black padding.
pub fn preprocess(srgb: &[f32], w: usize, h: usize) -> Vec<f32> {
    let (nw, nh) = letterbox_size(w, h);
    let small = resize_bicubic(srgb, w, h, 3, nw, nh);
    let plane = INPUT * INPUT;
    let mut nchw = vec![0.0_f32; 3 * plane];
    for c in 0..3 {
        nchw[c * plane..(c + 1) * plane].fill((0.0 - MEAN[c]) / STD[c]);
    }
    for (i, px) in small.as_chunks::<3>().0.iter().enumerate() {
        let (x, y) = (i % nw, i / nw);
        for c in 0..3 {
            nchw[c * plane + y * INPUT + x] = (px[c].clamp(0.0, 1.0) - MEAN[c]) / STD[c];
        }
    }
    nchw
}

/// Class logits (queries x classes) and mask logits (queries x 160 x 160) -> sky score plane
/// of the picture area only (the letterbox padding is cut off).
pub fn postprocess(class_logits: &[f32], mask_logits: &[f32], w: usize, h: usize) -> Result<MaskBuf, ModelError> {
    if class_logits.len() != QUERIES * CLASSES || mask_logits.len() != QUERIES * MASK_SIDE * MASK_SIDE {
        return Err(failed("invalid model output"));
    }
    if class_logits.iter().chain(mask_logits).any(|v| !v.is_finite()) {
        return Err(failed("invalid model output"));
    }
    // Per query: probability of the sky class (softmax over the 134 outputs).
    let sky: Vec<f32> = class_logits
        .chunks(CLASSES)
        .map(|row| {
            let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let sum: f32 = row.iter().map(|v| (v - max).exp()).sum();
            (row[SKY_CLASS] - max).exp() / sum
        })
        .collect();
    let plane = MASK_SIDE * MASK_SIDE;
    let mut score = vec![0.0_f32; plane];
    for (q, &p) in sky.iter().enumerate() {
        if p < 0.01 {
            continue;
        }
        for (s, &m) in score.iter_mut().zip(&mask_logits[q * plane..(q + 1) * plane]) {
            *s += p / (1.0 + (-m).exp());
        }
    }
    let (vw, vh) = letterbox_size(w, h);
    let (cw, ch) = ((vw * MASK_SIDE).div_ceil(INPUT).clamp(1, MASK_SIDE), (vh * MASK_SIDE).div_ceil(INPUT).clamp(1, MASK_SIDE));
    let mut data = Vec::with_capacity(cw * ch);
    for row in score.chunks(MASK_SIDE).take(ch) {
        data.extend(row[..cw].iter().map(|v| v.clamp(0.0, 1.0)));
    }
    Ok(MaskBuf { width: cw as u32, height: ch as u32, data })
}

#[cfg(feature = "depth-model")]
pub fn run(srgb: &[f32], w: usize, h: usize, cancel: &CancelToken) -> Result<MaskBuf, ModelError> {
    let input = preprocess(srgb, w, h);
    let out = super::run_model(&MODEL, cancel, [1, 3, INPUT, INPUT], input, 2)?;
    postprocess(&out[0], &out[1], w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_pin_is_the_documented_revision() {
        assert!(MODEL.url.contains("c30732066a8e738b971a458906af01ca02174728") && MODEL.url.ends_with("eomt-s-coco-640.onnx"));
        assert_eq!((MODEL.size, MODEL.license), (96_025_182, "MIT"));
    }

    #[test]
    fn letterbox_fits_the_long_side() {
        assert_eq!(letterbox_size(6000, 4000), (640, 427));
        assert_eq!(letterbox_size(4000, 6000), (427, 640));
        assert_eq!(letterbox_size(640, 640), (640, 640));
        assert_eq!(letterbox_size(1, 1), (640, 640));
    }

    #[test]
    fn preprocess_pads_with_black_after_the_picture() {
        let srgb = [1.0_f32; 8 * 4 * 3];
        let x = preprocess(&srgb, 8, 4);
        assert_eq!(x.len(), 3 * INPUT * INPUT);
        let white = (1.0 - MEAN[0]) / STD[0];
        let black = (0.0 - MEAN[0]) / STD[0];
        assert!((x[10 * INPUT + 10] - white).abs() < 1e-3);
        // 8x4 -> 640x320: rows below 320 are padding.
        assert!((x[400 * INPUT + 10] - black).abs() < 1e-6);
    }

    /// Logits that put query 0 on the sky class with a mask covering the left half.
    fn fake_outputs() -> (Vec<f32>, Vec<f32>) {
        let mut cls = vec![-10.0_f32; QUERIES * CLASSES];
        cls[SKY_CLASS] = 10.0;
        for q in 1..QUERIES {
            cls[q * CLASSES + 5] = 10.0; // some other class
        }
        let mut masks = vec![10.0_f32; QUERIES * MASK_SIDE * MASK_SIDE];
        for y in 0..MASK_SIDE {
            for x in MASK_SIDE / 2..MASK_SIDE {
                masks[y * MASK_SIDE + x] = -10.0;
            }
        }
        (cls, masks)
    }

    #[test]
    fn postprocess_scores_the_sky_class_and_crops_the_padding() {
        let (cls, masks) = fake_outputs();
        let m = postprocess(&cls, &masks, 8, 4).unwrap();
        // 8x4 picture: 640x320 inside the square -> 160x80 of the mask.
        assert_eq!((m.width, m.height), (160, 80));
        assert!(m.data[10] > 0.99, "left half is sky: {}", m.data[10]);
        assert!(m.data[150] < 0.01, "right half is not: {}", m.data[150]);
        assert!(m.data.iter().all(|v| (0.0..=1.0).contains(v)));
        assert!(postprocess(&cls[1..], &masks, 8, 4).is_err());
        assert!(postprocess(&cls, &masks[1..], 8, 4).is_err());
        let mut bad = cls.clone();
        bad[0] = f32::NAN;
        assert!(postprocess(&bad, &masks, 8, 4).is_err());
    }

    #[test]
    fn a_frame_without_a_sky_query_gives_an_empty_mask() {
        let (mut cls, masks) = fake_outputs();
        cls[SKY_CLASS] = -10.0;
        cls[5] = 10.0;
        let m = postprocess(&cls, &masks, 4, 4).unwrap();
        assert!(m.data.iter().all(|&v| v < 0.01));
    }
}
