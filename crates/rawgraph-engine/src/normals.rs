//! MoGe-2 camera-space surface normals, encoded as RawGraph data-map RGB.
#![cfg_attr(not(feature = "depth-model"), allow(dead_code))]

use crate::depth::{resize_bicubic, srgb_encode, ACESCG_TO_SRGB};
#[cfg(feature = "depth-model")]
use crate::onnx::CancelGuard;
use crate::onnx::{self, ModelError, ModelSpec};
use crate::CancelToken;

/// The pinned normal model.
pub const MODEL: ModelSpec = onnx::MOGE_2_VITB_NORMAL;

fn failed(message: impl std::fmt::Display) -> ModelError {
    ModelError::Failed(format!("Normal Map: {message}"))
}

/// Aspect-preserving input dimensions, rounded to 14-pixel patches around the token budget.
pub fn model_input_size(width: u32, height: u32, tokens: usize) -> (usize, usize) {
    let aspect = f64::from(width.max(1)) / f64::from(height.max(1));
    let budget = tokens.max(1) as f64;
    let w = (budget * aspect).sqrt().round().max(1.0) as usize;
    let h = (budget / aspect).sqrt().round().max(1.0) as usize;
    (w * 14, h * 14)
}

fn preprocess(width: u32, height: u32, rgba: &[f32], tokens: usize) -> Result<(Vec<f32>, usize, usize), ModelError> {
    let (w, h) = (width as usize, height as usize);
    let pixels = w.checked_mul(h).and_then(|n| n.checked_mul(4)).ok_or_else(|| failed("image too large"))?;
    if pixels == 0 || rgba.len() != pixels || rgba.iter().any(|v| !v.is_finite()) {
        return Err(failed("invalid image or non-finite pixels"));
    }
    let mut rgb = Vec::with_capacity(pixels / 4 * 3);
    for px in rgba.as_chunks::<4>().0 {
        for row in ACESCG_TO_SRGB {
            rgb.push(srgb_encode((row[0] * px[0] + row[1] * px[1] + row[2] * px[2]).clamp(0.0, 1.0)));
        }
    }
    let (nw, nh) = model_input_size(width, height, tokens);
    let resized = resize_bicubic(&rgb, w, h, 3, nw, nh);
    let mut input = vec![0.0; nw * nh * 3];
    for (i, px) in resized.as_chunks::<3>().0.iter().enumerate() {
        for c in 0..3 { input[c * nw * nh + i] = px[c].clamp(0.0, 1.0); }
    }
    Ok((input, nw, nh))
}

fn encoded(v: [f32; 3]) -> [f32; 4] {
    let v = [v[0], -v[1], -v[2]];
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len <= 1e-12 || !len.is_finite() { return [0.5, 0.5, 1.0, 1.0]; }
    [0.5 + 0.5 * v[0] / len, 0.5 + 0.5 * v[1] / len, 0.5 + 0.5 * v[2] / len, 1.0]
}

// Bilinear sampling uses pixel centres, clamped to edges (align_corners=false).
fn sample(src: &[f32], w: usize, h: usize, channels: usize, x: f32, y: f32, c: usize) -> f32 {
    let x = x.clamp(0.0, (w - 1) as f32);
    let y = y.clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let at = |x, y| src[(y * w + x) * channels + c];
    (at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx) * (1.0 - fy)
        + (at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx) * fy
}

fn postprocess(normal: &[f32], mask: &[f32], nw: usize, nh: usize, width: u32, height: u32) -> Result<Vec<f32>, ModelError> {
    if nw == 0 || nh == 0 || normal.len() != nw * nh * 3 || mask.len() != nw * nh
        || normal.iter().chain(mask).any(|x| !x.is_finite()) {
        return Err(failed("unexpected normal or mask output"));
    }
    let mut out = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let sx = (x as f32 + 0.5) * nw as f32 / width as f32 - 0.5;
            let sy = (y as f32 + 0.5) * nh as f32 / height as f32 - 0.5;
            let pixel = if sample(mask, nw, nh, 1, sx, sy, 0) <= 0.5 {
                [0.5, 0.5, 1.0, 1.0]
            } else {
                encoded(std::array::from_fn(|c| sample(normal, nw, nh, 3, sx, sy, c)))
            };
            out.extend_from_slice(&pixel);
        }
    }
    Ok(out)
}

