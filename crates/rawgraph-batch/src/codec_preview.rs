//! What an Export node shows in a viewer: the picture after the export's codec (used by the Slint
//! viewer and the batch export). Pure image code, no filesystem I/O.

use rawgraph_core::{ExportFileFormat, ExportSpec, ImageBuf, PREVIEW_MAX_PIXELS};
use rawgraph_scopes::{DisplayImage, DisplayTransform};

/// What an Export node shows: the viewer picture after the export's codec, and a note when that is
/// not a real encode/decode roundtrip (or the codec could not be run).
pub struct CodecPreview {
    pub image: DisplayImage,
    pub note: Option<String>,
}

/// One-line description of what the Export preview of `spec` shows (inspector text and status
/// note). `None`: a real encode/decode roundtrip of a lossy codec, nothing to explain.
pub fn preview_description(spec: &ExportSpec) -> Option<&'static str> {
    use rawgraph_core::ExportDepth as D;
    if spec.raw_values {
        return Some("Raw values are lossless: the picture is shown as stored, without display transform.");
    }
    Some(match (spec.format, spec.depth) {
        (ExportFileFormat::Png, D::Sixteen) => "PNG 16-bit is lossless: quantising to 16 bits is not visible, so the picture is shown unchanged.",
        (ExportFileFormat::Tiff, D::Sixteen) => "TIFF 16-bit is lossless: quantising to 16 bits is not visible, so the picture is shown unchanged.",
        (ExportFileFormat::Tiff, D::Float32) => "TIFF 32-bit float is lossless: the picture is shown unchanged.",
        (ExportFileFormat::Exr, D::Half) => "EXR is lossless (16-bit half float): the picture is shown unchanged.",
        (ExportFileFormat::Exr, _) => "EXR is lossless (32-bit float): the picture is shown unchanged.",
        (ExportFileFormat::Avif, _) => "No preview for AVIF: this build has no AVIF decoder, so the picture is shown before encoding.",
        (ExportFileFormat::Webp, _) if spec.webp_lossless => "Lossless WebP: only the 8-bit quantisation is visible.",
        (ExportFileFormat::Xmp, _) => "XMP sidecars have no picture to preview.",
        _ => return None,
    })
}

/// Size of the live preview of a `width` x `height` viewer buffer: the export size rule applied to
/// the buffer (never larger than the buffer unless enlarging is allowed). A target above
/// [`PREVIEW_MAX_PIXELS`] is not rendered: the preview keeps the buffer size and the note names the
/// export size.
pub fn preview_dims(width: u32, height: u32, settings: &crate::ExportSettings) -> ((u32, u32), Option<String>) {
    let (dims, _) = crate::target_dims_capped(width, height, settings.size, settings.enlarge);
    if dims.0 as u64 * dims.1 as u64 > PREVIEW_MAX_PIXELS {
        let note = format!("Preview shown at screen size; the export is {} \u{d7} {}.", dims.0, dims.1);
        return ((width, height), Some(note));
    }
    (dims, None)
}

