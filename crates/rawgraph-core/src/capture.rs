//! Capture metadata and the capture-derived exposure value.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

pub use crate::content::{AI_CONTENT_VERSION, CONTENT_VERSION};
use crate::content::{AiContent, ContentStats};

/// A hue below this strength (0..100) is no real hue: the Hue filter key treats it as missing.
pub const MIN_HUE_STRENGTH: f32 = 10.0;

fn is_zero(v: &u8) -> bool {
    *v == 0
}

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
    /// Filled by the fast header reader only (`rawgraph_io::read_header_capture`, #145): the EXIF fields are
    /// there, white balance, baseline exposure, camera angles and the developed size are not. The full read
    /// follows in the background and clears the flag.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub header_only: bool,
    /// Content values (#143, see `content`), measured on a neutral small decode of the picture: mean L* lightness 0..100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brightness: Option<f32>,
    /// Mean HSV saturation 0..100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saturation: Option<f32>,
    /// Dominant hue in degrees 0..360 (meaningful when `hue_strength` is not small).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hue: Option<f32>,
    /// How dominant the hue is, 0..100 (0 = grey or many colours).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hue_strength: Option<f32>,
    /// Spread of the lightness (p95 - p5 of L*), 0..100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contrast: Option<f32>,
    /// Share of pixels with a channel at 254/255 or more, in percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_high: Option<f32>,
    /// Share of near-black pixels (luma <= 2/255), in percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_low: Option<f32>,
    /// Mean b* of Lab, -100 (cool / blue) .. 100 (warm / yellow).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warmth: Option<f32>,
    /// Version of the computation that produced the content statistics (0 = never computed). Values
    /// older than [`CONTENT_VERSION`] are computed again in the background once.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub content_read: u8,
    /// Sharpness 0..100 (focus / motion blur score).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharpness: Option<f32>,
    /// Estimated noise level 0..100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise: Option<f32>,
    /// Colourfulness 0..100 (Hasler-Suesstrunk, scaled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colourfulness: Option<f32>,
    /// The three dominant colours, most frequent first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub palette: Option<[[u8; 3]; 3]>,
    /// Perceptual hash for near-duplicate search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sim_hash: Option<u64>,
    /// Number of persons found (AI, source picture).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persons: Option<u16>,
    /// Number of faces found (AI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faces: Option<u16>,
    /// Faces with closed eyes (AI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eyes_closed: Option<u16>,
    /// Share of the picture that is sky, 0..100 (AI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sky_share: Option<f32>,
    /// Mean L* of the main subject (AI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_brightness: Option<f32>,
    /// Version of the AI content values (0 = never computed).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub ai_read: u8,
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

/// Choice lists of the filter keys (the option index is what a range stores).
pub const FLAG_CHOICES: &[&str] = &["No flag", "Pick", "Reject"];
pub const LABEL_CHOICES: &[&str] = &["No label", "Red", "Yellow", "Green", "Blue", "Purple"];
pub const FILE_TYPE_CHOICES: &[&str] = &["RAW", "Rendered (JPEG, PNG, ...)"];
pub const ORIENTATION_CHOICES: &[&str] = &["Landscape", "Portrait", "Square"];
pub const EXPOSURE_MODE_CHOICES: &[&str] = &["Auto", "Manual", "Auto bracket"];
pub const EXPOSURE_PROGRAM_CHOICES: &[&str] = &[
    "Not defined",
    "Manual",
    "Normal program",
    "Aperture priority",
    "Shutter priority",
    "Creative (slow)",
    "Action (fast)",
    "Portrait",
    "Landscape",
];
pub const METERING_CHOICES: &[&str] = &["Unknown", "Average", "Center-weighted", "Spot", "Multi-spot", "Pattern / matrix", "Partial", "Other"];
pub const WB_MODE_CHOICES: &[&str] = &["Auto", "Manual"];
pub const GPS_CHOICES: &[&str] = &["Has GPS position", "No GPS position"];

/// How the ranges of a filter key are edited and tested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    /// A number; a range is `min..=max`.
    Number,
    /// Text; the name of a range is the text to look for (case-insensitive "contains").
    Text,
    /// One of a fixed list; a range is a set of option indices.
    Choice(&'static [&'static str]),
    /// Capture date and time; a range is `from..=to` in Unix milliseconds (camera-local time), open ends allowed.
    DateTime,
    /// Minutes since midnight of the camera-local time; a range is `from..=to` in minutes and may wrap midnight.
    TimeOfDay,
    /// Hue in degrees 0..360; a range is `min..=max` and wraps through 360 when `min > max` (330 to 30 = reds).
    Hue,
}

