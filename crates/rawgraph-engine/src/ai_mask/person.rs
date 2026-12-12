//! Person model: MODNet portrait matting, ONNX export of `Xenova/modnet` (Apache-2.0).
//!
//! Input `input` 1x3xHxW (RGB mapped to -1..1, both sides a multiple of 32, aspect preserved,
//! shortest side set by the quality), output `output` 1x1xHxW alpha matte in 0..1.
//! MODNet is trained on portraits: it finds people, not arbitrary figures in a crowd.
#![cfg_attr(not(feature = "depth-model"), allow(dead_code))]

use rawgraph_core::MaskBuf;

use super::{failed, to_nchw};
use crate::onnx::{ModelError, ModelSpec};
#[cfg(feature = "depth-model")]
use crate::CancelToken;

/// MODNet (Apache-2.0), pinned revision `fa2fa546052fba4c08921230a26cc69a333fca12`.
pub const MODNET: ModelSpec = ModelSpec {
    id: "modnet",
    name: "MODNet (person)",
    license: "Apache-2.0",
    url: "https://huggingface.co/Xenova/modnet/resolve/fa2fa546052fba4c08921230a26cc69a333fca12/onnx/model.onnx",
    file_name: "modnet-fa2fa54.onnx",
    size: 25_888_640,
    sha256: "07c308cf0fc7e6e8b2065a12ed7fc07e1de8febb7dc7839d7b7f15dd66584df9",
};

pub const MODEL: ModelSpec = MODNET;

/// Shortest side of the model input for Low, Medium and High.
const SHORT_SIDES: [f64; 3] = [384.0, 512.0, 768.0];
const MULTIPLE: f64 = 32.0;

/// Model input size for a `width` x `height` frame: the shortest side becomes the quality's
/// size, both sides are rounded to a multiple of 32 (at least 32).
pub fn input_size(width: u32, height: u32, quality: usize) -> (usize, usize) {
    let scale = SHORT_SIDES[quality.min(2)] / f64::from(width.min(height).max(1));
    let snap = |side: u32| ((f64::from(side) * scale / MULTIPLE).round() * MULTIPLE).max(MULTIPLE) as usize;
    (snap(width), snap(height))
}

/// Interleaved sRGB (`w` x `h`) -> NCHW model input of `nw` x `nh`.
pub fn preprocess(srgb: &[f32], w: usize, h: usize, nw: usize, nh: usize) -> Vec<f32> {
    to_nchw(srgb, w, h, nw, nh, [0.5; 3], [0.5; 3])
}

/// Alpha matte (`nw` x `nh`) -> mask plane.
pub fn postprocess(alpha: &[f32], nw: usize, nh: usize) -> Result<MaskBuf, ModelError> {
    if alpha.len() != nw * nh || alpha.iter().any(|v| !v.is_finite()) {
        return Err(failed("invalid model output"));
    }
    Ok(MaskBuf { width: nw as u32, height: nh as u32, data: alpha.iter().map(|v| v.clamp(0.0, 1.0)).collect() })
}

#[cfg(feature = "depth-model")]
pub fn run(srgb: &[f32], w: usize, h: usize, quality: usize, cancel: &CancelToken) -> Result<MaskBuf, ModelError> {
    let (nw, nh) = input_size(w as u32, h as u32, quality);
    let input = preprocess(srgb, w, h, nw, nh);
    let out = super::run_model(&MODEL, cancel, [1, 3, nh, nw], input, 1)?;
    postprocess(&out[0], nw, nh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_pin_is_the_documented_revision() {
        assert!(MODEL.url.contains("fa2fa546052fba4c08921230a26cc69a333fca12") && MODEL.url.ends_with("onnx/model.onnx"));
        assert_eq!((MODEL.size, MODEL.license), (25_888_640, "Apache-2.0"));
    }

    #[test]
    fn input_size_keeps_the_aspect_and_snaps_to_32() {
        assert_eq!(input_size(6000, 4000, 1), (768, 512));
        assert_eq!(input_size(4000, 6000, 1), (512, 768));
        assert_eq!(input_size(1000, 1000, 0), (384, 384));
        for (w, h, q) in [(333, 777, 0), (7000, 300, 2), (1, 1, 1), (1920, 1080, 2)] {
            let (nw, nh) = input_size(w, h, q);
            assert!(nw % 32 == 0 && nh % 32 == 0 && nw >= 32 && nh >= 32, "{w}x{h}: {nw}x{nh}");
        }
    }

    #[test]
    fn preprocess_maps_to_minus_one_one() {
        let x = preprocess(&[1.0, 0.0, 0.5].repeat(16), 4, 4, 32, 32);
        assert!((x[0] - 1.0).abs() < 1e-4 && (x[32 * 32] + 1.0).abs() < 1e-4 && x[2 * 32 * 32].abs() < 1e-4);
    }

    #[test]
    fn postprocess_clamps_and_validates() {
        let m = postprocess(&[-0.5, 0.25, 1.5, 1.0], 2, 2).unwrap();
        assert!(m.data.iter().zip([0.0, 0.25, 1.0, 1.0]).all(|(a, b)| (a - b).abs() < 1e-6));
        assert!(postprocess(&[0.0; 3], 2, 2).is_err());
        assert!(postprocess(&[f32::INFINITY; 4], 2, 2).is_err());
    }
}