/// Roundtrip the same rendered samples and codec settings as batch export, without filesystem I/O.
/// Lossy and 8-bit codecs (JPEG, PNG and TIFF 8-bit, WebP, HEIC through the system decoder) are
/// encoded and decoded again; lossless wide formats show their (practically identical) picture and
/// say so; AVIF has no decoder here and says so. `Ok(None)`: XMP, which has no picture.
pub fn codec_preview(buf: &ImageBuf, spec: &ExportSpec, transform: DisplayTransform) -> Result<Option<CodecPreview>, String> {
    use rawgraph_core::color::{invert, mul_vec, rec709_to_output, srgb_eotf, srgb_oetf, Transfer};
    if spec.format == ExportFileFormat::Xmp {
        return Ok(None);
    }
    let settings = crate::settings_from_spec(spec, transform);
    let (dims, size_note) = preview_dims(buf.width(), buf.height(), &settings);
    let resized = crate::resize_to(buf, dims.0, dims.1);
    let source: &ImageBuf = &resized;
    let finite = |v: f32| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
    let note = match (preview_description(spec), size_note) {
        (Some(d), Some(s)) => Some(format!("{d} {s}")),
        (Some(d), None) => Some(d.to_owned()),
        (None, s) => s,
    };
    // Formats without a colour transform of their own.
    if spec.format == ExportFileFormat::Exr && !spec.raw_values {
        return Ok(Some(CodecPreview { image: transform.apply(source), note }));
    }
    if spec.raw_values {
        // 8-bit raw values show their quantisation; deeper ones are shown as stored (clamped for display).
        let eight = spec.depth == rawgraph_core::ExportDepth::Eight;
        let q = |v: f32| if eight { (finite(v) * 255.0).round() / 255.0 } else { finite(v) };
        let rgb = source.data().as_chunks::<4>().0.iter().flat_map(|p| [q(p[0]), q(p[1]), q(p[2])]).collect();
        return Ok(Some(CodecPreview { image: DisplayImage { width: source.width(), height: source.height(), rgb }, note }));
    }
    let d = transform.apply_in_space(source, spec.space);
    // Output-space codes (0..1) back to the viewer's sRGB, so out-of-gamut clipping shows.
    let inverse = invert(&rec709_to_output(spec.space));
    let back = |codes: &mut dyn Iterator<Item = [f32; 3]>| -> Vec<f32> {
        codes.flat_map(|c| {
            let linear = c.map(|x| (match spec.space.transfer() { Transfer::Srgb => srgb_eotf(x), Transfer::Gamma(g) => x.powf(g as f32) }) as f64);
            mul_vec(&inverse, linear).map(|x| srgb_oetf(x as f32))
        }).collect()
    };
    let shown = |codes: Vec<f32>, note: Option<String>| Ok(Some(CodecPreview { image: DisplayImage { width: d.width, height: d.height, rgb: codes }, note }));
    let deep = matches!(spec.format, ExportFileFormat::Png | ExportFileFormat::Tiff) && spec.depth != rawgraph_core::ExportDepth::Eight;
    if deep {
        let rgb = back(&mut d.rgb.as_chunks::<3>().0.iter().map(|c| [finite(c[0]), finite(c[1]), finite(c[2])]));
        return shown(rgb, note);
    }
    let rgb8: Vec<u8> = d.rgb.iter().map(|v| (finite(*v) * 255.0).round() as u8).collect();
    let options = rawgraph_io::SaveOptions { jpeg_quality: spec.quality, embed_profile: spec.embed_profile, space: spec.space, ..Default::default() };
    let mut note = note;
    let decoded: Vec<u8> = match spec.format {
        ExportFileFormat::Jpeg | ExportFileFormat::Png | ExportFileFormat::Tiff => {
            let ext = match spec.format { ExportFileFormat::Jpeg => "jpg", ExportFileFormat::Png => "png", _ => "tif" };
            let encoded = rawgraph_io::encode_rgb(d.width, d.height, &rgb8, image::ExtendedColorType::Rgb8, ext, &options).map_err(|e| e.to_string())?;
            image::load_from_memory(&encoded).map_err(|e| e.to_string())?.to_rgb8().into_raw()
        }
        ExportFileFormat::Webp => {
            let alpha = source.data().as_chunks::<4>().0.iter().map(|p| (finite(p[3]) * 255.0).round() as u8);
            let rgba: Vec<u8> = rgb8.as_chunks::<3>().0.iter().zip(alpha).flat_map(|(c, a)| [c[0], c[1], c[2], a]).collect();
            let encoded = rawgraph_io::encode_webp8(d.width, d.height, &rgba, spec.webp_lossless, &options).map_err(|e| e.to_string())?;
            let (w, h, out) = rawgraph_io::decode_webp8(&encoded).map_err(|e| e.to_string())?;
            if (w, h) != (d.width, d.height) {
                return Err(format!("WebP preview has the wrong size {w}x{h}"));
            }
            out.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect()
        }
        ExportFileFormat::Heic => {
            let attempt = rawgraph_io::heic_available().map_err(|e| e.to_string()).and_then(|()| {
                let encoded = rawgraph_io::encode_heic8(d.width, d.height, &rgb8, &options).map_err(|e| e.to_string())?;
                let img = rawgraph_io::decode_heic8(&encoded).map_err(|e| e.to_string())?;
                if (img.width, img.height) != (d.width, d.height) {
                    return Err(format!("HEIC preview has the wrong size {}x{}", img.width, img.height));
                }
                Ok(img.rgb)
            });
            match attempt {
                Ok(rgb) => rgb,
                Err(why) => {
                    note = Some(format!("No HEIC preview: {why}"));
                    rgb8
                }
            }
        }
        // AVIF (no decoder in this build) and anything added later: the picture before encoding.
        _ => rgb8,
    };
    if decoded.len() != d.rgb.len() {
        return Err("the codec returned a picture of a different size".into());
    }
    let rgb = back(&mut decoded.as_chunks::<3>().0.iter().map(|p| p.map(|v| f32::from(v) / 255.0)));
    shown(rgb, note)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::{export_spec, Graph, ImageId, NodeKind};
    use rawgraph_scopes::ToneMap;

    fn default_transform() -> DisplayTransform {
        DisplayTransform { exposure_ev: 0.0, tone_map: ToneMap::Aces2 }
    }

    fn preview_rig(format: f32, lossless: bool, quality: f32) -> (ImageBuf, ExportSpec) {
        preview_rig_with(format, lossless, quality, &[])
    }

    /// Format index (graph 11 list), plus more Export parameters (Bit depth, Raw values).
    fn preview_rig_with(format: f32, lossless: bool, quality: f32, extra: &[(&str, f32)]) -> (ImageBuf, ExportSpec) {
        let pixels: Vec<f32> = (0..48 * 48).flat_map(|i| {
            let (x, y) = ((i % 48) as f32 / 47.0, (i / 48) as f32 / 47.0);
            [x * 0.9, y * 0.7, 0.5 * (x + y) * if (i % 7) == 0 { 0.2 } else { 1.0 }, 1.0]
        }).collect();
        let img = ImageBuf::from_rgba(48, 48, pixels).unwrap();
        let mut g = Graph::new();
        let exp = g.add_node(NodeKind::Export, [0.0; 2]);
        let n = g.node_mut(exp).unwrap();
        n.set_param("format", ImageId(1), format);
        n.set_param("quality", ImageId(1), quality);
        n.set_param("webp_lossless", ImageId(1), if lossless { 1.0 } else { 0.0 });
        for (name, v) in extra {
            assert!(n.set_param(name, ImageId(1), *v), "{name}");
        }
        let spec = export_spec(g.node(exp).unwrap(), ImageId(1));
        (img, spec)
    }

    #[test]
    fn codec_preview_covers_every_lossy_and_depth_reducing_format() {
        let t = default_transform();
        let none = |p: &CodecPreview| p.note.is_none();
        // Reference: the viewer picture without any codec (sRGB).
        let (img, spec) = preview_rig(1.0, false, 92.0);
        let plain = codec_preview(&img, &spec, t).unwrap().unwrap();
        assert!(none(&plain));
        let max_diff = |a: &CodecPreview, b: &CodecPreview| a.image.rgb.iter().zip(&b.image.rgb).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
        // TIFF 8-bit is the same lossless 8-bit quantisation as PNG 8-bit.
        let (_, tiff) = preview_rig(2.0, false, 92.0);
        assert_eq!(codec_preview(&img, &tiff, t).unwrap().unwrap().image, plain.image);
        // WebP lossy visibly changes at low quality and less at high quality; lossless equals PNG and says so.
        let (_, low) = preview_rig(5.0, false, 5.0);
        let (_, high) = preview_rig(5.0, false, 95.0);
        let (low, high) = (codec_preview(&img, &low, t).unwrap().unwrap(), codec_preview(&img, &high, t).unwrap().unwrap());
        assert!(none(&low) && none(&high));
        assert!(max_diff(&low, &plain) > max_diff(&high, &plain), "lower quality, larger error");
        assert!(max_diff(&low, &plain) > 0.02, "{}", max_diff(&low, &plain));
        let (_, lossless) = preview_rig(5.0, true, 5.0);
        let lossless = codec_preview(&img, &lossless, t).unwrap().unwrap();
        assert_eq!(lossless.image, plain.image, "lossless WebP shows only the 8-bit quantisation");
        assert!(lossless.note.as_deref().is_some_and(|n| n.contains("Lossless WebP")));
        // 16-bit and 32-bit float: lossless note; the picture is within half an 8-bit step of the 8-bit one.
        for (format, depth) in [(1.0, ("png_depth", 1.0)), (2.0, ("tiff_depth", 1.0)), (2.0, ("tiff_depth", 2.0))] {
            let (_, s) = preview_rig_with(format, false, 92.0, &[depth]);
            let p = codec_preview(&img, &s, t).unwrap().unwrap();
            assert!(p.note.as_deref().is_some_and(|n| n.contains("lossless")), "{:?}", p.note);
            assert!(max_diff(&p, &plain) < 1.0 / 255.0, "{}", max_diff(&p, &plain));
        }
        // AVIF has no decoder here: an explicit note and the 8-bit picture.
        let (_, avif) = preview_rig(4.0, false, 50.0);
        let p = codec_preview(&img, &avif, t).unwrap().unwrap();
        assert!(p.note.as_deref().is_some_and(|n| n.contains("No preview for AVIF")), "{:?}", p.note);
        assert_eq!(p.image, plain.image);
        // EXR (both depths) and raw values are lossless as well; XMP has no picture.
        for extra in [&[][..], &[("exr_depth", 0.0)][..]] {
            let (_, s) = preview_rig_with(3.0, false, 92.0, extra);
            let p = codec_preview(&img, &s, t).unwrap().unwrap();
            assert!(p.note.as_deref().is_some_and(|n| n.contains("lossless")), "{:?}", p.note);
        }
        let (_, raw) = preview_rig_with(1.0, false, 92.0, &[("png_depth", 1.0), ("raw_values", 1.0)]);
        let p = codec_preview(&img, &raw, t).unwrap().unwrap();
        assert!(p.note.as_deref().is_some_and(|n| n.contains("Raw values")), "{:?}", p.note);
        assert!((p.image.rgb[3] - img.data()[4]).abs() < 1e-6, "raw values are shown as stored");
        let (_, xmp) = preview_rig(7.0, false, 92.0);
        assert!(codec_preview(&img, &xmp, t).unwrap().is_none());
        // HEIC: through the system decoder when it exists, otherwise an explicit note.
        let (_, heic) = preview_rig(6.0, false, 30.0);
        let p = codec_preview(&img, &heic, t).unwrap().unwrap();
        match rawgraph_io::heic_available() {
            Ok(()) => {
                assert!(p.note.is_none());
                assert!(max_diff(&p, &plain) > 0.0 && max_diff(&p, &plain) < 0.5, "HEIC preview differs from the plain picture by {}", max_diff(&p, &plain));
            }
            Err(why) => assert_eq!(p.note, Some(format!("No HEIC preview: {why}"))),
        }
    }

    #[test]
    fn preview_size_follows_the_export_rule_and_is_capped() {
        use rawgraph_core::ExportSize;
        let t = default_transform();
        let (img, mut spec) = preview_rig(1.0, false, 92.0);
        // Shrinking applies to the buffer.
        spec.size = ExportSize::Width(24);
        let p = codec_preview(&img, &spec, t).unwrap().unwrap();
        assert_eq!((p.image.width, p.image.height), (24, 24));
        assert!(p.note.is_none());
        // Larger than the buffer without enlarge: the buffer itself.
        spec.size = ExportSize::Width(480);
        let p = codec_preview(&img, &spec, t).unwrap().unwrap();
        assert_eq!((p.image.width, p.image.height), (48, 48));
        // Enlarging within the preview cap is shown at the target size.
        spec.enlarge = true;
        let p = codec_preview(&img, &spec, t).unwrap().unwrap();
        assert_eq!((p.image.width, p.image.height), (480, 480));
        // A 200 MP target is not rendered: buffer size and the explanatory note.
        spec.size = ExportSize::Megapixels(200.0);
        let p = codec_preview(&img, &spec, t).unwrap().unwrap();
        assert_eq!((p.image.width, p.image.height), (48, 48));
        let (w, h) = crate::target_dims(48, 48, spec.size, true);
        assert_eq!(p.note, Some(format!("Preview shown at screen size; the export is {w} \u{d7} {h}.")));
        // The dims helper itself never exceeds the cap.
        let settings = crate::settings_from_spec(&spec, t);
        let ((pw, ph), _) = preview_dims(48, 48, &settings);
        assert!(pw as u64 * ph as u64 <= PREVIEW_MAX_PIXELS);
    }
}
