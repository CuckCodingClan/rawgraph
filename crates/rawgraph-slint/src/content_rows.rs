//! The "Content" section of the Metadata panel (#143): formatting of the measured picture content
//! (brightness, hue, sharpness, palette, faces ...) from `CaptureInfo`. Pure, no Slint types.
//!
//! One image gives its values; several images give a `lo-hi` range per number (hue and palette
//! have no meaningful range and are left out). Content values pending (`content_read == 0`) read
//! "analysing..."; AI values not computed yet (`ai_read == 0`) and missing values read "-".

use rawgraph_core::CaptureInfo;

use crate::metadata::Row;

/// Shown while the background pass has not measured the image yet.
pub const PENDING: &str = "analysing...";
/// Shown for a value that is not there (AI pending or unavailable, nothing measured).
pub const MISSING: &str = "-";
/// Below this hue strength there is no dominant hue (contract).
pub const HUE_MIN_STRENGTH: f32 = 10.0;

/// The 12 hue sectors of 30 degrees, each centred on its first degree (red = 345..15).
const HUE_NAMES: [&str; 12] = ["red", "orange", "yellow", "chartreuse", "green", "spring green", "cyan", "azure", "blue", "violet", "magenta", "rose"];

/// Colour name of a hue angle in degrees (any finite angle; wraps).
pub fn hue_name(deg: f32) -> &'static str {
    let d = if deg.is_finite() { deg.rem_euclid(360.0) } else { 0.0 };
    HUE_NAMES[(((d + 15.0) / 30.0) as usize) % 12]
}

/// "28 deg, orange"; "none" when the hue strength is below `HUE_MIN_STRENGTH`; `None` when unknown.
pub fn hue_text(hue: Option<f32>, strength: Option<f32>) -> Option<String> {
    let (h, s) = (hue?, strength?);
    if s < HUE_MIN_STRENGTH {
        return Some("none".into());
    }
    let d = h.rem_euclid(360.0);
    Some(format!("{} deg, {}", d.round() as i64 % 360, hue_name(d)))
}

/// "#rrggbb".
pub fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// How a number is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// 0..100 values and counts: no decimals.
    Int,
    /// Percent of pixels: one decimal.
    Pct,
    /// Signed, with a word: "+12 warm" / "-8 cool".
    Warmth,
}

fn fmt(kind: Kind, v: f32) -> String {
    match kind {
        Kind::Int => format!("{}", v.round() as i64),
        Kind::Pct => format!("{v:.1}%"),
        Kind::Warmth => match v.round() as i64 {
            0 => "0 neutral".into(),
            r if r > 0 => format!("+{r} warm"),
            r => format!("{r} cool"),
        },
    }
}

/// One value, or "lo-hi" over several (single value when both read the same).
fn range_text(kind: Kind, vals: &[f32]) -> String {
    let lo = vals.iter().copied().fold(f32::INFINITY, f32::min);
    let hi = vals.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let (a, b) = (fmt(kind, lo), fmt(kind, hi));
    if a == b {
        return a;
    }
    match kind {
        Kind::Int => format!("{a}-{b}"),
        Kind::Pct => format!("{lo:.1}-{hi:.1}%"),
        Kind::Warmth => format!("{a} to {b}"),
    }
}

/// A numeric row: where its value comes from, and whether it needs the AI pass.
struct Field {
    label: &'static str,
    kind: Kind,
    ai: bool,
    get: fn(&CaptureInfo) -> Option<f32>,
}

const FIELDS_A: [Field; 5] = [
    Field { label: "Brightness", kind: Kind::Int, ai: false, get: |c| c.brightness },
    Field { label: "Saturation", kind: Kind::Int, ai: false, get: |c| c.saturation },
    // "Hue" (special) is inserted after Saturation by `content_rows`.
    Field { label: "Hue strength", kind: Kind::Int, ai: false, get: |c| c.hue_strength },
    Field { label: "Contrast", kind: Kind::Int, ai: false, get: |c| c.contrast },
    Field { label: "Highlights clipped", kind: Kind::Pct, ai: false, get: |c| c.clip_high },
];

const FIELDS_B: [Field; 5] = [
    Field { label: "Shadows clipped", kind: Kind::Pct, ai: false, get: |c| c.clip_low },
    Field { label: "Warmth", kind: Kind::Warmth, ai: false, get: |c| c.warmth },
    Field { label: "Sharpness", kind: Kind::Int, ai: false, get: |c| c.sharpness },
    Field { label: "Noise", kind: Kind::Int, ai: false, get: |c| c.noise },
    Field { label: "Colourfulness", kind: Kind::Int, ai: false, get: |c| c.colourfulness },
];