/// Without the `depth-model` feature there is no model: always an error (or `Cancelled`).
#[cfg(not(feature = "depth-model"))]
pub fn estimate(_width: u32, _height: u32, _rgba: &[f32], _tokens: usize, cancel: &CancelToken) -> Result<Vec<f32>, ModelError> {
    if cancel.is_cancelled() {
        return Err(ModelError::Cancelled);
    }
    Err(failed(onnx::UNAVAILABLE))
}

/// Estimate an opaque encoded normal map from linear ACEScg RGBA pixels.
#[cfg(feature = "depth-model")]
pub fn estimate(width: u32, height: u32, rgba: &[f32], tokens: usize, cancel: &CancelToken) -> Result<Vec<f32>, ModelError> {
    if cancel.is_cancelled() { return Err(ModelError::Cancelled); }
    let (input, nw, nh) = preprocess(width, height, rgba, tokens)?;
    if cancel.is_cancelled() { return Err(ModelError::Cancelled); }
    let (normal, mask) = onnx::with_session(&MODEL, cancel, |session| {
        let image = ort::value::Tensor::from_array(([1_usize, 3, nh, nw], input)).map_err(|e| failed(format!("cannot prepare image: {e}")))?;
        let num_tokens = ort::value::Tensor::from_array(((), vec![tokens as i64])).map_err(|e| failed(format!("cannot prepare token count: {e}")))?;
        let guard = CancelGuard::new(cancel)?;
        let outputs = match session.run_with_options(ort::inputs!["image" => image, "num_tokens" => num_tokens], guard.options()) {
            Ok(v) => v,
            Err(_) if cancel.is_cancelled() => return Err(ModelError::Cancelled),
            Err(e) => return Err(failed(format!("inference failed: {e}"))),
        };
        let (normal_shape, normal) = outputs.get("normal").ok_or_else(|| failed("model has no normal output"))?.try_extract_tensor::<f32>().map_err(|e| failed(format!("normal output: {e}")))?;
        let (mask_shape, mask) = outputs.get("mask").ok_or_else(|| failed("model has no mask output"))?.try_extract_tensor::<f32>().map_err(|e| failed(format!("mask output: {e}")))?;
        if normal_shape[..] != [1, nh as i64, nw as i64, 3] || mask_shape[..] != [1, nh as i64, nw as i64] {
            return Err(failed(format!("unexpected output shapes: normal {normal_shape:?}, mask {mask_shape:?}")));
        }
        Ok((normal.to_vec(), mask.to_vec()))
    })?;
    if cancel.is_cancelled() { return Err(ModelError::Cancelled); }
    postprocess(&normal, &mask, nw, nh, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn size_tracks_budget_and_aspect() {
        for (w, h) in [(6000, 4000), (4000, 6000), (1000, 1000)] {
            for tokens in [1200, 2500, 3600] {
                let (x, y) = model_input_size(w, h, tokens);
                assert_eq!((x % 14, y % 14), (0, 0));
                assert!(((x * y / 196) as f32 / tokens as f32 - 1.0).abs() < 0.05);
            }
        }
    }
    #[test]
    fn camera_axes_and_mask() {
        assert_eq!(encoded([0.0, 0.0, -1.0]), [0.5, 0.5, 1.0, 1.0]);
        assert_eq!(encoded([0.0, 1.0, 0.0]), [0.5, 0.0, 0.5, 1.0]);
        let out = postprocess(&[1.0, 0.0, 0.0], &[0.0], 1, 1, 1, 1).unwrap();
        assert_eq!(out, [0.5, 0.5, 1.0, 1.0]);
    }
    #[test]
    fn resize_interpolates_vectors_then_normalizes() {
        let out = postprocess(&[1.0, 0.0, 0.0, 0.0, 0.0, -1.0], &[1.0, 1.0], 2, 1, 3, 1).unwrap();
        let mid = &out[4..8];
        assert!((mid[0] - (0.5 + 0.5 / 2.0_f32.sqrt())).abs() < 1e-5);
        assert!((mid[2] - mid[0]).abs() < 1e-5);
    }
}
