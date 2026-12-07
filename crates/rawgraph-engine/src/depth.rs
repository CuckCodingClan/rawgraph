//! Depth Map: in-process monocular depth with Depth Anything V2 Small (see [`crate::onnx`]).
//!
//! Pipeline (documented in `docs/depth-estimate.md`):
//! 1. linear ACEScg -> linear sRGB (D60 -> D65), clip to 0..1, sRGB encode (SDR display rendering);
//! 2. bicubic resize, aspect preserving: the dimension closest to 518 becomes 518, both sides are
//!    rounded to a multiple of 14 (the preprocessor config of the pinned model revision);
//! 3. 1/255 (already 0..1), ImageNet mean/std, NCHW;
//! 4. inference (the model outputs relative inverse depth, larger = closer);
//! 5. bicubic resize of the float depth back to the frame, per-image min-max normalisation, then
//!    inverted: black near, white far.
#![cfg_attr(not(feature = "depth-model"), allow(dead_code))]


#[cfg(feature = "depth-model")]
use crate::onnx::CancelGuard;
use crate::onnx::{self, ModelError, ModelSpec};
use crate::CancelToken;

pub use crate::onnx::ModelError as DepthError;

/// The model Depth Map uses.
pub const MODEL: ModelSpec = onnx::DEPTH_ANYTHING_V2_SMALL;

/// Side the model is fed (closest dimension), and the multiple both sides are rounded to.
const TARGET: f64 = 518.0;
const MULTIPLE: f64 = 14.0;
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];
/// Linear ACEScg -> linear Rec.709/sRGB (D60 -> D65), row-major.
pub(crate) const ACESCG_TO_SRGB: [[f32; 3]; 3] = [[1.70505, -0.62179, -0.08326], [-0.13026, 1.14080, -0.01055], [-0.02400, -0.12897, 1.15297]];

fn failed(msg: impl Into<String>) -> ModelError {
    ModelError::Failed(format!("Depth Map: {}", msg.into()))
}

/// Size the model input gets for a `width` x `height` frame (aspect preserving, multiples of 14).
pub fn model_input_size(width: u32, height: u32) -> (usize, usize) {
    let sh = TARGET / f64::from(height);
    let sw = TARGET / f64::from(width);
    let scale = if (1.0 - sh).abs() < (1.0 - sw).abs() { sh } else { sw };
    let snap = |side: u32| ((f64::from(side) * scale / MULTIPLE).round_ties_even() * MULTIPLE).max(MULTIPLE) as usize;
    (snap(width), snap(height))
}