const FIELDS_C: [Field; 5] = [
    Field { label: "Persons", kind: Kind::Int, ai: true, get: |c| c.persons.map(f32::from) },
    Field { label: "Faces", kind: Kind::Int, ai: true, get: |c| c.faces.map(f32::from) },
    Field { label: "Closed eyes", kind: Kind::Int, ai: true, get: |c| c.eyes_closed.map(f32::from) },
    Field { label: "Sky", kind: Kind::Pct, ai: true, get: |c| c.sky_share },
    Field { label: "Subject brightness", kind: Kind::Int, ai: true, get: |c| c.subject_brightness },
];

fn ready(c: &CaptureInfo, ai: bool) -> bool {
    if ai { c.ai_read != 0 } else { c.content_read != 0 }
}

fn row(label: &str, value: String) -> Row {
    Row { label: label.into(), value, ..Row::default() }
}

fn numeric_row(f: &Field, infos: &[&CaptureInfo]) -> Row {
    let vals: Vec<f32> = infos.iter().filter(|c| ready(c, f.ai)).filter_map(|c| (f.get)(c)).filter(|v| v.is_finite()).collect();
    let text = if !vals.is_empty() {
        range_text(f.kind, &vals)
    } else if !f.ai && infos.iter().all(|c| !ready(c, false)) {
        PENDING.into()
    } else {
        MISSING.into()
    };
    row(f.label, text)
}

