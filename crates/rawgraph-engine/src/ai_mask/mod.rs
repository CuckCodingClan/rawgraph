//! AI Mask: subject / background / sky / person masks from small ONNX models (see
//! `docs/ai-masks.md`), run in-process through [`crate::onnx`].
//!
//! Per target: a pinned [`ModelSpec`], its own pre- and post-processing (`subject`, `person`,
//! `sky`) and one shared tail ([`finish`]): bilinear resize to the image, guided-filter edge
//! refinement against the image luma, invert, expand / contract and feather (`refine`).
#![cfg_attr(not(feature = "depth-model"), allow(dead_code))]

pub mod person;
pub mod refine;
pub mod sky;
pub mod subject;

use rawgraph_core::MaskBuf;

use crate::depth::{resize_bicubic, srgb_encode, ACESCG_TO_SRGB};
use crate::onnx::{ModelError, ModelSpec};
use crate::CancelToken;

/// Error text in a build without the `depth-model` feature.
pub const UNAVAILABLE: &str = "AI models not available in this build";

/// What the mask selects (the order is the node's `target` choice).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Subject,
    Background,
    Sky,
    Person,
}

impl Target {
    pub const LABELS: [&'static str; 4] = ["Subject", "Background", "Sky", "Person"];

    pub fn from_index(i: usize) -> Self {
        match i {
            1 => Target::Background,
            2 => Target::Sky,
            3 => Target::Person,
            _ => Target::Subject,
        }
    }

    /// The model this target runs. Background is the inverse of the Subject model's mask.
    pub fn model(self) -> &'static ModelSpec {
        match self {
            Target::Subject | Target::Background => &subject::MODEL,
            Target::Sky => &sky::MODEL,
            Target::Person => &person::MODEL,
        }
    }
}

/// Settings of one AI Mask evaluation (pixel amounts are per 2048 px of long edge, see
/// [`refine::scaled_px`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub target: Target,
    /// 0 Low, 1 Medium, 2 High: the size of the model input.
    pub quality: usize,
    pub refine_px: f32,
    pub invert: bool,
    /// Positive grows the selection, negative contracts it.
    pub expand_px: f32,
    pub feather_px: f32,
}

pub(crate) fn failed(msg: impl Into<String>) -> ModelError {
    ModelError::Failed(format!("AI Mask: {}", msg.into()))
}

/// RGBA f32 (linear ACEScg) -> interleaved sRGB-encoded RGB in 0..1 (clipped SDR rendering).
pub(crate) fn srgb_planes(width: u32, height: u32, rgba: &[f32]) -> Result<Vec<f32>, ModelError> {
    let pixels = (width as usize).checked_mul(height as usize).ok_or_else(|| failed("image too large"))?;
    if pixels == 0 || rgba.len() != pixels * 4 {
        return Err(failed("invalid image dimensions"));
    }
    if rgba.iter().any(|v| !v.is_finite()) {
        return Err(failed("input contains non-finite pixels"));
    }
    let mut out = Vec::with_capacity(pixels * 3);
    for px in rgba.as_chunks::<4>().0 {
        for row in &ACESCG_TO_SRGB {
            out.push(srgb_encode((row[0] * px[0] + row[1] * px[1] + row[2] * px[2]).clamp(0.0, 1.0)));
        }
    }
    Ok(out)
}

/// Resizes interleaved RGB (`w` x `h`) to `nw` x `nh` and writes it as normalised NCHW
/// (`(v - mean) / std`) into a plane-major vector.
pub(crate) fn to_nchw(srgb: &[f32], w: usize, h: usize, nw: usize, nh: usize, mean: [f32; 3], std: [f32; 3]) -> Vec<f32> {
    let small = resize_bicubic(srgb, w, h, 3, nw, nh);
    let plane = nw * nh;
    let mut nchw = vec![0.0_f32; 3 * plane];
    for (i, px) in small.as_chunks::<3>().0.iter().enumerate() {
        for c in 0..3 {
            nchw[c * plane + i] = (px[c].clamp(0.0, 1.0) - mean[c]) / std[c];
        }
    }
    nchw
}