pub(crate) fn srgb_encode(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// Weights of a separable bicubic (a = -0.5, Pillow's filter, widened when shrinking so it
/// antialiases): per output sample the first input index and the normalised weights.
fn bicubic_weights(input: usize, output: usize) -> Vec<(usize, Vec<f32>)> {
    fn cubic(x: f64) -> f64 {
        const A: f64 = -0.5;
        let x = x.abs();
        if x < 1.0 {
            ((A + 2.0) * x - (A + 3.0)) * x * x + 1.0
        } else if x < 2.0 {
            (((x - 5.0) * x + 8.0) * x - 4.0) * A
        } else {
            0.0
        }
    }
    let scale = input as f64 / output as f64;
    let filter_scale = scale.max(1.0);
    let support = 2.0 * filter_scale;
    (0..output)
        .map(|o| {
            let center = (o as f64 + 0.5) * scale;
            let lo = ((center - support + 0.5) as i64).max(0) as usize;
            let hi = (((center + support + 0.5) as i64).max(0) as usize).min(input).max(lo + 1).min(input);
            let mut w: Vec<f64> = (lo..hi).map(|i| cubic((i as f64 - center + 0.5) / filter_scale)).collect();
            let sum: f64 = w.iter().sum();
            if sum.abs() > 1e-12 {
                w.iter_mut().for_each(|v| *v /= sum);
            }
            (lo, w.into_iter().map(|v| v as f32).collect())
        })
        .collect()
}

/// Bicubic resize of an interleaved `channels`-channel f32 image.
pub(crate) fn resize_bicubic(src: &[f32], sw: usize, sh: usize, channels: usize, dw: usize, dh: usize) -> Vec<f32> {
    if (sw, sh) == (dw, dh) {
        return src.to_vec();
    }
    let xs = bicubic_weights(sw, dw);
    let ys = bicubic_weights(sh, dh);
    // Horizontal pass over every source row, then vertical.
    let mut mid = vec![0.0_f32; dw * sh * channels];
    for y in 0..sh {
        let row = &src[y * sw * channels..(y + 1) * sw * channels];
        let out = &mut mid[y * dw * channels..(y + 1) * dw * channels];
        for (x, (lo, w)) in xs.iter().enumerate() {
            for c in 0..channels {
                out[x * channels + c] = w.iter().enumerate().map(|(k, wk)| row[(lo + k) * channels + c] * wk).sum();
            }
        }
    }
    let mut dst = vec![0.0_f32; dw * dh * channels];
    for (y, (lo, w)) in ys.iter().enumerate() {
        let out = &mut dst[y * dw * channels..(y + 1) * dw * channels];
        for (k, wk) in w.iter().enumerate() {
            let row = &mid[(lo + k) * dw * channels..(lo + k + 1) * dw * channels];
            for (o, r) in out.iter_mut().zip(row) {
                *o += r * wk;
            }
        }
    }
    dst
}

/// RGBA f32 (linear ACEScg) -> NCHW f32 model input and its (width, height).
pub fn preprocess(width: u32, height: u32, rgba: &[f32]) -> Result<(Vec<f32>, usize, usize), ModelError> {
    let (w, h) = (width as usize, height as usize);
    let pixels = w.checked_mul(h).ok_or_else(|| failed("image too large"))?;
    if pixels == 0 || rgba.len() != pixels * 4 {
        return Err(failed("invalid image dimensions"));
    }
    if rgba.iter().any(|v| !v.is_finite()) {
        return Err(failed("input contains non-finite pixels"));
    }
    let mut srgb = Vec::with_capacity(pixels * 3);
    for px in rgba.as_chunks::<4>().0 {
        for row in &ACESCG_TO_SRGB {
            srgb.push(srgb_encode((row[0] * px[0] + row[1] * px[1] + row[2] * px[2]).clamp(0.0, 1.0)));
        }
    }
    let (nw, nh) = model_input_size(width, height);
    let small = resize_bicubic(&srgb, w, h, 3, nw, nh);
    let plane = nw * nh;
    let mut nchw = vec![0.0_f32; 3 * plane];
    for (i, px) in small.as_chunks::<3>().0.iter().enumerate() {
        for c in 0..3 {
            // Pillow rounds to 8 bit before the model sees it; match its range.
            nchw[c * plane + i] = (px[c].clamp(0.0, 1.0) - MEAN[c]) / STD[c];
        }
    }
    Ok((nchw, nw, nh))
}

/// Model output (`nw` x `nh`, larger = closer) -> `width` x `height` depth in 0..=1, black near.
pub fn postprocess(output: &[f32], nw: usize, nh: usize, width: u32, height: u32) -> Result<Vec<f32>, ModelError> {
    if output.len() != nw * nh || output.iter().any(|v| !v.is_finite()) {
        return Err(failed("invalid model output"));
    }
    let mut depth = resize_bicubic(output, nw, nh, 1, width as usize, height as usize);
    let (lo, hi) = depth.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    // A flat model output stays flat up to resampling noise.
    if hi - lo > 1e-6 * hi.abs().max(lo.abs()).max(1.0) {
        for v in &mut depth {
            *v = 1.0 - ((*v - lo) / (hi - lo)).clamp(0.0, 1.0);
        }
    } else {
        depth.fill(1.0); // a flat result carries no depth: uniformly far
    }
    Ok(depth)
}

/// Estimates depth for an RGBA f32 (linear ACEScg) image. Returns one sample in 0..=1 per pixel
/// (black near, white far). Downloads and loads the model on first use; `cancel` also stops a
/// running inference.
#[cfg(feature = "depth-model")]
pub fn estimate(width: u32, height: u32, rgba: &[f32], cancel: &CancelToken) -> Result<Vec<f32>, DepthError> {
    estimate_with(width, height, rgba, cancel, |input, nw, nh| {
        onnx::with_session(&MODEL, cancel, |session| {
            let name = session.inputs().first().ok_or_else(|| failed("the model has no input"))?.name().to_owned();
            let tensor = ort::value::Tensor::from_array(([1_usize, 3, nh, nw], input)).map_err(|e| failed(format!("cannot prepare the input: {e}")))?;
            let guard = CancelGuard::new(cancel)?;
            let outputs = match session.run_with_options(ort::inputs![name.as_str() => tensor], guard.options()) {
                Ok(o) => o,
                Err(_) if cancel.is_cancelled() => return Err(ModelError::Cancelled),
                Err(e) => return Err(failed(format!("inference failed: {e}"))),
            };
            let (_, data) = outputs[0].try_extract_tensor::<f32>().map_err(|e| failed(format!("unexpected model output: {e}")))?;
            Ok(data.to_vec())
        })
    })
}

/// Without the `depth-model` feature there is no model: always an error (or `Cancelled`).
#[cfg(not(feature = "depth-model"))]
pub fn estimate(_width: u32, _height: u32, _rgba: &[f32], cancel: &CancelToken) -> Result<Vec<f32>, DepthError> {
    if cancel.is_cancelled() {
        return Err(ModelError::Cancelled);
    }
    Err(ModelError::Failed(format!("Depth Map: {}", onnx::UNAVAILABLE)))
}

/// [`estimate`] with the inference step injected: `infer(nchw_input, width, height)` returns the raw
/// model output (`width` x `height`, larger = closer). Tests pass a fake here; no model is needed.
#[cfg_attr(not(feature = "depth-model"), allow(dead_code))]
fn estimate_with(
    width: u32,
    height: u32,
    rgba: &[f32],
    cancel: &CancelToken,
    infer: impl FnOnce(Vec<f32>, usize, usize) -> Result<Vec<f32>, ModelError>,
) -> Result<Vec<f32>, DepthError> {
    if cancel.is_cancelled() {
        return Err(ModelError::Cancelled);
    }
    let (input, nw, nh) = preprocess(width, height, rgba)?;
    if cancel.is_cancelled() {
        return Err(ModelError::Cancelled);
    }
    let output = infer(input, nw, nh)?;
    if cancel.is_cancelled() {
        return Err(ModelError::Cancelled);
    }
    postprocess(&output, nw, nh, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_size_is_aspect_preserving_multiple_of_14() {
        // Landscape 3:2 and portrait: the side closest to 518 becomes 518.
        assert_eq!(model_input_size(6000, 4000), (784, 518));
        assert_eq!(model_input_size(4000, 6000), (518, 784));
        assert_eq!(model_input_size(518, 518), (518, 518));
        // Tiny frames still give at least one patch.
        let (w, h) = model_input_size(1, 1);
        assert!(w >= 14 && h >= 14 && w % 14 == 0 && h % 14 == 0);
        for (w, h) in [(1920, 1080), (333, 777), (7000, 300)] {
            let (nw, nh) = model_input_size(w, h);
            assert!(nw % 14 == 0 && nh % 14 == 0 && nw >= 14 && nh >= 14, "{w}x{h} -> {nw}x{nh}");
        }
    }

    #[test]
    fn bicubic_keeps_constants_and_normalises_weights() {
        for (i, o) in [(100, 37), (37, 100), (518, 518), (5, 1)] {
            for (_, w) in bicubic_weights(i, o) {
                assert!((w.iter().sum::<f32>() - 1.0).abs() < 1e-5);
            }
        }
        let flat = vec![0.25_f32; 40 * 30 * 3];
        let out = resize_bicubic(&flat, 40, 30, 3, 14, 28);
        assert_eq!(out.len(), 14 * 28 * 3);
        assert!(out.iter().all(|v| (v - 0.25).abs() < 1e-5));
    }

    #[test]
    fn bicubic_reproduces_a_linear_ramp() {
        let ramp: Vec<f32> = (0..64).map(|x| x as f32 / 63.0).collect();
        let out = resize_bicubic(&ramp, 64, 1, 1, 128, 1);
        // Interior samples follow the ramp (edges are clamped by the finite support).
        for (x, v) in out.iter().enumerate().skip(8).take(112) {
            let expect = ((x as f32 + 0.5) / 2.0 - 0.5) / 63.0;
            assert!((v - expect).abs() < 0.01, "{x}: {v} vs {expect}");
        }
    }

    #[test]
    fn preprocess_converts_colour_and_normalises() {
        // Mid grey ACEScg-neutral: sRGB code value of linear 0.18, then ImageNet mean/std.
        let rgba = [0.18_f32, 0.18, 0.18, 1.0].repeat(20 * 10);
        let (x, nw, nh) = preprocess(20, 10, &rgba).unwrap();
        assert_eq!((nw, nh), model_input_size(20, 10));
        assert_eq!(x.len(), 3 * nw * nh);
        let code = srgb_encode(0.18 * (1.70505 - 0.62179 - 0.08326));
        for c in 0..3 {
            let want = (code - MEAN[c]) / STD[c];
            assert!((x[c * nw * nh] - want).abs() < 1e-3, "channel {c}: {} vs {want}", x[c * nw * nh]);
        }
        // HDR highlights clip to white.
        let (hot, ..) = preprocess(1, 1, &[50.0, 50.0, 50.0, 1.0]).unwrap();
        assert!((hot[0] - (1.0 - MEAN[0]) / STD[0]).abs() < 1e-4);
        assert!(preprocess(2, 2, &[0.0; 15]).is_err());
        assert!(preprocess(1, 1, &[f32::NAN, 0.0, 0.0, 1.0]).is_err());
        assert!(preprocess(0, 1, &[]).is_err());
    }

    #[test]
    fn postprocess_normalises_inverts_and_resizes() {
        // Closer (larger model value) must come out darker; range is the full 0..1.
        let out = [0.0_f32, 0.0, 10.0, 10.0].repeat(14 * 7 / 2).into_iter().take(14 * 14).collect::<Vec<_>>();
        let (nw, nh) = (14, 14);
        let mut model = vec![0.0_f32; nw * nh];
        for y in 0..nh {
            for x in 0..nw {
                model[y * nw + x] = if x < nw / 2 { 8.0 } else { 2.0 };
            }
        }
        let _ = out;
        let d = postprocess(&model, nw, nh, 28, 7).unwrap();
        assert_eq!(d.len(), 28 * 7);
        assert!(d.iter().all(|v| (0.0..=1.0).contains(v)));
        let (lo, hi) = d.iter().fold((1.0_f32, 0.0_f32), |(l, h), &v| (l.min(v), h.max(v)));
        assert!((lo - 0.0).abs() < 1e-6 && (hi - 1.0).abs() < 1e-6, "{lo}..{hi}");
        assert!(d[1] < 0.1, "near side is black: {}", d[1]);
        assert!(d[26] > 0.9, "far side is white: {}", d[26]);
        // A flat output has no depth information; it must not divide by zero.
        assert!(postprocess(&vec![3.0; 196], 14, 14, 5, 5).unwrap().iter().all(|v| *v == 1.0));
        assert!(postprocess(&[1.0; 3], 14, 14, 5, 5).is_err());
        assert!(postprocess(&vec![f32::INFINITY; 196], 14, 14, 5, 5).is_err());
    }

    /// Fake session: "depth" grows with the red channel of the (normalised) input, so brighter red = closer.
    fn fake_infer(input: Vec<f32>, nw: usize, nh: usize) -> Result<Vec<f32>, ModelError> {
        assert_eq!(input.len(), 3 * nw * nh);
        Ok(input[..nw * nh].to_vec())
    }

    #[test]
    fn estimate_with_a_fake_session_gives_black_near_white_far_at_frame_size() {
        // Left half bright (model: close), right half dark (far).
        let (w, h) = (40_u32, 20_u32);
        let rgba: Vec<f32> = (0..w * h).flat_map(|i| if i % w < w / 2 { [0.8, 0.8, 0.8, 1.0] } else { [0.02, 0.02, 0.02, 1.0] }).collect();
        let mut seen = None;
        let d = estimate_with(w, h, &rgba, &CancelToken::new(), |i, nw, nh| {
            seen = Some((nw, nh));
            fake_infer(i, nw, nh)
        })
        .unwrap();
        assert_eq!(seen, Some(model_input_size(w, h)));
        assert_eq!(d.len(), (w * h) as usize);
        assert!(d[2] < 0.05 && d[37] > 0.95, "near {} far {}", d[2], d[37]);
        assert!(d.iter().all(|v| (0.0..=1.0).contains(v)));
    }

    #[test]
    fn estimate_with_propagates_errors_and_cancellation() {
        let rgba = [0.1_f32, 0.1, 0.1, 1.0].repeat(4);
        let err = estimate_with(2, 2, &rgba, &CancelToken::new(), |_, _, _| Err(failed("boom"))).unwrap_err();
        assert!(err.to_string().contains("Depth Map: boom"));
        // Wrong output size from the model is rejected, not indexed out of bounds.
        assert!(estimate_with(2, 2, &rgba, &CancelToken::new(), |_, _, _| Ok(vec![0.0; 3])).is_err());
        // Cancelled while "inferring": the result is dropped.
        let cancel = CancelToken::new();
        let c = cancel.clone();
        let r = estimate_with(2, 2, &rgba, &cancel, |i, nw, nh| {
            c.cancel();
            fake_infer(i, nw, nh)
        });
        assert_eq!(r, Err(ModelError::Cancelled));
    }

    #[test]
    fn cancelled_request_returns_before_touching_the_model() {
        let cancel = CancelToken::new();
        cancel.cancel();
        assert_eq!(estimate(1, 1, &[0.0, 0.0, 0.0, 1.0], &cancel), Err(ModelError::Cancelled));
    }
}
