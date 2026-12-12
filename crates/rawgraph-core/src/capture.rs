//! Capture metadata and the capture-derived exposure value.

use serde::{Deserialize, Serialize};

/// Exposure-relevant metadata of one capture. Every field may be missing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CaptureInfo {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    /// ISO speed (arithmetic).
    pub iso: Option<f32>,
    /// Shutter time in seconds.
    pub shutter_s: Option<f32>,
    /// Aperture as f-number.
    pub aperture: Option<f32>,
    pub flash_fired: Option<bool>,
    /// EXIF camera-local time on the Unix timeline (no assumed timezone offset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_unix_ms: Option<i64>,
    /// The catalog has not tried to extract capture metadata yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scan_pending: bool,
    /// `Some(true)` = RAW/DNG sensor data, `Some(false)` = rendered file
    /// (JPEG/PNG/TIFF), `None` = unknown.
    #[serde(default)]
    pub raw: Option<bool>,
    /// White balance the file was developed with.
    #[serde(default)]
    pub as_shot_kelvin: Option<f32>,
    #[serde(default)]
    pub as_shot_tint: Option<f32>,
    /// DNG BaselineExposure in stops, when the file carries one.
    #[serde(default)]
    pub baseline_exposure: Option<f32>,
    /// Real focal length in millimetres (EXIF FocalLength), when the file records it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focal_mm: Option<f32>,
    /// Focal length in 35-mm-equivalent millimetres (EXIF FocalLengthIn35mmFilm), when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focal_35mm: Option<f32>,
    /// Camera roll in degrees from the maker notes (positive = camera turned clockwise seen from behind;
    /// each maker's sign is mapped to this in `rawgraph-io`), when the file records it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roll_deg: Option<f32>,
    /// Camera pitch (tilt up positive) in degrees from the maker notes, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pitch_deg: Option<f32>,
    /// The reader has looked for the focal length (found or not). Records saved before it was read
    /// lack the flag and are read again in the background once.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub focal_read: bool,
    /// The reader has looked for the camera roll / pitch (found or not). Records saved before it was read
    /// lack the flag and are read again in the background once.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub angles_read: bool,
    /// Camera body serial number (EXIF BodySerialNumber).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_serial: Option<String>,
    /// Lens serial number (EXIF LensSerialNumber).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lens_serial: Option<String>,
    /// EXIF ExposureProgram (0..8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure_program: Option<u8>,
    /// EXIF ExposureMode (0 auto, 1 manual, 2 auto bracket).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure_mode: Option<u8>,
    /// EXIF MeteringMode (0..6, 255).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metering_mode: Option<u8>,
    /// EXIF WhiteBalance mode (0 auto, 1 manual).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wb_mode: Option<u8>,
    /// EXIF LightSource.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light_source: Option<u16>,
    /// EXIF ExposureBiasValue (exposure compensation) in EV.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure_bias: Option<f32>,
    /// EXIF Software.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub software: Option<String>,
    /// The reader has looked for the fields above (found or not). Older records lack the flag and are
    /// read again in the background once.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub extra_read: bool,
    /// EXIF Orientation (1..=8; 5..=8 turn the picture by 90 degrees), when the file records it (#141).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orientation: Option<u16>,
    /// Stored pixel size of the full image before orientation, when known (#141).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// The file carries a GPS position (`Some(false)` = read and none found) (#141).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_gps: Option<bool>,
    /// The reader has looked for orientation / size / GPS (found or not). Older records lack the flag and
    /// are read again in the background once (#141).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub layout_read: bool,
    /// Library state of the image, filled in by the image provider at lookup time like `path` (never
    /// written to files; it lives in the project's image table): rating 0..=5, flag 0 none / 1 pick /
    /// 2 reject, colour label 0 none / 1 red / 2 yellow / 3 green / 4 blue / 5 purple (#141).
    #[serde(skip)]
    pub rating: u8,
    #[serde(skip)]
    pub flag: u8,
    #[serde(skip)]
    pub color_label: u8,
    /// Absolute path of the source file. Filled in by the image provider at
    /// lookup time (it is the project's business, not the capture's), so it is
    /// never written to files.
    #[serde(skip)]
    pub path: Option<String>,
    /// Keywords of the image (normalised, see `keywords`). Filled in by the image provider at
    /// lookup time like `path`: they live in the project's keyword table, not in the capture data,
    /// and are never written to files. Metadata Filter / Split by Metadata read them here.
    #[serde(skip)]
    pub keywords: Vec<String>,
}

