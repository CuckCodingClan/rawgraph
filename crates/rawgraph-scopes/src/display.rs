//! SDR display transform.
//!
//! Exposure gain, ACEScg -> linear Rec.709 (Bradford-adapted, via
//! `rawgraph_core::color::acescg_to_rec709`), an optional highlight roll-off
//! (`SoftHighlights`) or the ACES 2.0 SDR Output Transform (`Aces2`, 100 nit, Rec.709 limited, see
//! [`crate::aces2`]) and the sRGB OETF. `Aces2` runs through a baked 65^3 table
//! ([`crate::aces2_lut`]) that the GPU shader samples too. HDR output is later work.
//!
//! The resulting [`DisplayImage`] is intentionally *not* clamped for `Clip` and
//! `SoftHighlights` so that scopes can show values above 1.0 and below 0.0; `Aces2` is in 0..1.
//!
//! # Output colour spaces
//!
//! [`DisplayTransform::apply_in_space`] and
//! [`DisplayTransform::apply_with_rgba8_in_space`] encode for one of the
//! [`OutputSpace`]s (sRGB, Display P3, Adobe RGB, Rec. 2020; all D65). `Clip` and
//! `SoftHighlights` convert ACEScg to the linear space (`acescg_to_output`), apply
//! the tone curve per channel and encode with the space's transfer function. `Aces2`
//! is limited to Rec.709 (its result is the sRGB-encoded table value; for other spaces it is
//! decoded, converted with `rec709_to_output` and encoded), so it always lies inside the
//! Rec.709 gamut. Neutral greys come out identical in all spaces up to the transfer curve.
//! NaN counts as 0, huge neutral values come out white, negative ones black.

use crate::aces2_lut::{forward_encoded, inverse_encoded, view_lut};
use rawgraph_core::color::{
    acescg_to_output, acescg_to_rec709, invert, mul_vec, rec709_to_output, srgb_eotf, srgb_oetf,
    to_f32, OutputSpace, Transfer,
};
use rawgraph_core::ImageBuf;
use rayon::prelude::*;
use std::sync::OnceLock;

/// Highlight handling of the display transform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneMap {
    /// No change: values stay unbounded (`to_rgba8` clamps).
    Clip,
    /// Extended Reinhard per channel in linear light, white point 8.0,
    /// negatives set to 0.
    SoftHighlights,
    /// ACES 2.0 Output Transform, SDR 100 nit, Rec.709 limited (OpenColorIO port in
    /// [`crate::aces2`], baked into a 65^3 table). Output is in 0..1.
    Aces2,
}

/// Inverse of the zero-exposure sRGB viewer. Construct once per image.
///
/// Encoded components are clamped to 0..1 (NaN becomes zero). For `Aces2` the inverse is the
/// baked inverse table of the exact OCIO inverse (`crate::aces2_lut`, accuracy in the module
/// docs); display codes outside what the forward transform can reach are projected.
pub struct InverseDisplayTransform {
    tone_map: ToneMap,
    output_inverse: [[f64; 3]; 3],
    input_inverse: [[f64; 3]; 3],
}

impl InverseDisplayTransform {
    pub fn new(tone_map: ToneMap) -> Self {
        let m = acescg_to_rec709();
        Self { tone_map, output_inverse: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], input_inverse: invert(&m) }
    }

    pub fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        let code = rgb.map(|v| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) });
        if self.tone_map == ToneMap::Aces2 {
            return inverse_encoded(view_lut(), code);
        }
        let linear = code.map(|v| f64::from(srgb_eotf(v)));
        let values = mul_vec(&self.output_inverse, linear);
        let scene = values.map(|y| match self.tone_map {
            ToneMap::SoftHighlights => {
                // y = x(1+x/64)/(1+x): x² + (64-64y)x - 64y = 0.
                let b = 64.0 * (1.0 - y);
                128.0 * y / ((b * b + 256.0 * y).sqrt() + b)
            }
            _ => y,
        });
        mul_vec(&self.input_inverse, scene).map(|v| v as f32)
    }
}

/// Exposure + tone map applied before the sRGB encoding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayTransform {
    pub exposure_ev: f32,
    pub tone_map: ToneMap,
}

impl Default for DisplayTransform {
    fn default() -> Self {
        Self {
            exposure_ev: 0.0,
            tone_map: ToneMap::Clip,
        }
    }
}

/// Display-referred image: sRGB-encoded R'G'B', 3 floats per pixel, nominal
/// range 0..1. NOT clamped, so scopes can show values above 1.0 and below 0.0.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayImage {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<f32>,
}