/// The rows of the "Content" section (a header row first) for the selected image(s).
/// Empty for no image.
pub fn content_rows(infos: &[&CaptureInfo]) -> Vec<Row> {
    if infos.is_empty() {
        return Vec::new();
    }
    let single = infos.first().copied().filter(|_| infos.len() == 1);
    let mut rows = vec![Row { label: "Content".into(), header: true, ..Row::default() }];
    rows.extend(FIELDS_A[..2].iter().map(|f| numeric_row(f, infos)));
    if let Some(c) = single {
        let text = if ready(c, false) { hue_text(c.hue, c.hue_strength).unwrap_or_else(|| MISSING.into()) } else { PENDING.into() };
        rows.push(row("Hue", text));
    }
    rows.extend(FIELDS_A[2..].iter().chain(FIELDS_B.iter()).map(|f| numeric_row(f, infos)));
    if let Some(c) = single {
        let colours = c.palette.filter(|_| ready(c, false));
        let mut r = row("Palette", colours.map_or_else(|| if ready(c, false) { MISSING.into() } else { PENDING.into() }, |p| p.map(hex).join(" ")));
        r.swatches = colours;
        rows.push(r);
    }
    rows.extend(FIELDS_C.iter().map(|f| numeric_row(f, infos)));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done() -> CaptureInfo {
        CaptureInfo {
            content_read: 1,
            ai_read: 1,
            brightness: Some(52.4),
            saturation: Some(30.6),
            hue: Some(28.0),
            hue_strength: Some(40.0),
            contrast: Some(61.0),
            clip_high: Some(0.04),
            clip_low: Some(1.26),
            warmth: Some(12.2),
            sharpness: Some(77.0),
            noise: Some(8.0),
            colourfulness: Some(44.0),
            palette: Some([[255, 0, 16], [0, 128, 255], [1, 2, 3]]),
            persons: Some(2),
            faces: Some(3),
            eyes_closed: Some(1),
            sky_share: Some(12.34),
            subject_brightness: Some(60.0),
            ..CaptureInfo::default()
        }
    }

    fn get<'a>(rows: &'a [Row], label: &str) -> &'a Row {
        rows.iter().find(|r| r.label == label).unwrap_or_else(|| panic!("no row {label}"))
    }

    #[test]
    fn hue_sectors_are_named_and_wrap() {
        assert_eq!(hue_name(0.0), "red");
        assert_eq!(hue_name(14.9), "red");
        assert_eq!(hue_name(15.0), "orange");
        assert_eq!(hue_name(28.0), "orange");
        assert_eq!(hue_name(120.0), "green");
        assert_eq!(hue_name(240.0), "blue");
        assert_eq!(hue_name(344.0), "rose");
        assert_eq!(hue_name(345.0), "red");
        assert_eq!(hue_name(360.0), "red");
        assert_eq!(hue_name(-30.0), "rose");
        assert_eq!(hue_name(f32::NAN), "red");
    }

    #[test]
    fn hue_text_needs_strength() {
        assert_eq!(hue_text(Some(28.0), Some(40.0)).as_deref(), Some("28 deg, orange"));
        assert_eq!(hue_text(Some(28.0), Some(9.9)).as_deref(), Some("none"));
        assert_eq!(hue_text(Some(359.7), Some(50.0)).as_deref(), Some("0 deg, red"));
        assert_eq!(hue_text(None, Some(50.0)), None);
    }

    #[test]
    fn a_finished_image_reads_in_the_right_precision() {
        let c = done();
        let rows = content_rows(&[&c]);
        assert_eq!(rows[0].label, "Content");
        assert!(rows[0].header);
        assert_eq!(get(&rows, "Brightness").value, "52");
        assert_eq!(get(&rows, "Saturation").value, "31");
        assert_eq!(get(&rows, "Hue").value, "28 deg, orange");
        assert_eq!(get(&rows, "Highlights clipped").value, "0.0%");
        assert_eq!(get(&rows, "Shadows clipped").value, "1.3%");
        assert_eq!(get(&rows, "Warmth").value, "+12 warm");
        assert_eq!(get(&rows, "Sky").value, "12.3%");
        assert_eq!(get(&rows, "Persons").value, "2");
        assert_eq!(get(&rows, "Closed eyes").value, "1");
        let p = get(&rows, "Palette");
        assert_eq!(p.value, "#ff0010 #0080ff #010203");
        assert_eq!(p.swatches, Some([[255, 0, 16], [0, 128, 255], [1, 2, 3]]));
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels.len(), 18, "header + 17 values: {labels:?}");
    }

    #[test]
    fn warmth_has_a_sign_and_a_word() {
        assert_eq!(fmt(Kind::Warmth, 12.0), "+12 warm");
        assert_eq!(fmt(Kind::Warmth, -8.0), "-8 cool");
        assert_eq!(fmt(Kind::Warmth, -0.3), "0 neutral");
        assert_eq!(fmt(Kind::Warmth, 0.0), "0 neutral");
    }

    #[test]
    fn no_dominant_hue_reads_none() {
        let c = CaptureInfo { hue_strength: Some(3.0), ..done() };
        assert_eq!(get(&content_rows(&[&c]), "Hue").value, "none");
    }

    #[test]
    fn pending_content_reads_analysing_and_pending_ai_a_dash() {
        let c = CaptureInfo::default();
        let rows = content_rows(&[&c]);
        for l in ["Brightness", "Hue", "Warmth", "Palette", "Sharpness"] {
            assert_eq!(get(&rows, l).value, PENDING, "{l}");
        }
        for l in ["Persons", "Faces", "Closed eyes", "Sky", "Subject brightness"] {
            assert_eq!(get(&rows, l).value, MISSING, "{l}");
        }
        assert_eq!(get(&rows, "Palette").swatches, None);
        // Content done, AI still to come.
        let c = CaptureInfo { ai_read: 0, persons: None, faces: None, eyes_closed: None, sky_share: None, subject_brightness: None, ..done() };
        let rows = content_rows(&[&c]);
        assert_eq!(get(&rows, "Brightness").value, "52");
        assert_eq!(get(&rows, "Faces").value, MISSING);
    }

    #[test]
    fn a_missing_value_of_a_measured_image_is_a_dash() {
        let c = CaptureInfo { sharpness: None, palette: None, hue: None, ..done() };
        let rows = content_rows(&[&c]);
        assert_eq!(get(&rows, "Sharpness").value, MISSING);
        assert_eq!(get(&rows, "Palette").value, MISSING);
        assert_eq!(get(&rows, "Hue").value, MISSING);
    }

    #[test]
    fn several_images_show_ranges_without_hue_and_palette() {
        let a = done();
        let b = CaptureInfo { brightness: Some(80.0), warmth: Some(-8.0), clip_low: Some(0.2), persons: Some(2), ..done() };
        let pending = CaptureInfo::default();
        let rows = content_rows(&[&a, &b, &pending]);
        assert_eq!(get(&rows, "Brightness").value, "52-80");
        assert_eq!(get(&rows, "Warmth").value, "-8 cool to +12 warm");
        assert_eq!(get(&rows, "Shadows clipped").value, "0.2-1.3%");
        assert_eq!(get(&rows, "Persons").value, "2", "equal values collapse");
        assert!(rows.iter().all(|r| r.label != "Hue" && r.label != "Palette"));
        assert_eq!(get(&content_rows(&[&pending, &pending]), "Brightness").value, PENDING);
    }

    #[test]
    fn no_image_no_rows() {
        assert!(content_rows(&[]).is_empty());
    }
}
