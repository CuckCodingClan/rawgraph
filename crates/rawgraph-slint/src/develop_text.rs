//! Texts of the Controls column that say what a node does to the selected image, ported from the
//! egui inspector (`develop.rs`, `groups.rs`, `inspector.rs`): the White Balance "As shot" line and
//! the rendered-file note, the colour-profile line of a JPEG / PNG / TIFF, the Noise Reduction ISO
//! line and the Sharpen / Clarity / Filter notes. Pure functions; `source_controls/sections.rs` shows them.

use rawgraph_core::CaptureInfo;

/// Temperature assumed when a file has no as-shot white balance.
pub const ASSUMED_KELVIN: f32 = 6500.0;

/// "As shot: 5250 K, tint +8", or "As shot: unknown — using 6500 K".
pub fn as_shot_line(capture: Option<&CaptureInfo>) -> String {
    match capture.and_then(|c| c.as_shot_kelvin).filter(|k| k.is_finite() && *k > 0.0) {
        Some(k) => {
            let tint = capture.and_then(|c| c.as_shot_tint).filter(|t| t.is_finite()).unwrap_or(0.0);
            format!("As shot: {k:.0} K, tint {tint:+.0}")
        }
        None => format!("As shot: unknown \u{2014} using {ASSUMED_KELVIN:.0} K"),
    }
}

/// Note of the White Balance node for JPEG / PNG / TIFF sources.
pub const RENDERED_NOTE: &str = "Rendered file: the white balance is already baked in. The temperature here is relative to an assumed 6500 K.";

/// "Colour profile: …" of a rendered file and whether it is a warning.
pub fn profile_text(profile: &rawgraph_io::InputProfile) -> (String, bool) {
    use rawgraph_io::InputProfile;
    match profile {
        InputProfile::Untagged => ("Colour profile: untagged \u{2014} treated as sRGB".to_owned(), false),
        InputProfile::Srgb => ("Colour profile: sRGB".to_owned(), false),
        InputProfile::Matrix(name) => (format!("Colour profile: {name}"), false),
        InputProfile::UnsupportedTreatedAsSrgb(why) => (format!("Warning: the embedded colour profile cannot be used ({why}); the file is read as sRGB, so its colours may be off"), true),
    }
}

/// The line under Noise Reduction's "ISO adaptive" switch: what the strength is multiplied by for
/// the selected image.
pub fn iso_scale_line(iso: Option<f32>) -> String {
    let scale = rawgraph_core::iso_noise_scale(iso);
    match iso.filter(|v| v.is_finite() && *v > 0.0) {
        Some(v) => format!("ISO {v:.0} -> strength x {scale:.2}"),
        None => format!("ISO unknown -> x {scale:.2}"),
    }
}

pub const ISO_NOTE: &str = "The strength is scaled with the capture ISO of this image (tuned at ISO 2500).";
pub const SHARPEN_NOTE: &str = "Radius is in pixels of the full-size file; a reduced preview scales it, so the picture is judged at the same detail as the export. Zoom to 100 % to check the result.";
pub const CLARITY_NOTE: &str = "Clarity and Texture are calculated on the CPU; nodes after them still use the GPU.";
pub const HIGH_PASS_NOTE: &str = "High pass: 0.5 + input \u{2212} low pass (unclipped RGB); alpha is unchanged.";
pub const FILTER_INPUT_NOTE: &str = "Add Input can expose Radius as a full-range intensity map, or Direction (hue) for Motion blur.";

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(kelvin: Option<f32>, tint: Option<f32>) -> CaptureInfo {
        CaptureInfo { as_shot_kelvin: kelvin, as_shot_tint: tint, ..Default::default() }
    }

    #[test]
    fn as_shot_texts() {
        assert_eq!(as_shot_line(Some(&capture(Some(5250.0), Some(8.0)))), "As shot: 5250 K, tint +8");
        assert_eq!(as_shot_line(Some(&capture(Some(3200.4), Some(-12.0)))), "As shot: 3200 K, tint -12");
        assert_eq!(as_shot_line(Some(&capture(Some(5000.0), None))), "As shot: 5000 K, tint +0");
        assert_eq!(as_shot_line(Some(&capture(None, None))), "As shot: unknown \u{2014} using 6500 K");
        assert_eq!(as_shot_line(None), "As shot: unknown \u{2014} using 6500 K");
        assert!(as_shot_line(Some(&capture(Some(0.0), Some(1.0)))).contains("unknown"));
        assert!(RENDERED_NOTE.contains("baked in") && RENDERED_NOTE.contains("6500 K"));
    }

    #[test]
    fn profile_lines_warn_only_for_unusable_profiles() {
        use rawgraph_io::InputProfile;
        assert_eq!(profile_text(&InputProfile::Srgb), ("Colour profile: sRGB".to_owned(), false));
        assert!(profile_text(&InputProfile::Untagged).0.contains("untagged"));
        assert_eq!(profile_text(&InputProfile::Matrix("Adobe RGB (1998)".into())).0, "Colour profile: Adobe RGB (1998)");
        let (text, warn) = profile_text(&InputProfile::UnsupportedTreatedAsSrgb("CMYK".into()));
        assert!(warn && text.starts_with("Warning") && text.contains("CMYK"));
    }

    #[test]
    fn the_iso_line_shows_the_factor_or_says_unknown() {
        assert_eq!(iso_scale_line(Some(2500.0)), "ISO 2500 -> strength x 1.00");
        assert_eq!(iso_scale_line(Some(10000.0)), "ISO 10000 -> strength x 2.00");
        assert_eq!(iso_scale_line(Some(100.0)), "ISO 100 -> strength x 0.25");
        assert_eq!(iso_scale_line(None), "ISO unknown -> x 1.00");
        assert_eq!(iso_scale_line(Some(0.0)), "ISO unknown -> x 1.00");
        assert_eq!(iso_scale_line(Some(f32::NAN)), "ISO unknown -> x 1.00");
    }
}