/// Extended Reinhard with white point 8.0 (linear light), negatives -> 0.
fn soft_highlights(x: f32) -> f32 {
    // NaN -> 0; the ceiling keeps `x * x / 64` finite (soft(1e15) is far above 1).
    let x = if x.is_nan() {
        0.0
    } else {
        x.clamp(0.0, SOFT_CEILING)
    };
    x * (1.0 + x / 64.0) / (1.0 + x)
}

/// Largest value fed into the soft-highlight curve; its square would overflow `f32` otherwise.
const SOFT_CEILING: f32 = 1.0e15;

/// Largest magnitude of a (gained) input channel. Infinite channels become +-INPUT_CEILING, so the
/// matrix products cannot form `inf - inf = NaN`; 1e30 is far above anything visible (white is 1).
const INPUT_CEILING: f32 = 1.0e30;

const LUT_SIZE: usize = 4096;

/// sRGB OETF sampled uniformly over 0..1 (`LUT_SIZE + 1` entries).
fn lut() -> &'static [f32] {
    static LUT: OnceLock<Vec<f32>> = OnceLock::new();
    LUT.get_or_init(|| {
        (0..=LUT_SIZE)
            .map(|i| srgb_oetf(i as f32 / LUT_SIZE as f32))
            .collect()
    })
}

/// Fast sRGB encoding: linear interpolation in a table inside 0..1 (absolute
/// error <= 1e-4), the exact function everywhere else (including NaN).
#[inline]
pub(crate) fn srgb_encode_fast(lut: &[f32], x: f32) -> f32 {
    if (0.0..1.0).contains(&x) {
        let t = x * LUT_SIZE as f32;
        let i = t as usize;
        let f = t - i as f32;
        lut[i] + (lut[i + 1] - lut[i]) * f
    } else {
        srgb_oetf(x)
    }
}

#[inline]
fn quantize(v: f32) -> u8 {
    let v = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
    (v * 255.0).round() as u8
}

/// Transform one row of RGBA ACEScg into R'G'B'. `encode` does the sRGB encoding.
#[inline]
fn row_kernel(
    dst: &mut [f32],
    src: &[f32],
    m: &[[f32; 3]; 3],
    gain: f32,
    tone: ToneMap,
    post: Option<&[[f32; 3]; 3]>,
    encode: impl Fn(f32) -> f32,
) {
    for (d, s) in dst
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<{ ImageBuf::CHANNELS }>().0)
    {
        let scale = |v: f32| {
            let t = v * gain;
            if t.is_nan() {
                0.0
            } else {
                t.clamp(-INPUT_CEILING, INPUT_CEILING)
            }
        };
        let (r, g, b) = (scale(s[0]), scale(s[1]), scale(s[2]));
        if tone == ToneMap::Aces2 {
            // The baked table takes ACEScg and returns sRGB-encoded Rec.709 in 0..1.
            let e = forward_encoded(view_lut(), [r, g, b]);
            match post {
                None => d.copy_from_slice(&e),
                Some(p) => {
                    // Rec.709 (inside the gamut) -> linear output space.
                    let o = e.map(srgb_eotf);
                    for k in 0..3 {
                        d[k] = encode((p[k][0] * o[0] + p[k][1] * o[1] + p[k][2] * o[2]).clamp(0.0, 1.0));
                    }
                }
            }
            continue;
        }
        for c in 0..3 {
            let lin = m[c][0] * r + m[c][1] * g + m[c][2] * b;
            let lin = match tone {
                ToneMap::Clip => lin,
                ToneMap::SoftHighlights => soft_highlights(lin),
                ToneMap::Aces2 => lin, // handled before this match
            };
            d[c] = encode(lin);
        }
    }
}

impl DisplayTransform {
    fn setup(&self) -> ([[f32; 3]; 3], f32) {
        let m709 = acescg_to_rec709();
        let m = to_f32(&m709);
        (m, 2f32.powf(self.exposure_ev))
    }

    /// Convert a scene-referred ACEScg image to display-encoded R'G'B'. Alpha is dropped.
    pub fn apply(&self, img: &ImageBuf) -> DisplayImage {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let mut rgb = vec![0.0f32; w * h * 3];
        if w == 0 || h == 0 {
            return DisplayImage {
                width: img.width(),
                height: img.height(),
                rgb,
            };
        }
        let (m, gain) = self.setup();
        let (tone, lut) = (self.tone_map, lut());
        rgb.par_chunks_mut(w * 3)
            .zip(img.data().par_chunks(w * ImageBuf::CHANNELS))
            .for_each(|(dst, src)| {
                row_kernel(dst, src, &m, gain, tone, None, |x| srgb_encode_fast(lut, x));
            });
        DisplayImage {
            width: img.width(),
            height: img.height(),
            rgb,
        }
    }

