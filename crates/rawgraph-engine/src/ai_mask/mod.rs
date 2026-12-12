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
        let planes: Result<Vec<Vec<f32>>, ModelError> = (0..outputs)
            .map(|i| result[i].try_extract_tensor::<f32>().map(|(_, data)| data.to_vec()).map_err(|e| failed(format!("unexpected model output: {e}"))))
            .collect();
        planes
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onnx;

    fn params(target: Target) -> Params {
        Params { target, quality: 1, refine_px: 0.0, invert: false, expand_px: 0.0, feather_px: 0.0 }
    }

    /// Left half model-selected (1), right half 0, at the model's own 4 x 2 size.
    fn half_mask(_srgb: &[f32]) -> Result<MaskBuf, ModelError> {
        Ok(MaskBuf { width: 4, height: 2, data: vec![1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0] })
    }

    fn frame(w: u32, h: u32) -> Vec<f32> {
        [0.2_f32, 0.3, 0.4, 1.0].repeat((w * h) as usize)
    }

    #[test]
    fn model_table_is_sane() {
        let all = [onnx::DEPTH_ANYTHING_V2_SMALL, subject::MODEL, person::MODEL, sky::MODEL];
        for (i, m) in all.iter().enumerate() {
            assert_eq!(m.sha256.len(), 64, "{}", m.id);
            assert!(m.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{}", m.id);
            assert!(m.url.starts_with("https://huggingface.co/") && m.url.contains("/resolve/"), "{}", m.id);
            // Pinned to a 40 character commit hash, not to `main`.
            let rev = m.url.split("/resolve/").nth(1).and_then(|r| r.split('/').next()).unwrap_or("");
            assert!(rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()), "{}: {rev}", m.id);
            assert!(m.size > 1_000_000 && m.size < 1_000_000_000, "{}", m.id);
            assert!(m.file_name.ends_with(".onnx") && !m.license.is_empty() && !m.name.is_empty(), "{}", m.id);
            for o in &all[i + 1..] {
                assert!(m.id != o.id && m.file_name != o.file_name && m.sha256 != o.sha256, "{} / {}", m.id, o.id);
            }
        }
    }

    #[test]
    fn targets_pick_their_models() {
        assert_eq!(Target::from_index(0), Target::Subject);
        assert_eq!(Target::from_index(1), Target::Background);
        assert_eq!(Target::from_index(2), Target::Sky);
        assert_eq!(Target::from_index(3), Target::Person);
        assert_eq!(Target::from_index(99), Target::Subject);
        assert_eq!(Target::Background.model().id, Target::Subject.model().id);
        assert_eq!(Target::LABELS.len(), 4);
    }

    #[test]
    fn finish_resizes_to_the_frame_and_inverts() {
        let raw = MaskBuf { width: 4, height: 2, data: vec![1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0] };
        let subject = finish(&raw, &[], &params(Target::Subject), 16, 8);
        assert_eq!(subject.len(), 128);
        assert!(subject[0] > 0.99 && subject[15] < 0.01);
        let background = finish(&raw, &[], &params(Target::Background), 16, 8);
        assert!(background[0] < 0.01 && background[15] > 0.99);
        // Invert toggles the sense of either target; Background + Invert is the subject again.
        let both = finish(&raw, &[], &Params { invert: true, ..params(Target::Background) }, 16, 8);
        assert!(subject.iter().zip(&both).all(|(a, b)| (a - b).abs() < 1e-6));
    }

    #[test]
    fn finish_applies_expand_contract_and_feather() {
        let raw = MaskBuf { width: 32, height: 4, data: (0..128).map(|i| if i % 32 < 16 { 1.0 } else { 0.0 }).collect() };
        let at = |p: &Params| finish(&raw, &[], p, 32, 4);
        let base = at(&params(Target::Subject));
        let grown = at(&Params { expand_px: 100.0, ..params(Target::Subject) });
        let shrunk = at(&Params { expand_px: -100.0, ..params(Target::Subject) });
        // 100 px at 2048 px of long edge is 1.56 px at 32 px: two pixels.
        assert!(grown[17] > 0.99 && base[17] < 0.01 && shrunk[14] < 0.01 && base[14] > 0.99);
        let soft = at(&Params { feather_px: 200.0, ..params(Target::Subject) });
        assert!(soft[15] < 0.99 && soft[16] > 0.01);
    }

    #[test]
    fn generate_with_gives_one_value_per_pixel_and_sees_cancellation() {
        let (w, h) = (6, 3);
        let out = generate_with(w, h, &frame(w, h), &Params { refine_px: 8.0, ..params(Target::Subject) }, &CancelToken::new(), half_mask).unwrap();
        assert_eq!(out.len(), 18);
        assert!(out.iter().all(|v| (0.0..=1.0).contains(v)));
        // The model is never asked when the request is already cancelled.
        let cancel = CancelToken::new();
        cancel.cancel();
        let r = generate_with(w, h, &frame(w, h), &params(Target::Sky), &cancel, |_| Err(failed("must not run")));
        assert_eq!(r, Err(ModelError::Cancelled));
        // Cancelled while inferring: the result is dropped.
        let cancel = CancelToken::new();
        let c = cancel.clone();
        let r = generate_with(w, h, &frame(w, h), &params(Target::Sky), &cancel, |s| {
            c.cancel();
            half_mask(s)
        });
        assert_eq!(r, Err(ModelError::Cancelled));
    }

    #[test]
    fn generate_with_rejects_bad_input_and_bad_output() {
        let p = params(Target::Person);
        assert!(generate_with(2, 2, &[0.0; 15], &p, &CancelToken::new(), half_mask).is_err());
        assert!(generate_with(1, 1, &[f32::NAN, 0.0, 0.0, 1.0], &p, &CancelToken::new(), half_mask).is_err());
        let r = generate_with(2, 2, &frame(2, 2), &p, &CancelToken::new(), |_| Ok(MaskBuf { width: 2, height: 2, data: vec![0.0; 3] }));
        assert!(r.unwrap_err().to_string().contains("AI Mask: invalid model output"));
        let r = generate_with(2, 2, &frame(2, 2), &p, &CancelToken::new(), |_| Err(failed("boom")));
        assert!(r.unwrap_err().to_string().contains("AI Mask: boom"));
    }

    #[cfg(not(feature = "depth-model"))]
    #[test]
    fn without_the_feature_the_mask_is_unavailable() {
        let r = generate(1, 1, &[0.0, 0.0, 0.0, 1.0], &params(Target::Subject), &CancelToken::new());
        assert_eq!(r, Err(ModelError::Failed("AI models not available in this build".to_owned())));
    }
}