/// Normalised form used for path comparisons: backslash read as `/`, repeated
/// separators collapsed, lower case.
pub fn normalize_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_sep = false;
    for c in s.chars() {
        if c == '/' || c == '\\' {
            if !last_sep {
                out.push('/');
            }
            last_sep = true;
        } else {
            out.extend(c.to_lowercase());
            last_sep = false;
        }
    }
    out
}

/// True if `path` lies inside `folder`: directly, or at any depth when
/// `recursive`. `/` and backslash are the same separator, case is ignored, trailing
/// separators of the folder are ignored. The folder itself is not inside
/// itself, and an empty `folder` contains nothing (callers treat "no folder"
/// as "everything" before asking).
pub fn path_in_folder(path: &str, folder: &str, recursive: bool) -> bool {
    if folder.is_empty() {
        return false;
    }
    let folder = normalize_path(folder);
    let path = normalize_path(path);
    let mut prefix = folder.trim_end_matches('/').to_owned();
    prefix.push('/');
    match path.strip_prefix(prefix.as_str()) {
        Some(rest) if !rest.is_empty() => recursive || !rest.contains('/'),
        _ => false,
    }
}

/// Last path component, lower-cased: the key under which a Merge compares file names.
pub(crate) fn name_key(path: &str) -> Option<String> {
    let last = path.rsplit(['/', '\\']).next().unwrap_or("");
    (!last.is_empty()).then(|| last.to_lowercase())
}

/// A numeric capture measure that a metadata filter can test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    Iso,
    ShutterSeconds,
    Aperture,
    Ev100,
    Flash,
    /// Text measure: the keywords of the image (no number; see `keywords_contain_text`).
    Keyword,
}

impl Measure {
    /// Display labels, indexed like [`Measure::from_index`].
    pub const LABELS: [&'static str; 6] = ["ISO", "Shutter time (s)", "Aperture (f)", "EV100", "Flash", "Keyword"];

    pub fn from_index(i: usize) -> Option<Measure> {
        match i {
            0 => Some(Measure::Iso),
            1 => Some(Measure::ShutterSeconds),
            2 => Some(Measure::Aperture),
            3 => Some(Measure::Ev100),
            4 => Some(Measure::Flash),
            5 => Some(Measure::Keyword),
            _ => None,
        }
    }
}

impl CaptureInfo {
    /// Value of one measure; `None` when the capture does not record it.
    /// Flash is 1.0 when fired, 0.0 when not fired.
    pub fn measure(&self, m: Measure) -> Option<f32> {
        match m {
            Measure::Iso => self.iso,
            Measure::ShutterSeconds => self.shutter_s,
            Measure::Aperture => self.aperture,
            Measure::Ev100 => self.ev100(),
            Measure::Flash => self.flash_fired.map(|f| if f { 1.0 } else { 0.0 }),
            Measure::Keyword => None,
        }
    }