    /// Reference path with the exact per-pixel `powf` encoding (comparison only).
    #[cfg(test)]
    pub(crate) fn apply_exact(&self, img: &ImageBuf) -> DisplayImage {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let mut rgb = vec![0.0f32; w * h * 3];
        let (m, gain) = self.setup();
        let tone = self.tone_map;
        rgb.par_chunks_mut(w * 3)
            .zip(img.data().par_chunks(w * ImageBuf::CHANNELS))
            .for_each(|(dst, src)| {
                row_kernel(dst, src, &m, gain, tone, None, srgb_oetf);
            });
        DisplayImage {
            width: img.width(),
            height: img.height(),
            rgb,
        }
    }

    /// One pass producing both the display image and its 8-bit RGBA form;
    /// identical to `apply` followed by `to_rgba8`.
    pub fn apply_with_rgba8(&self, img: &ImageBuf) -> (DisplayImage, Vec<u8>) {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let mut rgb = vec![0.0f32; w * h * 3];
        let mut rgba = vec![255u8; w * h * 4];
        if w == 0 || h == 0 {
            return (
                DisplayImage {
                    width: img.width(),
                    height: img.height(),
                    rgb,
                },
                rgba,
            );
        }
        let (m, gain) = self.setup();
        let (tone, lut) = (self.tone_map, lut());
        rgb.par_chunks_mut(w * 3)
            .zip(rgba.par_chunks_mut(w * 4))
            .zip(img.data().par_chunks(w * ImageBuf::CHANNELS))
            .for_each(|((dst, out), src)| {
                row_kernel(dst, src, &m, gain, tone, None, |x| srgb_encode_fast(lut, x));
                for (o, d) in out
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(dst.as_chunks::<3>().0)
                {
                    o[0] = quantize(d[0]);
                    o[1] = quantize(d[1]);
                    o[2] = quantize(d[2]);
                }
            });
        (
            DisplayImage {
                width: img.width(),
                height: img.height(),
                rgb,
            },
            rgba,
        )
    }
}

/// Matrices of the transform into a non-sRGB space: the colour matrix the kernel applies
/// first (unused by `Aces2`, which goes through the table) and, for `Aces2`, the linear
/// Rec.709 -> `space` matrix applied after the table.
fn space_setup(tone: ToneMap, space: OutputSpace) -> ([[f32; 3]; 3], Option<[[f32; 3]; 3]>) {
    if tone == ToneMap::Aces2 {
        (to_f32(&acescg_to_output(space)), Some(to_f32(&rec709_to_output(space))))
    } else {
        (to_f32(&acescg_to_output(space)), None)
    }
}

impl DisplayTransform {
    /// Like [`DisplayTransform::apply`], encoded for `space`: the values are R'G'B' of that
    /// space (see the module documentation). `OutputSpace::Srgb` is bit-identical to `apply`.
    /// Display P3 uses the same table-driven sRGB curve as `apply`; Adobe RGB (gamma
    /// 563/256) and Rec. 2020 (gamma 2.4) are encoded exactly per value.
    pub fn apply_in_space(&self, img: &ImageBuf, space: OutputSpace) -> DisplayImage {
        if space == OutputSpace::Srgb {
            return self.apply(img);
        }
        self.apply_space_impl(img, space, false).0
    }

    /// Like [`DisplayTransform::apply_with_rgba8`], encoded for `space`; the 8-bit form is
    /// identical to `apply_in_space` followed by `to_rgba8`. `OutputSpace::Srgb` is
    /// bit-identical to `apply_with_rgba8`.
    pub fn apply_with_rgba8_in_space(
        &self,
        img: &ImageBuf,
        space: OutputSpace,
    ) -> (DisplayImage, Vec<u8>) {
        if space == OutputSpace::Srgb {
            return self.apply_with_rgba8(img);
        }
        self.apply_space_impl(img, space, true)
    }