/// Resize, refine, invert, expand / contract and feather a model mask into the final plane.
/// `guide` is the image's display luma (one value per pixel) or empty (no refinement).
pub(crate) fn finish(raw: &MaskBuf, guide: &[f32], p: &Params, width: u32, height: u32) -> Vec<f32> {
    let mut mask = rawgraph_fx::resize_mask(raw, width, height);
    for v in &mut mask.data {
        *v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    }
    mask = refine::refine(&mask, guide, refine::scaled_px(p.refine_px, width, height));
    if (p.target == Target::Background) != p.invert {
        for v in &mut mask.data {
            *v = 1.0 - *v;
        }
    }
    let grow = refine::scaled_px(p.expand_px.abs(), width, height);
    mask = refine::expand(&mask, p.expand_px > 0.0, grow);
    refine::feather(&mask, refine::scaled_px(p.feather_px, width, height)).data
}

/// Display luma of an interleaved sRGB-encoded RGB plane.
fn luma_plane(srgb: &[f32]) -> Vec<f32> {
    srgb.as_chunks::<3>().0.iter().map(|p| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]).collect()
}

/// [`generate`] with the model step injected: `raw(srgb)` returns the model's mask at its own
/// resolution (1 = selected, Subject sense). Tests pass a fake; no model is needed.
fn generate_with(
    width: u32,
    height: u32,
    rgba: &[f32],
    p: &Params,
    cancel: &CancelToken,
    raw: impl FnOnce(&[f32]) -> Result<MaskBuf, ModelError>,
) -> Result<Vec<f32>, ModelError> {
    if cancel.is_cancelled() {
        return Err(ModelError::Cancelled);
    }
    let srgb = srgb_planes(width, height, rgba)?;
    let mask = raw(&srgb)?;
    if cancel.is_cancelled() {
        return Err(ModelError::Cancelled);
    }
    if mask.width == 0 || mask.height == 0 || mask.data.len() != mask.width as usize * mask.height as usize {
        return Err(failed("invalid model output"));
    }
    let guide = if p.refine_px > 0.0 { luma_plane(&srgb) } else { Vec::new() };
    drop(srgb);
    Ok(finish(&mask, &guide, p, width, height))
}

/// Generates the mask of an RGBA f32 (linear ACEScg) image: one value per pixel, 1 = selected.
/// Downloads and loads the target's model on first use; `cancel` also stops a running inference.
#[cfg(feature = "depth-model")]
pub fn generate(width: u32, height: u32, rgba: &[f32], p: &Params, cancel: &CancelToken) -> Result<Vec<f32>, ModelError> {
    let (w, h) = (width as usize, height as usize);
    generate_with(width, height, rgba, p, cancel, |srgb| match p.target {
        Target::Subject | Target::Background => subject::run(srgb, w, h, p.quality, cancel),
        Target::Sky => sky::run(srgb, w, h, cancel),
        Target::Person => person::run(srgb, w, h, p.quality, cancel),
    })
}

/// Without the `depth-model` feature there is no model: always an error (or `Cancelled`).
#[cfg(not(feature = "depth-model"))]
pub fn generate(_width: u32, _height: u32, _rgba: &[f32], _p: &Params, cancel: &CancelToken) -> Result<Vec<f32>, ModelError> {
    if cancel.is_cancelled() {
        return Err(ModelError::Cancelled);
    }
    Err(ModelError::Failed(UNAVAILABLE.to_owned()))
}

/// Runs `spec` on one NCHW input and returns the first `outputs` output tensors as flat data.
#[cfg(feature = "depth-model")]
pub(crate) fn run_model(spec: &ModelSpec, cancel: &CancelToken, shape: [usize; 4], input: Vec<f32>, outputs: usize) -> Result<Vec<Vec<f32>>, ModelError> {
    crate::onnx::with_session(spec, cancel, |session| {
        let name = session.inputs().first().ok_or_else(|| failed("the model has no input"))?.name().to_owned();
        if session.outputs().len() < outputs {
            return Err(failed(format!("the model has fewer than {outputs} outputs")));
        }
        let tensor = ort::value::Tensor::from_array((shape, input)).map_err(|e| failed(format!("cannot prepare the input: {e}")))?;
        let guard = crate::onnx::CancelGuard::new(cancel)?;
        let result = match session.run_with_options(ort::inputs![name.as_str() => tensor], guard.options()) {
            Ok(o) => o,
            Err(_) if cancel.is_cancelled() => return Err(ModelError::Cancelled),
            Err(e) => return Err(failed(format!("inference failed: {e}"))),
        };
        (0..outputs)
            .map(|i| result[i].try_extract_tensor::<f32>().map(|(_, data)| data.to_vec()).map_err(|e| failed(format!("unexpected model output: {e}"))))
            .collect()
    })
}