/// The value of a key for one image (see [`CaptureInfo::key_value`]).
#[derive(Clone, Debug, PartialEq)]
pub enum KeyValue<'a> {
    Num(f32),
    Text(Cow<'a, str>),
    /// Index into the choice list of the key.
    Choice(usize),
    /// Unix milliseconds on the camera-local timeline.
    Time(i64),
    /// Minute of the day, 0..1440.
    Minute(i64),
}

impl KeyValue<'_> {
    /// The same value without a borrow of the capture.
    pub fn into_owned(self) -> KeyValue<'static> {
        match self {
            KeyValue::Num(v) => KeyValue::Num(v),
            KeyValue::Text(t) => KeyValue::Text(Cow::Owned(t.into_owned())),
            KeyValue::Choice(c) => KeyValue::Choice(c),
            KeyValue::Time(t) => KeyValue::Time(t),
            KeyValue::Minute(m) => KeyValue::Minute(m),
        }
    }
}

/// A capture key that a metadata filter can test. The discriminants are the stored `measure` choice
/// index: only ever append.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    Iso,
    ShutterSeconds,
    Aperture,
    Ev100,
    Flash,
    /// Text measure: the keywords of the image (see `keywords_contain_text`).
    Keyword,
    /// Make and model.
    Camera,
    Lens,
    /// Real focal length in millimetres.
    FocalLength,
    FocalLength35,
    /// Exposure compensation in EV.
    ExposureBias,
    CaptureTime,
    TimeOfDay,
    Rating,
    Flag,
    ColourLabel,
    FileType,
    Orientation,
    FileName,
    Folder,
    BodySerial,
    LensSerial,
    ExposureMode,
    ExposureProgram,
    MeteringMode,
    WbMode,
    AsShotKelvin,
    Gps,
    // Content statistics of the unedited preview (#143), appended.
    Brightness,
    Saturation,
    /// Dominant hue in degrees; images with a hue strength below [`MIN_HUE_STRENGTH`] have no hue.
    Hue,
    HueStrength,
    Contrast,
    ClipHigh,
    ClipLow,
    Warmth,
    Sharpness,
    Noise,
    Colourfulness,
    /// AI: number of persons (source picture).
    Persons,
    /// AI: number of faces.
    Faces,
    /// AI: share of sky in percent.
    SkyShare,
    /// AI: mean L* of the main subject.
    SubjectBrightness,
    /// AI: faces with closed eyes.
    EyesClosed,
}

impl Measure {
    /// Every key in stored order (`ALL[i] as usize == i`).
    pub const ALL: [Measure; 44] = [
        Measure::Iso,
        Measure::ShutterSeconds,
        Measure::Aperture,
        Measure::Ev100,
        Measure::Flash,
        Measure::Keyword,
        Measure::Camera,
        Measure::Lens,
        Measure::FocalLength,
        Measure::FocalLength35,
        Measure::ExposureBias,
        Measure::CaptureTime,
        Measure::TimeOfDay,
        Measure::Rating,
        Measure::Flag,
        Measure::ColourLabel,
        Measure::FileType,
        Measure::Orientation,
        Measure::FileName,
        Measure::Folder,
        Measure::BodySerial,
        Measure::LensSerial,
        Measure::ExposureMode,
        Measure::ExposureProgram,
        Measure::MeteringMode,
        Measure::WbMode,
        Measure::AsShotKelvin,
        Measure::Gps,
        Measure::Brightness,
        Measure::Saturation,
        Measure::Hue,
        Measure::HueStrength,
        Measure::Contrast,
        Measure::ClipHigh,
        Measure::ClipLow,
        Measure::Warmth,
        Measure::Sharpness,
        Measure::Noise,
        Measure::Colourfulness,
        Measure::Persons,
        Measure::Faces,
        Measure::SkyShare,
        Measure::SubjectBrightness,
        Measure::EyesClosed,
    ];

    /// Display labels, indexed like [`Measure::from_index`].
    pub const LABELS: [&'static str; 44] = [
        "ISO",
        "Shutter time (s)",
        "Aperture (f)",
        "EV100",
        "Flash",
        "Keyword",
        "Camera",
        "Lens",
        "Focal length (mm)",
        "Focal length (35 mm eq.)",
        "Exposure compensation (EV)",
        "Capture date / time",
        "Time of day",
        "Rating",
        "Pick / reject flag",
        "Colour label",
        "File type (RAW / rendered)",
        "Orientation",
        "File name",
        "Folder",
        "Body serial number",
        "Lens serial number",
        "Exposure mode",
        "Exposure program",
        "Metering mode",
        "White balance mode",
        "As-shot white balance (K)",
        "GPS position",
        "Brightness",
        "Saturation",
        "Hue (deg)",
        "Hue strength",
        "Contrast",
        "Highlights clipped (%)",
        "Shadows clipped (%)",
        "Warmth",
        "Sharpness",
        "Noise",
        "Colourfulness",
        "Persons",
        "Faces",
        "Sky (%)",
        "Subject brightness",
        "Closed eyes (faces)",
    ];