    fn apply_space_impl(
        &self,
        img: &ImageBuf,
        space: OutputSpace,
        want_rgba: bool,
    ) -> (DisplayImage, Vec<u8>) {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let mut rgb = vec![0.0f32; w * h * 3];
        let mut rgba = if want_rgba {
            vec![255u8; w * h * 4]
        } else {
            Vec::new()
        };
        if w > 0 && h > 0 {
            let (m, post) = space_setup(self.tone_map, space);
            let gain = 2f32.powf(self.exposure_ev);
            let tone = self.tone_map;
            let post = post.as_ref();
            let rows = rgb
                .par_chunks_mut(w * 3)
                .zip(img.data().par_chunks(w * ImageBuf::CHANNELS));
            let to8 = |out: &mut [u8], dst: &[f32]| {
                for (o, d) in out
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(dst.as_chunks::<3>().0)
                {
                    o[0] = quantize(d[0]);
                    o[1] = quantize(d[1]);
                    o[2] = quantize(d[2]);
                }
            };
            // The same table-driven curve as the sRGB path for the sRGB-curve spaces, the exact
            // power law for the gamma spaces.
            match space.transfer() {
                Transfer::Srgb => {
                    let lut = lut();
                    if want_rgba {
                        rows.zip(rgba.par_chunks_mut(w * 4))
                            .for_each(|((dst, src), out)| {
                                row_kernel(dst, src, &m, gain, tone, post, |x| {
                                    srgb_encode_fast(lut, x)
                                });
                                to8(out, dst);
                            });
                    } else {
                        rows.for_each(|(dst, src)| {
                            row_kernel(dst, src, &m, gain, tone, post, |x| {
                                srgb_encode_fast(lut, x)
                            });
                        });
                    }
                }
                Transfer::Gamma(_) => {
                    if want_rgba {
                        rows.zip(rgba.par_chunks_mut(w * 4))
                            .for_each(|((dst, src), out)| {
                                row_kernel(dst, src, &m, gain, tone, post, |x| space.encode(x));
                                to8(out, dst);
                            });
                    } else {
                        rows.for_each(|(dst, src)| {
                            row_kernel(dst, src, &m, gain, tone, post, |x| space.encode(x));
                        });
                    }
                }
            }
        }
        (
            DisplayImage {
                width: img.width(),
                height: img.height(),
                rgb,
            },
            rgba,
        )
    }
}

impl DisplayImage {
    /// 8-bit RGBA: clamp 0..1, `round(x * 255)`, alpha 255.
    pub fn to_rgba8(&self) -> Vec<u8> {
        let mut out = vec![255u8; self.rgb.len() / 3 * 4];
        out.par_chunks_mut(4 * 4096)
            .zip(self.rgb.par_chunks(3 * 4096))
            .for_each(|(dst, src)| {
                for (d, s) in dst
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<3>().0)
                {
                    d[0] = quantize(s[0]);
                    d[1] = quantize(s[1]);
                    d[2] = quantize(s[2]);
                }
            });
        out
    }
}

#[cfg(test)]
pub(crate) fn lut_for_tests() -> &'static [f32] {
    lut()
}

#[cfg(test)]
mod inverse_tests {
    use super::*;

    #[test]
    fn neutral_codes_round_trip_through_actual_view() {
        for tone_map in [ToneMap::Clip, ToneMap::SoftHighlights, ToneMap::Aces2] {
            let inverse = InverseDisplayTransform::new(tone_map);
            let mut image = ImageBuf::new(1024, 1);
            for (i, pixel) in image.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let t = i as f32 / 1023.0;
                let rgb = inverse.apply([t; 3]);
                pixel[..3].copy_from_slice(&rgb);
                pixel[3] = 1.0;
            }
            let output = DisplayTransform { exposure_ev: 0.0, tone_map }.apply(&image);
            // ACES 2.0 goes through two baked tables (forward 97^3, inverse 129^3); the steep toe
            // near black costs up to three 10-bit codes there, everything else is within 1.5.
            let tol = if tone_map == ToneMap::Aces2 { 3.0 / 1023.0 } else { 0.5 / 1023.0 };
            let mut worst = 0.0f32;
            for (i, pixel) in output.rgb.as_chunks::<3>().0.iter().enumerate() {
                let t = i as f32 / 1023.0;
                for value in pixel {
                    worst = worst.max((value - t).abs());
                    assert!((value - t).abs() <= tol, "{tone_map:?} {i}: {value}");
                    if tone_map == ToneMap::Aces2 && i >= 64 {
                        assert!((value - t).abs() <= 1.5 / 1023.0, "{tone_map:?} {i}: {value}");
                    }
                }
            }
            println!("{tone_map:?}: worst neutral round trip {:.2} of 1023", worst * 1023.0);
        }
    }
}