    /// Capture-derived exposure value, referenced to ISO 100:
    ///
    /// `EV100 = log2(N² / t) − log2(ISO / 100)`
    ///
    /// Higher means a brighter scene. Returns `None` when ISO, shutter time or
    /// aperture is missing or not positive (for example adapted manual lenses
    /// that report f/0), so callers must treat the value as unknown instead of
    /// inventing one.
    pub fn ev100(&self) -> Option<f32> {
        let (iso, t, n) = (self.iso?, self.shutter_s?, self.aperture?);
        if iso > 0.0 && t > 0.0 && n > 0.0 {
            Some((n * n / t).log2() - (iso / 100.0).log2())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(iso: f32, t: f32, n: f32) -> CaptureInfo {
        CaptureInfo { iso: Some(iso), shutter_s: Some(t), aperture: Some(n), ..Default::default() }
    }

    #[test]
    fn new_fields_round_trip_and_old_json_still_loads() {
        let c = CaptureInfo {
            iso: Some(100.0),
            raw: Some(true),
            as_shot_kelvin: Some(5200.0),
            as_shot_tint: Some(-4.5),
            baseline_exposure: Some(0.75),
            ..Default::default()
        };
        let back: CaptureInfo = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        let old = r#"{"make":"X","model":null,"lens":null,"iso":200.0,"shutter_s":null,"aperture":null,"flash_fired":null}"#;
        let loaded: CaptureInfo = serde_json::from_str(old).unwrap();
        assert_eq!(loaded.make.as_deref(), Some("X"));
        assert_eq!(
            (loaded.raw, loaded.as_shot_kelvin, loaded.as_shot_tint, loaded.baseline_exposure),
            (None, None, None, None)
        );
        let minimal: CaptureInfo = serde_json::from_str("{}").unwrap();
        assert_eq!(minimal, CaptureInfo::default());
    }

    #[test]
    fn extra_fields_default_for_old_json_and_round_trip() {
        let old: CaptureInfo = serde_json::from_str(r#"{"make":"X","focal_read":true,"angles_read":true}"#).unwrap();
        assert!(!old.extra_read);
        assert_eq!((old.body_serial, old.lens_serial, old.exposure_program, old.exposure_bias, old.software), (None, None, None, None, None));
        let c = CaptureInfo {
            body_serial: Some("B1".into()),
            lens_serial: Some("L2".into()),
            exposure_program: Some(3),
            exposure_mode: Some(1),
            metering_mode: Some(5),
            wb_mode: Some(0),
            light_source: Some(21),
            exposure_bias: Some(-0.67),
            software: Some("v1".into()),
            extra_read: true,
            ..Default::default()
        };
        let json = serde_json::to_string(&c).unwrap();
        assert!(!serde_json::to_string(&CaptureInfo::default()).unwrap().contains("extra_read"));
        let back: CaptureInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn measures_expose_the_recorded_values() {
        let mut c = info(400.0, 0.01, 2.8);
        assert_eq!(c.measure(Measure::Iso), Some(400.0));
        assert_eq!(c.measure(Measure::ShutterSeconds), Some(0.01));
        assert_eq!(c.measure(Measure::Aperture), Some(2.8));
        assert_eq!(c.measure(Measure::Ev100), c.ev100());
        assert_eq!(c.measure(Measure::Flash), None);
        c.flash_fired = Some(true);
        assert_eq!(c.measure(Measure::Flash), Some(1.0));
        c.flash_fired = Some(false);
        assert_eq!(c.measure(Measure::Flash), Some(0.0));
        assert_eq!(CaptureInfo::default().measure(Measure::Ev100), None);
    }

    #[test]
    fn measure_indices_match_the_labels() {
        for i in 0..Measure::LABELS.len() {
            assert!(Measure::from_index(i).is_some());
        }
        assert_eq!(Measure::from_index(0), Some(Measure::Iso));
        assert_eq!(Measure::from_index(4), Some(Measure::Flash));
        assert_eq!(Measure::from_index(5), Some(Measure::Keyword));
        assert_eq!(Measure::from_index(6), None);
        assert_eq!(CaptureInfo { iso: Some(100.0), ..Default::default() }.measure(Measure::Keyword), None, "text measure has no number");
    }

    #[test]
    fn ev100_reference_points() {
        assert!((info(100.0, 1.0, 1.0).ev100().unwrap()).abs() < 1e-6);
        // "Sunny 16": f/16, 1/125 s, ISO 100 is about EV 15.
        assert!((info(100.0, 1.0 / 125.0, 16.0).ev100().unwrap() - 14.966).abs() < 1e-2);
        // Doubling ISO at the same settings means the scene was one stop darker.
        let a = info(100.0, 1.0 / 60.0, 4.0).ev100().unwrap();
        let b = info(200.0, 1.0 / 60.0, 4.0).ev100().unwrap();
        assert!((a - b - 1.0).abs() < 1e-5);
    }

    #[test]
    fn ev100_is_unknown_for_missing_or_invalid_metadata() {
        assert_eq!(CaptureInfo::default().ev100(), None);
        assert_eq!(info(100.0, 1.0, 0.0).ev100(), None);
        assert_eq!(info(0.0, 1.0, 2.8).ev100(), None);
    }
}