    /// The order the dropdown lists the keys in: camera, lens and exposure first, then time, library,
    /// file and technical keys, then the content group.
    pub const DISPLAY_ORDER: [Measure; 44] = [
        Measure::Camera,
        Measure::Lens,
        Measure::FocalLength,
        Measure::FocalLength35,
        Measure::Iso,
        Measure::ShutterSeconds,
        Measure::Aperture,
        Measure::ExposureBias,
        Measure::Ev100,
        Measure::Flash,
        Measure::ExposureProgram,
        Measure::ExposureMode,
        Measure::MeteringMode,
        Measure::CaptureTime,
        Measure::TimeOfDay,
        Measure::Rating,
        Measure::Flag,
        Measure::ColourLabel,
        Measure::Keyword,
        Measure::FileName,
        Measure::Folder,
        Measure::FileType,
        Measure::Orientation,
        Measure::WbMode,
        Measure::AsShotKelvin,
        Measure::BodySerial,
        Measure::LensSerial,
        Measure::Gps,
        Measure::Brightness,
        Measure::Saturation,
        Measure::Hue,
        Measure::HueStrength,
        Measure::Contrast,
        Measure::ClipHigh,
        Measure::ClipLow,
        Measure::Warmth,
        Measure::Sharpness,
        Measure::Noise,
        Measure::Colourfulness,
        Measure::Persons,
        Measure::Faces,
        Measure::SkyShare,
        Measure::SubjectBrightness,
        Measure::EyesClosed,
    ];

    pub fn from_index(i: usize) -> Option<Measure> {
        Self::ALL.get(i).copied()
    }

    pub fn label(self) -> &'static str {
        Self::LABELS[self as usize]
    }

    /// How the ranges of this key are edited and tested.
    pub fn kind(self) -> KeyKind {
        match self {
            Measure::Iso
            | Measure::ShutterSeconds
            | Measure::Aperture
            | Measure::Ev100
            | Measure::Flash
            | Measure::FocalLength
            | Measure::FocalLength35
            | Measure::ExposureBias
            | Measure::Rating
            | Measure::AsShotKelvin => KeyKind::Number,
            Measure::Brightness
            | Measure::Saturation
            | Measure::HueStrength
            | Measure::Contrast
            | Measure::ClipHigh
            | Measure::ClipLow
            | Measure::Warmth
            | Measure::Sharpness
            | Measure::Noise
            | Measure::Colourfulness
            | Measure::Persons
            | Measure::Faces
            | Measure::SkyShare
            | Measure::SubjectBrightness
            | Measure::EyesClosed => KeyKind::Number,
            Measure::Hue => KeyKind::Hue,
            Measure::Keyword | Measure::Camera | Measure::Lens | Measure::FileName | Measure::Folder | Measure::BodySerial | Measure::LensSerial => KeyKind::Text,
            Measure::CaptureTime => KeyKind::DateTime,
            Measure::TimeOfDay => KeyKind::TimeOfDay,
            Measure::Flag => KeyKind::Choice(FLAG_CHOICES),
            Measure::ColourLabel => KeyKind::Choice(LABEL_CHOICES),
            Measure::FileType => KeyKind::Choice(FILE_TYPE_CHOICES),
            Measure::Orientation => KeyKind::Choice(ORIENTATION_CHOICES),
            Measure::ExposureMode => KeyKind::Choice(EXPOSURE_MODE_CHOICES),
            Measure::ExposureProgram => KeyKind::Choice(EXPOSURE_PROGRAM_CHOICES),
            Measure::MeteringMode => KeyKind::Choice(METERING_CHOICES),
            Measure::WbMode => KeyKind::Choice(WB_MODE_CHOICES),
            Measure::Gps => KeyKind::Choice(GPS_CHOICES),
        }
    }
}

fn text_value(s: Option<&str>) -> Option<KeyValue<'_>> {
    s.map(|s| KeyValue::Text(Cow::Borrowed(s)))
}

