//! RawGraph effects: CPU reference implementations of tone / colour effects, detail,
//! geometry and brush rasterization.
//!
//! All functions work on scene-referred linear ACEScg `ImageBuf`s and `MaskBuf`s, never clamp
//! the result to 0..1, preserve alpha (Pixel Sort moves it with its pixel) and give bit-identical output for neutral
//! parameters (so the engine may skip the work).

// Pixels are addressed as 4-float chunks of runtime-sized slices throughout.
#![allow(clippy::chunks_exact_to_as_chunks)]

mod brush;
mod colour_range;
mod color;
mod curve;
mod defringe;
mod dehaze;
mod displace;
mod geometry;
mod grain;
mod hdr;
mod layer;
mod lens;
mod lensfun;
mod level;
mod local;
mod lut;
mod masks;
mod paint;
mod pixel_sort;
pub mod pano;
mod sharpen;
pub mod stabilize;
mod tone;
mod util;

pub use brush::stroke_mask;
pub use color::color_wheels;
pub use colour_range::{colour_range_mask, ColourRange};
pub use dehaze::dehaze;
pub use displace::{displace, DisplaceParams, Edges};
pub use paint::{field_zero, liquify_apply, liquify_field, liquify_resume, paint_layer, paint_over};
pub use defringe::{defringe, Defringe};
pub use curve::{curve_eval, point_curve, CurveChannel};
pub use geometry::{
    expanded_inner, expanded_size, lens_manual, transform, transform_expanded, transform_input_to_output, transform_output_to_input, transform_size, TransformParams,
};
pub use level::{detect_level, WORK_EDGE as LEVEL_WORK_EDGE};
pub use grain::{encode_noise, grain, grain_merge, grain_noise, GrainParams, NOISE_ENCODE, SEED_MAX as GRAIN_SEED_MAX};
pub use hdr::{merge_hdr, merge_hdr_ex, HdrError, HdrParams, HDR_MAX_FRAMES};
pub use layer::{blend_layer, place_layer};
pub use lens::{vignette_radial, warp_rectilinear};
pub use lensfun::{lensfun_vignette, lensfun_warp};
pub use local::local_contrast;
pub use lut::{lut_apply, lut_apply_encoded};
pub use masks::resize_mask;
pub use pixel_sort::{pixel_sort, SortMetric};
pub use sharpen::{damping_threshold, edge_thresholds, sharpen, sharpen_gain};
pub use tone::{black_white, hue_saturation, tone_curve, tone_curve_mapped, vignette, vibrance, vibrance_mapped, whites_blacks};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_brush_curve;
#[cfg(test)]
mod tests_defringe;
#[cfg(test)]
mod tests_paint;
#[cfg(test)]
mod tests_wave7;
#[cfg(test)]
mod tests_wave8_tone;
#[cfg(test)]
mod tests_wave8_layer;
