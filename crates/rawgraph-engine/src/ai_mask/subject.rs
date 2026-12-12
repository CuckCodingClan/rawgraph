//! Subject (salient object) model: BiRefNet-lite, ONNX export of `onnx-community` (MIT).
//!
//! Input `input_image` 1x3xSxS (the whole frame squashed to a square, ImageNet mean / std, the
//! upstream preprocessor config of the pinned revision), output `output_image` logits, squashed
//! back through a sigmoid. Background is the inverse of this mask.
#![cfg_attr(not(feature = "depth-model"), allow(dead_code))]

use rawgraph_core::MaskBuf;

use super::{failed, to_nchw};
use crate::onnx::{ModelError, ModelSpec};
#[cfg(feature = "depth-model")]
use crate::CancelToken;

/// BiRefNet-lite (MIT), pinned revision `de15b22ba131738a16dff04aab8bdf8dc32e3ac1`.
pub const BIREFNET_LITE: ModelSpec = ModelSpec {
    id: "birefnet-lite",
    name: "BiRefNet lite (subject)",
    license: "MIT",
    url: "https://huggingface.co/onnx-community/BiRefNet_lite-ONNX/resolve/de15b22ba131738a16dff04aab8bdf8dc32e3ac1/onnx/model.onnx",
    file_name: "birefnet-lite-de15b22.onnx",
    size: 224_005_088,
    sha256: "5600024376f572a557870a5eb0afb1e5961636bef4e1e22132025467d0f03333",
};

pub const MODEL: ModelSpec = BIREFNET_LITE;

const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];
/// Model input side for Low, Medium and High (the export's own size is the last).
const SIDES: [usize; 3] = [512, 768, 1024];

/// Model input side of a quality choice (clamped).
pub fn input_side(quality: usize) -> usize {
    SIDES[quality.min(2)]
}

/// Interleaved sRGB (`w` x `h`) -> NCHW model input of `side` x `side`.
pub fn preprocess(srgb: &[f32], w: usize, h: usize, side: usize) -> Vec<f32> {
    to_nchw(srgb, w, h, side, side, MEAN, STD)
}

/// Logits (`side` x `side`) -> probability plane.
pub fn postprocess(logits: &[f32], side: usize) -> Result<MaskBuf, ModelError> {
    if logits.len() != side * side || logits.iter().any(|v| !v.is_finite()) {
        return Err(failed("invalid model output"));
    }
    let data = logits.iter().map(|&v| 1.0 / (1.0 + (-v).exp())).collect();
    Ok(MaskBuf { width: side as u32, height: side as u32, data })
}

#[cfg(feature = "depth-model")]
pub fn run(srgb: &[f32], w: usize, h: usize, quality: usize, cancel: &CancelToken) -> Result<MaskBuf, ModelError> {
    let infer = |side: usize| -> Result<MaskBuf, ModelError> {
        let input = preprocess(srgb, w, h, side);
        let out = super::run_model(&MODEL, cancel, [1, 3, side, side], input, 1)?;
        postprocess(&out[0], side)
    };
    let side = input_side(quality);
    match infer(side) {
        // The export may be fixed to its native size: retry once at it when inference was rejected.
        Err(ModelError::Failed(m)) if m.contains("inference failed") && side != SIDES[2] && !cancel.is_cancelled() => infer(SIDES[2]),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_pin_is_the_documented_revision() {
        assert!(MODEL.url.contains("de15b22ba131738a16dff04aab8bdf8dc32e3ac1") && MODEL.url.ends_with("onnx/model.onnx"));
        assert_eq!((MODEL.size, MODEL.license), (224_005_088, "MIT"));
    }

    #[test]
    fn quality_picks_the_input_side() {
        assert_eq!((input_side(0), input_side(1), input_side(2), input_side(9)), (512, 768, 1024, 1024));
    }

    #[test]
    fn preprocess_normalises_with_imagenet_statistics() {
        let srgb = [0.5_f32; 4 * 4 * 3];
        let x = preprocess(&srgb, 4, 4, 32);
        assert_eq!(x.len(), 3 * 32 * 32);
        for (c, (mean, std)) in MEAN.iter().zip(STD).enumerate() {
            let want = (0.5 - mean) / std;
            assert!((x[c * 32 * 32 + 100] - want).abs() < 1e-4);
        }
    }

    #[test]
    fn postprocess_applies_a_sigmoid() {
        let m = postprocess(&[0.0, 10.0, -10.0, 2.0], 2).unwrap();
        assert!((m.data[0] - 0.5).abs() < 1e-6 && m.data[1] > 0.999 && m.data[2] < 0.001);
        assert!(postprocess(&[0.0; 3], 2).is_err());
        assert!(postprocess(&[f32::NAN; 4], 2).is_err());
    }
}