/// File name of a path with `/` or `\` separators.
fn file_name_of(path: &str) -> Option<&str> {
    let last = path.rsplit(['/', '\\']).next().unwrap_or("");
    (!last.is_empty()).then_some(last)
}

impl CaptureInfo {
    /// Stores the content values and marks them as computed by this version of the maths.
    pub fn set_content(&mut self, s: &ContentStats) {
        self.brightness = Some(s.brightness);
        self.saturation = Some(s.saturation);
        self.hue = Some(s.hue);
        self.hue_strength = Some(s.hue_strength);
        self.contrast = Some(s.contrast);
        self.clip_high = Some(s.clip_high);
        self.clip_low = Some(s.clip_low);
        self.warmth = Some(s.warmth);
        self.sharpness = Some(s.sharpness);
        self.noise = Some(s.noise);
        self.colourfulness = Some(s.colourfulness);
        self.palette = Some(s.palette);
        self.sim_hash = Some(s.sim_hash);
        self.content_read = CONTENT_VERSION;
    }

    /// Stores the AI values and marks them as computed by this version.
    pub fn set_ai_content(&mut self, a: &AiContent) {
        self.persons = Some(a.persons);
        self.faces = Some(a.faces);
        self.eyes_closed = Some(a.eyes_closed);
        self.sky_share = Some(a.sky_share);
        self.subject_brightness = Some(a.subject_brightness);
        self.ai_read = AI_CONTENT_VERSION;
    }

    /// The stored content values, `None` while they were never computed.
    pub fn content(&self) -> Option<ContentStats> {
        if self.content_read == 0 {
            return None;
        }
        Some(ContentStats {
            brightness: self.brightness.unwrap_or_default(),
            saturation: self.saturation.unwrap_or_default(),
            hue: self.hue.unwrap_or_default(),
            hue_strength: self.hue_strength.unwrap_or_default(),
            contrast: self.contrast.unwrap_or_default(),
            clip_high: self.clip_high.unwrap_or_default(),
            clip_low: self.clip_low.unwrap_or_default(),
            warmth: self.warmth.unwrap_or_default(),
            sharpness: self.sharpness.unwrap_or_default(),
            noise: self.noise.unwrap_or_default(),
            colourfulness: self.colourfulness.unwrap_or_default(),
            palette: self.palette.unwrap_or_default(),
            sim_hash: self.sim_hash.unwrap_or_default(),
        })
    }

    /// The content values have to be computed (again): never computed, or by older maths.
    pub fn needs_content(&self) -> bool {
        self.content_read < CONTENT_VERSION
    }

    /// Takes over the content and AI values of `old` when they are newer than this record's (a metadata
    /// read replaces the whole capture, but knows nothing about the picture's content).
    pub fn keep_content_of(&mut self, old: &CaptureInfo) {
        if old.content_read > self.content_read {
            self.brightness = old.brightness;
            self.saturation = old.saturation;
            self.hue = old.hue;
            self.hue_strength = old.hue_strength;
            self.contrast = old.contrast;
            self.clip_high = old.clip_high;
            self.clip_low = old.clip_low;
            self.warmth = old.warmth;
            self.sharpness = old.sharpness;
            self.noise = old.noise;
            self.colourfulness = old.colourfulness;
            self.palette = old.palette;
            self.sim_hash = old.sim_hash;
            self.content_read = old.content_read;
        }
        if old.ai_read > self.ai_read {
            self.persons = old.persons;
            self.faces = old.faces;
            self.eyes_closed = old.eyes_closed;
            self.sky_share = old.sky_share;
            self.subject_brightness = old.subject_brightness;
            self.ai_read = old.ai_read;
        }
    }

    /// Value of one numeric measure; `None` when the capture does not record it or the key is not a
    /// number. Flash is 1.0 when fired, 0.0 when not fired.
    pub fn measure(&self, m: Measure) -> Option<f32> {
        match m {
            Measure::Iso => self.iso,
            Measure::ShutterSeconds => self.shutter_s,
            Measure::Aperture => self.aperture,
            Measure::Ev100 => self.ev100(),
            Measure::Flash => self.flash_fired.map(|f| if f { 1.0 } else { 0.0 }),
            Measure::FocalLength => self.focal_mm,
            Measure::FocalLength35 => self.focal_35mm,
            Measure::ExposureBias => self.exposure_bias,
            Measure::Rating => Some(f32::from(self.rating)),
            Measure::AsShotKelvin => self.as_shot_kelvin,
            Measure::Brightness => self.brightness,
            Measure::Saturation => self.saturation,
            Measure::Hue => self.hue.filter(|_| self.hue_strength.is_some_and(|s| s >= MIN_HUE_STRENGTH)),
            Measure::HueStrength => self.hue_strength,
            Measure::Contrast => self.contrast,
            Measure::ClipHigh => self.clip_high,
            Measure::ClipLow => self.clip_low,
            Measure::Warmth => self.warmth,
            Measure::Sharpness => self.sharpness,
            Measure::Noise => self.noise,
            Measure::Colourfulness => self.colourfulness,
            Measure::Persons => self.persons.map(f32::from),
            Measure::Faces => self.faces.map(f32::from),
            Measure::SkyShare => self.sky_share,
            Measure::SubjectBrightness => self.subject_brightness,
            Measure::EyesClosed => self.eyes_closed.map(f32::from),
            // Text, choice and time keys have no single number (see `key_value`).
            _ => None,
        }
    }

    /// Make and model as one text ("Canon EOS R5"; the make is left out when the model already holds it).
    fn camera_name(&self) -> Option<String> {
        let clean = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        match (clean(&self.make), clean(&self.model)) {
            (Some(make), Some(model)) => Some(if model.to_lowercase().contains(&make.to_lowercase()) { model } else { format!("{make} {model}") }),
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        }
    }

    /// 0 landscape, 1 portrait, 2 square from the stored size turned by the EXIF orientation.
    fn orientation_class(&self) -> Option<usize> {
        let (mut w, mut h) = (self.width?, self.height?);
        if w == 0 || h == 0 {
            return None;
        }
        if matches!(self.orientation, Some(5..=8)) {
            std::mem::swap(&mut w, &mut h);
        }
        Some(match w.cmp(&h) {
            std::cmp::Ordering::Greater => 0,
            std::cmp::Ordering::Less => 1,
            std::cmp::Ordering::Equal => 2,
        })
    }

    /// Value of any key for the filter; `None` when the capture does not record it. The Keyword key
    /// has no single value (the keywords are tested by `keywords_contain_text`), so it gives `None` here.
    pub fn key_value(&self, m: Measure) -> Option<KeyValue<'_>> {
        let text = text_value;
        match m {
            Measure::Iso
            | Measure::ShutterSeconds
            | Measure::Aperture
            | Measure::Ev100
            | Measure::Flash
            | Measure::FocalLength
            | Measure::FocalLength35
            | Measure::ExposureBias
            | Measure::Rating
            | Measure::AsShotKelvin
            | Measure::Brightness
            | Measure::Saturation
            | Measure::Hue
            | Measure::HueStrength
            | Measure::Contrast
            | Measure::ClipHigh
            | Measure::ClipLow
            | Measure::Warmth
            | Measure::Sharpness
            | Measure::Noise
            | Measure::Colourfulness
            | Measure::Persons
            | Measure::Faces
            | Measure::SkyShare
            | Measure::SubjectBrightness
            | Measure::EyesClosed => self.measure(m).map(KeyValue::Num),
            Measure::Keyword => None,
            Measure::Camera => self.camera_name().map(|s| KeyValue::Text(Cow::Owned(s))),
            Measure::Lens => text(self.lens.as_deref().filter(|s| !s.trim().is_empty())),
            Measure::BodySerial => text(self.body_serial.as_deref().filter(|s| !s.trim().is_empty())),
            Measure::LensSerial => text(self.lens_serial.as_deref().filter(|s| !s.trim().is_empty())),
            Measure::FileName => text(self.path.as_deref().and_then(file_name_of)),
            Measure::Folder => {
                let path = self.path.as_deref()?;
                let folder = &path[..path.rfind(['/', '\\'])?];
                if folder.is_empty() {
                    None
                } else if folder.contains('\\') {
                    Some(KeyValue::Text(Cow::Owned(folder.replace('\\', "/"))))
                } else {
                    Some(KeyValue::Text(Cow::Borrowed(folder)))
                }
            }
            Measure::CaptureTime => self.captured_unix_ms.map(KeyValue::Time),
            Measure::TimeOfDay => self.captured_unix_ms.map(|ms| KeyValue::Minute(ms.div_euclid(60_000).rem_euclid(1440))),
            Measure::Flag => Some(KeyValue::Choice(usize::from(self.flag.min(2)))),
            Measure::ColourLabel => Some(KeyValue::Choice(usize::from(self.color_label.min(5)))),
            Measure::FileType => self.raw.map(|raw| KeyValue::Choice(usize::from(!raw))),
            Measure::Orientation => self.orientation_class().map(KeyValue::Choice),
            Measure::ExposureMode => self.exposure_mode.filter(|v| *v <= 2).map(|v| KeyValue::Choice(usize::from(v))),
            Measure::ExposureProgram => self.exposure_program.filter(|v| *v <= 8).map(|v| KeyValue::Choice(usize::from(v))),
            Measure::MeteringMode => self.metering_mode.map(|v| KeyValue::Choice(if v <= 6 { usize::from(v) } else { 7 })),
            Measure::WbMode => self.wb_mode.filter(|v| *v <= 1).map(|v| KeyValue::Choice(usize::from(v))),
            Measure::Gps => self.has_gps.map(|g| KeyValue::Choice(usize::from(!g))),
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
            assert_eq!(Measure::ALL[i] as usize, i, "the stored index is the discriminant");
            assert_eq!(Measure::from_index(i).unwrap().label(), Measure::LABELS[i]);
        }
        assert_eq!(Measure::from_index(0), Some(Measure::Iso));
        assert_eq!(Measure::from_index(4), Some(Measure::Flash));
        assert_eq!(Measure::from_index(5), Some(Measure::Keyword));
        assert_eq!(Measure::from_index(Measure::LABELS.len()), None);
        assert_eq!(CaptureInfo { iso: Some(100.0), ..Default::default() }.measure(Measure::Keyword), None, "text measure has no number");
        // Saved projects store these indices: the first six never move.
        assert_eq!(
            [Measure::Iso, Measure::ShutterSeconds, Measure::Aperture, Measure::Ev100, Measure::Flash, Measure::Keyword].map(|m| m as usize),
            [0, 1, 2, 3, 4, 5]
        );
        let mut display: Vec<usize> = Measure::DISPLAY_ORDER.iter().map(|m| *m as usize).collect();
        display.sort_unstable();
        assert_eq!(display, (0..Measure::LABELS.len()).collect::<Vec<_>>(), "the dropdown order lists every key once");
    }

    fn local(y: i64, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        crate::metadata_edit::time_fix::text::from_civil(y, mo, d, h, mi, 0).unwrap()
    }

    #[test]
    fn key_values_of_every_kind() {
        let c = CaptureInfo {
            make: Some("Canon".into()),
            model: Some("Canon EOS R5".into()),
            lens: Some("RF 24-70mm".into()),
            focal_mm: Some(35.0),
            focal_35mm: Some(35.0),
            exposure_bias: Some(-0.7),
            captured_unix_ms: Some(local(2024, 5, 1, 22, 30)),
            rating: 4,
            flag: 1,
            color_label: 3,
            raw: Some(true),
            path: Some("D:\\Photos\\2024\\IMG_0001.CR3".into()),
            body_serial: Some("B123".into()),
            lens_serial: Some(" ".into()),
            exposure_mode: Some(1),
            exposure_program: Some(3),
            metering_mode: Some(255),
            wb_mode: Some(0),
            as_shot_kelvin: Some(5200.0),
            has_gps: Some(false),
            ..Default::default()
        };
        let text = |m| match c.key_value(m) {
            Some(KeyValue::Text(t)) => Some(t.into_owned()),
            _ => None,
        };
        assert_eq!(text(Measure::Camera).as_deref(), Some("Canon EOS R5"), "the make is not repeated");
        assert_eq!(text(Measure::Lens).as_deref(), Some("RF 24-70mm"));
        assert_eq!(text(Measure::FileName).as_deref(), Some("IMG_0001.CR3"));
        assert_eq!(text(Measure::Folder).as_deref(), Some("D:/Photos/2024"));
        assert_eq!(text(Measure::BodySerial).as_deref(), Some("B123"));
        assert_eq!(text(Measure::LensSerial), None, "a blank serial is missing");
        assert_eq!(c.key_value(Measure::FocalLength), Some(KeyValue::Num(35.0)));
        assert_eq!(c.key_value(Measure::ExposureBias), Some(KeyValue::Num(-0.7)));
        assert_eq!(c.key_value(Measure::Rating), Some(KeyValue::Num(4.0)));
        assert_eq!(c.key_value(Measure::AsShotKelvin), Some(KeyValue::Num(5200.0)));
        assert_eq!(c.key_value(Measure::CaptureTime), Some(KeyValue::Time(local(2024, 5, 1, 22, 30))));
        assert_eq!(c.key_value(Measure::TimeOfDay), Some(KeyValue::Minute(22 * 60 + 30)));
        assert_eq!(c.key_value(Measure::Flag), Some(KeyValue::Choice(1)));
        assert_eq!(c.key_value(Measure::ColourLabel), Some(KeyValue::Choice(3)));
        assert_eq!(c.key_value(Measure::FileType), Some(KeyValue::Choice(0)));
        assert_eq!(c.key_value(Measure::ExposureMode), Some(KeyValue::Choice(1)));
        assert_eq!(c.key_value(Measure::ExposureProgram), Some(KeyValue::Choice(3)));
        assert_eq!(c.key_value(Measure::MeteringMode), Some(KeyValue::Choice(7)), "255 is Other");
        assert_eq!(c.key_value(Measure::WbMode), Some(KeyValue::Choice(0)));
        assert_eq!(c.key_value(Measure::Gps), Some(KeyValue::Choice(1)), "read, none found: no GPS");
        assert_eq!(c.key_value(Measure::Keyword), None);
        // Nothing known: only the library state (rating / flag / label) always has a value.
        let none = CaptureInfo::default();
        for m in Measure::ALL {
            let always = matches!(m, Measure::Rating | Measure::Flag | Measure::ColourLabel);
            assert_eq!(none.key_value(m).is_some(), always, "{m:?}");
        }
        let rendered = CaptureInfo { raw: Some(false), ..Default::default() };
        assert_eq!(rendered.key_value(Measure::FileType), Some(KeyValue::Choice(1)));
    }

    #[test]
    fn time_of_day_uses_the_local_timeline_also_before_1970() {
        let c = |ms| CaptureInfo { captured_unix_ms: Some(ms), ..Default::default() };
        assert_eq!(c(0).key_value(Measure::TimeOfDay), Some(KeyValue::Minute(0)));
        assert_eq!(c(-60_000).key_value(Measure::TimeOfDay), Some(KeyValue::Minute(1439)));
        assert_eq!(c(local(2024, 2, 29, 0, 5)).key_value(Measure::TimeOfDay), Some(KeyValue::Minute(5)));
    }

    #[test]
    fn orientation_comes_from_the_size_turned_by_the_exif_orientation() {
        let o = |w, h, orientation| {
            let c = CaptureInfo { width: Some(w), height: Some(h), orientation, ..Default::default() };
            c.key_value(Measure::Orientation).map(KeyValue::into_owned)
        };
        assert_eq!(o(6000, 4000, None), Some(KeyValue::Choice(0)), "landscape");
        assert_eq!(o(6000, 4000, Some(1)), Some(KeyValue::Choice(0)));
        assert_eq!(o(6000, 4000, Some(6)), Some(KeyValue::Choice(1)), "EXIF 6 turns it into a portrait");
        assert_eq!(o(6000, 4000, Some(8)), Some(KeyValue::Choice(1)));
        assert_eq!(o(6000, 4000, Some(3)), Some(KeyValue::Choice(0)), "180 degrees keeps the shape");
        assert_eq!(o(4000, 6000, Some(6)), Some(KeyValue::Choice(0)), "a stored portrait turned back");
        assert_eq!(o(4000, 4000, Some(6)), Some(KeyValue::Choice(2)), "square");
        assert_eq!(o(0, 4000, None), None);
        assert_eq!(CaptureInfo::default().key_value(Measure::Orientation), None, "no size known");
    }

    #[test]
    fn folder_and_file_name_of_unusual_paths() {
        let f = |p: &str| CaptureInfo { path: Some(p.into()), ..Default::default() };
        assert_eq!(f("/a/b/c.jpg").key_value(Measure::Folder), Some(KeyValue::Text("/a/b".into())));
        assert_eq!(f("c.jpg").key_value(Measure::Folder), None, "no folder part");
        assert_eq!(f("c.jpg").key_value(Measure::FileName), Some(KeyValue::Text("c.jpg".into())));
        assert_eq!(f("/a/b/").key_value(Measure::FileName), None);
        assert_eq!(CaptureInfo::default().key_value(Measure::FileName), None);
    }

    #[test]
    fn key_kinds_cover_the_classification() {
        assert_eq!(Measure::Iso.kind(), KeyKind::Number);
        assert_eq!(Measure::Camera.kind(), KeyKind::Text);
        assert_eq!(Measure::Keyword.kind(), KeyKind::Text);
        assert_eq!(Measure::CaptureTime.kind(), KeyKind::DateTime);
        assert_eq!(Measure::TimeOfDay.kind(), KeyKind::TimeOfDay);
        assert_eq!(Measure::Flag.kind(), KeyKind::Choice(FLAG_CHOICES));
        for m in Measure::ALL {
            if let KeyKind::Choice(options) = m.kind() {
                assert!(options.len() >= 2 && options.len() <= usize::from(crate::graph::MAX_CHOICE_INDEX) + 1, "{m:?}");
            }
        }
    }

    #[test]
    fn content_fields_round_trip_and_old_json_means_not_computed() {
        let old: CaptureInfo = serde_json::from_str(r#"{"make":"X"}"#).unwrap();
        assert_eq!(old.content_read, 0);
        assert!(old.needs_content());
        assert_eq!((old.brightness, old.hue, old.warmth), (None, None, None));
        assert!(!serde_json::to_string(&CaptureInfo::default()).unwrap().contains("content_read"));
        let mut c = CaptureInfo::default();
        let s = ContentStats { brightness: 40.0, saturation: 30.0, hue: 28.0, hue_strength: 60.0, contrast: 50.0, clip_high: 1.5, clip_low: 0.5, warmth: 12.0, sharpness: 70.0, noise: 5.0, colourfulness: 33.0, palette: [[1, 2, 3], [4, 5, 6], [7, 8, 9]], sim_hash: 0xDEAD_BEEF };
        c.set_content(&s);
        assert_eq!(c.content_read, CONTENT_VERSION);
        assert!(!c.needs_content());
        let back: CaptureInfo = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        assert_eq!(back.measure(Measure::Brightness), Some(40.0));
        assert_eq!(back.content(), Some(s));
        assert_eq!(CaptureInfo::default().content(), None);
    }

    #[test]
    fn ai_values_round_trip_and_survive_a_metadata_read() {
        let mut c = CaptureInfo::default();
        c.set_ai_content(&AiContent { persons: 2, faces: 3, eyes_closed: 1, sky_share: 40.0, subject_brightness: 55.0 });
        assert_eq!(c.ai_read, AI_CONTENT_VERSION);
        assert_eq!((c.measure(Measure::Persons), c.measure(Measure::Faces), c.measure(Measure::EyesClosed)), (Some(2.0), Some(3.0), Some(1.0)));
        assert_eq!((c.measure(Measure::SkyShare), c.measure(Measure::SubjectBrightness)), (Some(40.0), Some(55.0)));
        let back: CaptureInfo = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        let mut fresh = CaptureInfo::default();
        fresh.keep_content_of(&c);
        assert_eq!((fresh.persons, fresh.ai_read, fresh.content_read), (Some(2), AI_CONTENT_VERSION, 0));
    }

    #[test]
    fn content_measures_are_appended_and_keep_old_indices() {
        assert_eq!(Measure::Gps as usize, 27);
        let new = [
            Measure::Brightness, Measure::Saturation, Measure::Hue, Measure::HueStrength, Measure::Contrast, Measure::ClipHigh, Measure::ClipLow, Measure::Warmth,
            Measure::Sharpness, Measure::Noise, Measure::Colourfulness, Measure::Persons, Measure::Faces, Measure::SkyShare, Measure::SubjectBrightness, Measure::EyesClosed,
        ];
        assert_eq!(new.map(|m| m as usize), [28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43]);
        assert_eq!(Measure::EyesClosed.label(), "Closed eyes (faces)");
        assert_eq!(Measure::SkyShare.label(), "Sky (%)");
        assert_eq!(Measure::Hue.label(), "Hue (deg)");
        assert_eq!(Measure::Warmth.label(), "Warmth");
        assert_eq!(Measure::Hue.kind(), KeyKind::Hue);
        assert_eq!(Measure::Contrast.kind(), KeyKind::Number);
    }

    #[test]
    fn weak_hue_counts_as_missing_and_hue_ranges_wrap() {
        let mut c = CaptureInfo { hue: Some(10.0), hue_strength: Some(9.9), ..Default::default() };
        assert_eq!(c.key_value(Measure::Hue), None);
        assert_eq!(c.key_value(Measure::HueStrength), Some(KeyValue::Num(9.9)));
        c.hue_strength = Some(10.0);
        assert_eq!(c.key_value(Measure::Hue), Some(KeyValue::Num(10.0)));
        let reds = crate::graph::NamedRange::number("reds", 330.0, 30.0);
        let m = |deg| crate::graph::range_matches(&reds, &KeyValue::Num(deg), false);
        assert!(m(350.0) && m(0.0) && m(30.0) && m(330.0));
        assert!(!m(31.0) && !m(180.0) && !m(329.0));
        let greens = crate::graph::NamedRange::number("greens", 90.0, 150.0);
        assert!(crate::graph::range_matches(&greens, &KeyValue::Num(120.0), false));
        assert!(!crate::graph::range_matches(&greens, &KeyValue::Num(200.0), false));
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
