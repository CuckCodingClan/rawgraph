//! Timeline panel model (pure, no Slint): histogram of the gallery's images over capture time or any numeric
//! capture property, split by a breakdown (z) dimension. `timeline_glue.rs` feeds it and shows the result.

use std::collections::HashMap;
use std::path::Path;

use rawgraph_core::{CaptureInfo, ImageId};
use rawgraph_project::ColorLabel;

/// Most breakdown keys shown separately; the rest are merged into "Other".
pub const MAX_Z: usize = 8;

/// What the x axis measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XAxis {
    Time,
    Iso,
    Aperture,
    Shutter,
    Focal,
    Focal35,
    Kelvin,
    Tint,
    BaselineExposure,
    Roll,
    Pitch,
    // Content values (#143), measured on the neutral small decode; appended so older indices keep their meaning.
    Brightness,
    Saturation,
    Hue,
    Contrast,
    Warmth,
    Sharpness,
    Noise,
    Colourfulness,
    SkyShare,
    Persons,
    /// Exposure value EV100 from aperture, shutter time and ISO (#154), appended.
    Ev,
}

/// Every X axis in a STABLE order (new axes are only appended). The picker's display order is `X_MENU`.
#[cfg_attr(not(test), allow(dead_code))]
pub const X_AXES: [XAxis; 22] = [
    XAxis::Time,
    XAxis::Iso,
    XAxis::Aperture,
    XAxis::Shutter,
    XAxis::Focal,
    XAxis::Focal35,
    XAxis::Kelvin,
    XAxis::Tint,
    XAxis::BaselineExposure,
    XAxis::Roll,
    XAxis::Pitch,
    XAxis::Brightness,
    XAxis::Saturation,
    XAxis::Hue,
    XAxis::Contrast,
    XAxis::Warmth,
    XAxis::Sharpness,
    XAxis::Noise,
    XAxis::Colourfulness,
    XAxis::SkyShare,
    XAxis::Persons,
    XAxis::Ev,
];

/// One row of the X picker: a non-selectable section header or an axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XRow {
    Header(&'static str),
    Item(XAxis),
}

/// Display order of the X picker (grouped like the gallery's sort menu; headers are not selectable).
pub const X_MENU: [XRow; 24] = [
    XRow::Header("Capture"),
    XRow::Item(XAxis::Time),
    XRow::Item(XAxis::Iso),
    XRow::Item(XAxis::Aperture),
    XRow::Item(XAxis::Shutter),
    XRow::Item(XAxis::Ev),
    XRow::Item(XAxis::Focal),
    XRow::Item(XAxis::Focal35),
    XRow::Item(XAxis::Kelvin),
    XRow::Item(XAxis::Tint),
    XRow::Item(XAxis::BaselineExposure),
    XRow::Item(XAxis::Roll),
    XRow::Item(XAxis::Pitch),
    XRow::Header("Content"),
    XRow::Item(XAxis::Brightness),
    XRow::Item(XAxis::Saturation),
    XRow::Item(XAxis::Hue),
    XRow::Item(XAxis::Contrast),
    XRow::Item(XAxis::Warmth),
    XRow::Item(XAxis::Sharpness),
    XRow::Item(XAxis::Noise),
    XRow::Item(XAxis::Colourfulness),
    XRow::Item(XAxis::SkyShare),
    XRow::Item(XAxis::Persons),
];

/// The axis of picker row `i` (`None` for a header or an index past the end).
pub fn x_from_menu(i: usize) -> Option<XAxis> {
    match X_MENU.get(i)? {
        XRow::Item(x) => Some(*x),
        XRow::Header(_) => None,
    }
}

/// Hue values below this strength (0..100) are "no dominant hue" and count as missing.
const HUE_MIN_STRENGTH: f32 = 10.0;

impl XAxis {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_index(i: usize) -> XAxis {
        X_AXES.get(i).copied().unwrap_or(XAxis::Time)
    }

    /// Whole-number axis (bins of at least 1, integer ticks).
    pub fn is_integer(self) -> bool {
        self == XAxis::Persons
    }

    pub fn label(self) -> &'static str {
        match self {
            XAxis::Time => "Capture time",
            XAxis::Iso => "ISO",
            XAxis::Aperture => "Aperture",
            XAxis::Shutter => "Shutter speed",
            XAxis::Focal => "Focal length",
            XAxis::Focal35 => "Focal length (35 mm eq.)",
            XAxis::Kelvin => "White balance (K)",
            XAxis::Tint => "White balance tint",
            XAxis::BaselineExposure => "Baseline exposure",
            XAxis::Roll => "Camera roll",
            XAxis::Pitch => "Camera pitch",
            XAxis::Brightness => "Brightness",
            XAxis::Saturation => "Saturation",
            XAxis::Hue => "Hue (deg)",
            XAxis::Contrast => "Contrast",
            XAxis::Warmth => "Warmth",
            XAxis::Sharpness => "Sharpness",
            XAxis::Noise => "Noise",
            XAxis::Colourfulness => "Colourfulness",
            XAxis::SkyShare => "Sky (%)",
            XAxis::Persons => "Persons",
            XAxis::Ev => "EV",
        }
    }

    /// Log-scaled axis (needs positive values).
    pub fn is_log(self) -> bool {
        matches!(self, XAxis::Iso | XAxis::Shutter | XAxis::Aperture)
    }

    /// The value of this property in `c` (seconds since the Unix epoch for the time), when it is recorded.
    pub fn value(self, c: &CaptureInfo) -> Option<f64> {
        let v = match self {
            XAxis::Time => c.captured_unix_ms.map(|ms| ms as f64 / 1000.0),
            XAxis::Iso => c.iso.map(f64::from),
            XAxis::Aperture => c.aperture.map(f64::from),
            XAxis::Shutter => c.shutter_s.map(f64::from),
            XAxis::Focal => c.focal_mm.map(f64::from),
            XAxis::Focal35 => c.focal_35mm.map(f64::from),
            XAxis::Kelvin => c.as_shot_kelvin.map(f64::from),
            XAxis::Tint => c.as_shot_tint.map(f64::from),
            XAxis::BaselineExposure => c.baseline_exposure.map(f64::from),
            XAxis::Roll => c.roll_deg.map(f64::from),
            XAxis::Pitch => c.pitch_deg.map(f64::from),
            XAxis::Brightness => c.brightness.map(f64::from),
            XAxis::Saturation => c.saturation.map(f64::from),
            // Without a dominant hue (strength below 10) the hue is not meaningful: missing.
            XAxis::Hue => c.hue.filter(|_| c.hue_strength.is_none_or(|s| s >= HUE_MIN_STRENGTH)).map(f64::from),
            XAxis::Contrast => c.contrast.map(f64::from),
            XAxis::Warmth => c.warmth.map(f64::from),
            XAxis::Sharpness => c.sharpness.map(f64::from),
            XAxis::Noise => c.noise.map(f64::from),
            XAxis::Colourfulness => c.colourfulness.map(f64::from),
            XAxis::SkyShare => c.sky_share.map(f64::from),
            XAxis::Persons => c.persons.map(f64::from),
            // The same EV100 as the Metadata panel and the Metadata Filter (`CaptureInfo::ev100`).
            XAxis::Ev => c.ev100().map(f64::from),
        }?;
        if !v.is_finite() || (self.is_log() && v <= 0.0) {
            return None;
        }
        Some(v)
    }

    /// A value of this axis as text (with its unit).
    pub fn fmt(self, v: f64) -> String {
        match self {
            XAxis::Time => fmt_datetime(v as i64),
            XAxis::Shutter => {
                if v < 0.95 {
                    format!("1/{}", (1.0 / v).round() as i64)
                } else {
                    format!("{}s", fmt_num(v))
                }
            }
            XAxis::Aperture => format!("f/{}", fmt_num(v)),
            XAxis::Focal | XAxis::Focal35 => format!("{} mm", fmt_num(v)),
            XAxis::Kelvin => format!("{} K", fmt_num(v)),
            XAxis::BaselineExposure => format!("{} EV", fmt_num(v)),
            XAxis::Roll | XAxis::Pitch => format!("{}°", fmt_num(v)),
            XAxis::Hue => format!("{}°", fmt_num(v)),
            XAxis::SkyShare => format!("{} %", fmt_num(v)),
            XAxis::Persons => format!("{}", v.round() as i64),
            XAxis::Ev => format!("{} EV", fmt_num(v)),
            XAxis::Iso
            | XAxis::Tint
            | XAxis::Brightness
            | XAxis::Saturation
            | XAxis::Contrast
            | XAxis::Warmth
            | XAxis::Sharpness
            | XAxis::Noise
            | XAxis::Colourfulness => fmt_num(v),
        }
    }

    /// A value as the Stats panel's chips and hover lines show it (#161): ISO, shutter time and aperture rounded to
    /// the nearest real camera value (third stops), EV to one decimal, white balance to whole kelvin; everything
    /// else as [`XAxis::fmt`]. A selection bound like ISO 196.37 reads "200".
    pub fn fmt_display(self, v: f64) -> String {
        use crate::timeline_filter::{APERTURE_LADDER, ISO_LADDER, SHUTTER_LADDER};
        match self {
            XAxis::Iso => self.fmt(nearest_rung(&ISO_LADDER, v)),
            XAxis::Shutter => self.fmt(nearest_rung(&SHUTTER_LADDER, v)),
            XAxis::Aperture => self.fmt(nearest_rung(&APERTURE_LADDER, v)),
            XAxis::Ev => {
                let r = (v * 10.0).round() / 10.0;
                // No "-0.0 EV".
                format!("{:.1} EV", if r.abs() < 0.05 { 0.0 } else { r })
            }
            XAxis::Kelvin => format!("{} K", v.round() as i64),
            _ => self.fmt(v),
        }
    }

    /// A range of this axis as display text: "ISO 160 – 250", "1/250 – 1/60", "f/4" (both ends the same: one
    /// value). Bare numbers get the axis name in front; values with a unit (f/, s, EV, dates) stand alone.
    pub fn fmt_range(self, lo: f64, hi: f64) -> String {
        let (a, b) = (self.fmt_display(lo.min(hi)), self.fmt_display(lo.max(hi)));
        let body = if a == b { a.clone() } else { format!("{a} – {b}") };
        if a.parse::<f64>().is_ok() {
            format!("{} {body}", self.label())
        } else {
            body
        }
    }
}

/// The value of `ladder` nearest to `v` in stops (log distance); `v` itself when it is not positive.
fn nearest_rung(ladder: &[f64], v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 {
        return v;
    }
    let t = v.ln();
    ladder.iter().copied().min_by(|a, b| (a.ln() - t).abs().total_cmp(&(b.ln() - t).abs())).unwrap_or(v)
}

/// The breakdown dimension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZAxis {
    None,
    Camera,
    Lens,
    FileType,
    Flash,
    CameraSerial,
    LensSerial,
    Software,
    Iso,
    Aperture,
    Shutter,
    ExposureBias,
    ExposureProgram,
    ExposureMode,
    MeteringMode,
    WbMode,
    LightSource,
    Kelvin,
    Tint,
    Focal,
    Focal35,
    Rating,
    ColorLabel,
    Folder,
    Keyword,
}

/// Every breakdown, in a STABLE order: indices 0..=4 (None, Camera, Lens, FileType, Flash) must keep their meaning,
/// so new variants are only appended. The picker's display order is `Z_MENU`.
#[cfg_attr(not(test), allow(dead_code))]
pub const Z_AXES: [ZAxis; 25] = [
    ZAxis::None, ZAxis::Camera, ZAxis::Lens, ZAxis::FileType, ZAxis::Flash,
    ZAxis::CameraSerial, ZAxis::LensSerial, ZAxis::Software, ZAxis::Iso, ZAxis::Aperture, ZAxis::Shutter, ZAxis::ExposureBias,
    ZAxis::ExposureProgram, ZAxis::ExposureMode, ZAxis::MeteringMode, ZAxis::WbMode, ZAxis::LightSource, ZAxis::Kelvin, ZAxis::Tint,
    ZAxis::Focal, ZAxis::Focal35, ZAxis::Rating, ZAxis::ColorLabel, ZAxis::Folder, ZAxis::Keyword,
];

/// One row of the Z picker: a non-selectable section header or a breakdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZRow {
    Header(&'static str),
    Item(ZAxis),
}

/// Display order of the Z picker (grouped; headers are not selectable).
pub const Z_MENU: [ZRow; 30] = [
    ZRow::Item(ZAxis::None),
    ZRow::Header("Camera"),
    ZRow::Item(ZAxis::Camera), ZRow::Item(ZAxis::CameraSerial), ZRow::Item(ZAxis::Lens), ZRow::Item(ZAxis::LensSerial), ZRow::Item(ZAxis::Software),
    ZRow::Header("Exposure"),
    ZRow::Item(ZAxis::Iso), ZRow::Item(ZAxis::Aperture), ZRow::Item(ZAxis::Shutter), ZRow::Item(ZAxis::ExposureBias),
    ZRow::Item(ZAxis::ExposureProgram), ZRow::Item(ZAxis::ExposureMode), ZRow::Item(ZAxis::MeteringMode), ZRow::Item(ZAxis::Flash),
    ZRow::Header("White balance"),
    ZRow::Item(ZAxis::WbMode), ZRow::Item(ZAxis::LightSource), ZRow::Item(ZAxis::Kelvin), ZRow::Item(ZAxis::Tint),
    ZRow::Header("Optics"),
    ZRow::Item(ZAxis::Focal), ZRow::Item(ZAxis::Focal35),
    ZRow::Header("Library"),
    ZRow::Item(ZAxis::FileType), ZRow::Item(ZAxis::Rating), ZRow::Item(ZAxis::ColorLabel), ZRow::Item(ZAxis::Folder), ZRow::Item(ZAxis::Keyword),
];

/// The breakdown of picker row `i` (`None` for a header or an index past the end).
pub fn z_from_menu(i: usize) -> Option<ZAxis> {
    match Z_MENU.get(i)? {
        ZRow::Item(z) => Some(*z),
        ZRow::Header(_) => None,
    }
}

/// What a breakdown key is computed from: the capture data plus the project's per-image fields.
#[derive(Clone, Copy, Debug)]
pub struct ZSource<'a> {
    pub cap: &'a CaptureInfo,
    pub rating: u8,
    pub label: Option<ColorLabel>,
    /// Source file (the project entry's own path; falls back to `cap.path`).
    pub path: Option<&'a Path>,
    /// Keywords of the image (falls back to `cap.keywords` when empty).
    pub keywords: &'a [String],
}

impl<'a> ZSource<'a> {
    /// Capture data only: unrated, no label, no path, no keywords beyond those in `cap`.
    pub fn from_cap(cap: &'a CaptureInfo) -> Self {
        ZSource { cap, rating: 0, label: None, path: None, keywords: &[] }
    }
}

fn unknown() -> String {
    "Unknown".to_owned()
}

fn named(v: u32, table: &[(u32, &str)]) -> String {
    table.iter().find(|(n, _)| *n == v).map(|(_, s)| (*s).to_owned()).unwrap_or_else(|| format!("Other ({v})"))
}

/// A value shown the way the X axis shows it ("400", "f/2.8", "1/250", "35 mm").
fn numeric_key(x: XAxis, c: &CaptureInfo) -> String {
    x.value(c).map(|v| x.fmt(v)).unwrap_or_else(unknown)
}

/// The number behind a numeric breakdown key (for ordering the legend); `None` for "Unknown" and the like.
fn z_number(z: ZAxis, k: &str) -> Option<f64> {
    match z {
        ZAxis::Iso | ZAxis::Tint => k.parse().ok(),
        ZAxis::Aperture => k.strip_prefix("f/")?.parse().ok(),
        ZAxis::Shutter => match k.strip_prefix("1/") {
            Some(d) => d.parse::<f64>().ok().filter(|d| *d > 0.0).map(|d| 1.0 / d),
            None => k.strip_suffix('s')?.parse().ok(),
        },
        ZAxis::ExposureBias => {
            if k == "0 EV" {
                Some(0.0)
            } else {
                k.strip_suffix(" EV")?.parse().ok()
            }
        }
        ZAxis::Kelvin => k.strip_suffix(" K")?.parse().ok(),
        ZAxis::Focal | ZAxis::Focal35 => k.strip_suffix(" mm")?.parse().ok(),
        ZAxis::Rating => {
            if k == "Unrated" {
                Some(0.0)
            } else {
                k.strip_suffix(" stars").or_else(|| k.strip_suffix(" star"))?.parse().ok()
            }
        }
        _ => None,
    }
}

impl ZAxis {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_index(i: usize) -> ZAxis {
        Z_AXES.get(i).copied().unwrap_or(ZAxis::None)
    }

    /// Orders the (already chosen) legend keys of a numeric breakdown by value; "Unknown" goes last.
    /// Other breakdowns keep the frequency order.
    pub fn order_keys(self, keys: &mut [String]) {
        if !matches!(self, ZAxis::Iso | ZAxis::Aperture | ZAxis::Shutter | ZAxis::ExposureBias | ZAxis::Kelvin | ZAxis::Tint | ZAxis::Focal | ZAxis::Focal35 | ZAxis::Rating) {
            return;
        }
        keys.sort_by(|a, b| match (z_number(self, a), z_number(self, b)) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.cmp(b),
        });
    }

    pub fn label(self) -> &'static str {
        match self {
            ZAxis::None => "None",
            ZAxis::Camera => "Camera",
            ZAxis::Lens => "Lens",
            ZAxis::FileType => "File type",
            ZAxis::Flash => "Flash",
            ZAxis::CameraSerial => "Camera serial",
            ZAxis::LensSerial => "Lens serial",
            ZAxis::Software => "Software",
            ZAxis::Iso => "ISO",
            ZAxis::Aperture => "Aperture",
            ZAxis::Shutter => "Shutter speed",
            ZAxis::ExposureBias => "Exposure compensation",
            ZAxis::ExposureProgram => "Exposure program",
            ZAxis::ExposureMode => "Exposure mode",
            ZAxis::MeteringMode => "Metering mode",
            ZAxis::WbMode => "White balance mode",
            ZAxis::LightSource => "Light source",
            ZAxis::Kelvin => "As-shot white balance",
            ZAxis::Tint => "As-shot tint",
            ZAxis::Focal => "Focal length",
            ZAxis::Focal35 => "Focal length (35 mm eq.)",
            ZAxis::Rating => "Rating",
            ZAxis::ColorLabel => "Colour label",
            ZAxis::Folder => "Folder",
            ZAxis::Keyword => "Keyword (first)",
        }
    }

    pub fn key(self, s: &ZSource) -> String {
        let c = s.cap;
        let text = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        match self {
            ZAxis::CameraSerial => match (text(&c.body_serial), text(&c.model)) {
                (Some(serial), Some(model)) => format!("{model} · {serial}"),
                (Some(serial), None) => serial,
                (None, _) => unknown(),
            },
            ZAxis::LensSerial => text(&c.lens_serial).unwrap_or_else(unknown),
            ZAxis::Software => text(&c.software).unwrap_or_else(unknown),
            ZAxis::Iso => numeric_key(XAxis::Iso, c),
            ZAxis::Aperture => numeric_key(XAxis::Aperture, c),
            ZAxis::Shutter => numeric_key(XAxis::Shutter, c),
            ZAxis::Focal => numeric_key(XAxis::Focal, c),
            ZAxis::Focal35 => numeric_key(XAxis::Focal35, c),
            ZAxis::ExposureBias => c
                .exposure_bias
                .filter(|v| v.is_finite())
                .map(|v| {
                    let thirds = (f64::from(v) * 3.0).round() as i64;
                    if thirds == 0 { "0 EV".to_owned() } else { format!("{:+.1} EV", thirds as f64 / 3.0) }
                })
                .unwrap_or_else(unknown),
            ZAxis::ExposureProgram => c
                .exposure_program
                .map(|v| named(u32::from(v), &[(0, "Not defined"), (1, "Manual"), (2, "Normal program"), (3, "Aperture priority"), (4, "Shutter priority"), (5, "Creative"), (6, "Action"), (7, "Portrait"), (8, "Landscape")]))
                .unwrap_or_else(unknown),
            ZAxis::ExposureMode => c.exposure_mode.map(|v| named(u32::from(v), &[(0, "Auto"), (1, "Manual"), (2, "Auto bracket")])).unwrap_or_else(unknown),
            ZAxis::MeteringMode => c
                .metering_mode
                .map(|v| named(u32::from(v), &[(0, "Unknown"), (1, "Average"), (2, "Center-weighted average"), (3, "Spot"), (4, "Multi-spot"), (5, "Pattern"), (6, "Partial"), (255, "Other")]))
                .unwrap_or_else(unknown),
            ZAxis::WbMode => c.wb_mode.map(|v| named(u32::from(v), &[(0, "Auto"), (1, "Manual")])).unwrap_or_else(unknown),
            ZAxis::LightSource => c
                .light_source
                .map(|v| {
                    named(
                        u32::from(v),
                        &[
                            (0, "Unknown"), (1, "Daylight"), (2, "Fluorescent"), (3, "Tungsten"), (4, "Flash"), (9, "Fine weather"), (10, "Cloudy"), (11, "Shade"),
                            (12, "Daylight fluorescent"), (13, "Day white fluorescent"), (14, "Cool white fluorescent"), (15, "White fluorescent"),
                            (17, "Standard light A"), (18, "Standard light B"), (19, "Standard light C"), (20, "D55"), (21, "D65"), (22, "D75"), (23, "D50"),
                            (24, "ISO studio tungsten"), (255, "Other"),
                        ],
                    )
                })
                .unwrap_or_else(unknown),
            ZAxis::Kelvin => c
                .as_shot_kelvin
                .filter(|k| k.is_finite() && *k > 0.0)
                .map(|k| format!("{} K", (f64::from(k) / 100.0).round() as i64 * 100))
                .unwrap_or_else(unknown),
            ZAxis::Tint => c.as_shot_tint.filter(|t| t.is_finite()).map(|t| format!("{}", t.round() as i64)).unwrap_or_else(unknown),
            // "3 stars" as text: the legend font has no U+2605 star glyph.
            ZAxis::Rating => match s.rating.min(5) {
                0 => "Unrated".to_owned(),
                1 => "1 star".to_owned(),
                n => format!("{n} stars"),
            },
            ZAxis::ColorLabel => match s.label {
                Some(ColorLabel::Red) => "Red",
                Some(ColorLabel::Yellow) => "Yellow",
                Some(ColorLabel::Green) => "Green",
                Some(ColorLabel::Blue) => "Blue",
                Some(ColorLabel::Purple) => "Purple",
                None => "No label",
            }
            .to_owned(),
            ZAxis::Folder => {
                let path = s.path.map(|p| p.to_string_lossy().into_owned()).or_else(|| c.path.clone()).unwrap_or_default();
                // Both separators, whatever the platform running the code.
                let mut parts: Vec<&str> = path.split(['/', '\\']).collect();
                parts.pop();
                parts.into_iter().rev().find(|p| !p.is_empty()).map(str::to_owned).unwrap_or_else(unknown)
            }
            ZAxis::Keyword => {
                let list = if s.keywords.is_empty() { &c.keywords[..] } else { s.keywords };
                list.iter().map(|k| k.trim()).filter(|k| !k.is_empty()).min_by_key(|k| (k.to_lowercase(), *k)).map(str::to_owned).unwrap_or_else(unknown)
            }
            _ => self.key_basic(c),
        }
    }

    fn key_basic(self, c: &CaptureInfo) -> String {
        let text = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        match self {
            ZAxis::None => "All".to_owned(),
            ZAxis::Camera => match (text(&c.make), text(&c.model)) {
                (Some(make), Some(model)) => {
                    if model.to_lowercase().starts_with(&make.to_lowercase()) {
                        model
                    } else {
                        format!("{make} {model}")
                    }
                }
                (None, Some(model)) => model,
                (Some(make), None) => make,
                (None, None) => "Unknown".to_owned(),
            },
            ZAxis::Lens => text(&c.lens).unwrap_or_else(|| "Unknown".to_owned()),
            ZAxis::FileType => match c.raw {
                Some(true) => "RAW",
                Some(false) => "Rendered",
                None => "Unknown",
            }
            .to_owned(),
            ZAxis::Flash => match c.flash_fired {
                Some(true) => "Flash",
                Some(false) => "No flash",
                None => "Unknown",
            }
            .to_owned(),
            _ => unknown(),
        }
    }
}

/// How the Timeline view draws the breakdown (#161: Scatter is a view of the Stats panel now, not a style).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Stacked,
    Lanes,
}

impl Style {
    /// Index of the Stacked / Lanes switch (`TimelineState.style`).
    pub fn from_index(i: usize) -> Style {
        match i {
            1 => Style::Lanes,
            _ => Style::Stacked,
        }
    }
}

/// The Y axis of the Scatter view (#161): a second capture axis (bubbles), or Images = the number of images per
/// automatic X bin (a histogram of X drawn as stacked bars, coloured by the breakdown).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScatterY {
    Images,
    Axis(XAxis),
}

impl ScatterY {
    pub fn label(self) -> &'static str {
        match self {
            ScatterY::Images => "Images",
            ScatterY::Axis(a) => a.label(),
        }
    }
}

/// The Scatter view's Y when the user has not picked one (or picked X's axis): never the X axis itself, so the
/// first chart is a real scatter (ISO on X gets Shutter speed, everything else ISO).
pub fn default_y(x: XAxis) -> XAxis {
    if x == XAxis::Iso {
        XAxis::Shutter
    } else {
        XAxis::Iso
    }
}

/// Rows of the Scatter view's Y picker: Images first, then the X picker's rows.
#[cfg_attr(not(test), allow(dead_code))]
pub const Y_MENU_LEN: usize = X_MENU.len() + 1;

/// The Y choice of picker row `i` (`None` for a header or past the end).
pub fn y_from_menu(i: usize) -> Option<ScatterY> {
    match i {
        0 => Some(ScatterY::Images),
        _ => x_from_menu(i - 1).map(ScatterY::Axis),
    }
}

/// The picker row of Y choice `y`.
pub fn y_menu_row(y: ScatterY) -> usize {
    match y {
        ScatterY::Images => 0,
        ScatterY::Axis(a) => X_MENU.iter().position(|r| *r == XRow::Item(a)).map_or(0, |i| i + 1),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bin {
    /// Range in data units (seconds for the time).
    pub lo: f64,
    pub hi: f64,
    /// Images per breakdown key (index as in `Timeline::z_keys`).
    pub counts: Vec<u32>,
    pub total: u32,
    /// The image with the smallest value in the bin.
    pub first: Option<ImageId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tick {
    /// Position along the axis, 0..=1.
    pub frac: f32,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Timeline {
    pub x: XAxis,
    pub z: ZAxis,
    pub bins: Vec<Bin>,
    pub z_keys: Vec<String>,
    /// Images per breakdown key over all bins.
    pub z_totals: Vec<u32>,
    pub ticks: Vec<Tick>,
    /// Axis range in the transformed space (ln for log axes).
    pub t0: f64,
    pub t1: f64,
    /// Bin boundaries in the transformed space: `bins.len() + 1` strictly increasing values from `t0` to `t1`.
    /// Inner boundaries sit on multiples of the bin step; the first and last bin are clipped to `t0`/`t1`, so bins
    /// differ in width (their real duration) at the two ends.
    pub edges: Vec<f64>,
    /// Values (transformed space) of the images inside `t0..t1`, sorted ascending (the gap detection needs them).
    pub times: Vec<f64>,
    /// Images with a value / without one ("no data").
    pub used: usize,
    pub missing: usize,
    pub max_total: u32,
}

impl Timeline {
    fn tf(&self, v: f64) -> f64 {
        if self.x.is_log() {
            v.ln()
        } else {
            v
        }
    }

    /// The bin that holds the value `v` (the nearest edge bin when `v` is outside the extent).
    pub fn bin_of(&self, v: f64) -> usize {
        locate(&self.edges, self.tf(v))
    }

    /// Bin coordinate (bin index + fraction inside that bin, 0..=bins) of the transformed-space value `t`.
    pub fn position_of(&self, t: f64) -> f64 {
        if self.bins.is_empty() || self.edges.len() < 2 {
            return 0.0;
        }
        let i = locate(&self.edges, t);
        let (a, b) = (self.edges[i], self.edges[i + 1]);
        i as f64 + ((t - a) / (b - a)).clamp(0.0, 1.0)
    }

    /// Inverse of `position_of`: the transformed-space value at bin coordinate `p`.
    pub fn value_at(&self, p: f64) -> f64 {
        if self.bins.is_empty() || self.edges.len() < 2 {
            return self.t0;
        }
        let n = self.edges.len() - 1;
        let p = p.clamp(0.0, n as f64);
        let i = (p.floor() as usize).min(n - 1);
        self.edges[i] + (self.edges[i + 1] - self.edges[i]) * (p - i as f64)
    }
}

/// Index of the bin of `t` among bins bounded by the increasing `edges` (clamped to the first/last bin).
fn locate(edges: &[f64], t: f64) -> usize {
    let n = edges.len().saturating_sub(1);
    if n == 0 {
        return 0;
    }
    edges.partition_point(|e| *e <= t).saturating_sub(1).min(n - 1)
}

/// Pick a stable time or numeric bin step for the available plot width.
pub fn adaptive_bin_count(items: &[(ImageId, &CaptureInfo)], x: XAxis, width_px: f64) -> usize {
    let target = (width_px / 3.0).floor().clamp(1.0, 600.0);
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for (_, cap) in items {
        if let Some(value) = x.value(cap) {
            let value = if x.is_log() { value.ln() } else { value };
            lo = lo.min(value);
            hi = hi.max(value);
        }
    }
    let span = hi - lo;
    if !span.is_finite() || span <= 1e-9 {
        return target as usize;
    }
    let raw = span / target;
    let step = bin_step(x, raw);
    (span / step).ceil().clamp(1.0, target) as usize
}

/// Bins `items` over the axis `x`, split by `z`, into `n_bins` equal bins (equal in log space for log axes).
pub fn bins(items: &[(ImageId, &CaptureInfo)], x: XAxis, z: ZAxis, n_bins: usize) -> Timeline {
    bins_in_view(items, x, z, n_bins, None)
}

/// Visible range is in transformed axis units (logarithms for log axes).
pub fn bins_in_view(items: &[(ImageId, &CaptureInfo)], x: XAxis, z: ZAxis, n_bins: usize, view: Option<(f64, f64)>) -> Timeline {
    bins_with_step(items, x, z, n_bins, view, None)
}

/// Margin added before the first and after the last value (fraction of the data span) ...
const EXTENT_MARGIN: f64 = 0.02;
/// ... but at least this fraction of a bin step.
const MIN_MARGIN_STEPS: f64 = 0.05;
/// Most bins any chart ever has, whatever the data, the step or the pixel width say (#142).
pub const MAX_BINS: usize = 5000;

/// The bin count actually used for a requested `n_bins`: at least 1, at most [`MAX_BINS`].
pub fn clamp_bins(n_bins: usize) -> usize {
    n_bins.clamp(1, MAX_BINS)
}

/// A bin step that cannot make more than [`MAX_BINS`] bins over `span`: a non-finite or non-positive
/// `step` (or one smaller than `span / MAX_BINS`) is replaced by that smallest allowed step.
pub fn bounded_step(step: f64, span: f64) -> f64 {
    let least = (span / MAX_BINS as f64).max(f64::MIN_POSITIVE);
    if step.is_finite() && step >= least { step } else { least }
}

/// Narrowest bar the Auto bin size draws, in pixels (#154): Auto picks the FINEST nice step whose bars are at least
/// this wide at the current zoom and plot width.
pub const MIN_BAR_PX: f64 = 3.0;

/// The Auto bin step (transformed axis units) for the visible `range` on a plot `width_px` wide: the finest step of
/// the axis' ladder (`bin_step`) whose bar is at least `min_px` wide. With gap compression (`threshold_s`,
/// time axis only) the hidden gaps (consecutive `times`, sorted, longer than the threshold) do not count: the shown
/// time shares the plot minus the gap bands, so a few shoots months apart still get fine bars. `None` for an empty
/// or degenerate range (the caller falls back to a bin count).
pub fn auto_step(x: XAxis, times: &[f64], range: (f64, f64), threshold_s: Option<f64>, width_px: f64, min_px: f64) -> Option<f64> {
    let (lo, hi) = range;
    let full = hi - lo;
    if !full.is_finite() || full <= 1e-9 || !width_px.is_finite() || width_px <= 0.0 || !min_px.is_finite() || min_px <= 0.0 {
        return None;
    }
    let mut shown = full;
    let mut gaps = 0usize;
    if let (Some(threshold), XAxis::Time) = (threshold_s.filter(|t| t.is_finite() && *t > 0.0), x) {
        for pair in times.windows(2) {
            let (a, b) = (pair[0].max(lo), pair[1].min(hi));
            if b - a > threshold {
                shown -= b - a;
                gaps += 1;
            }
        }
    }
    let shown = shown.max(full / MAX_BINS as f64);
    let width = (width_px - gaps as f64 * GAP_PX).max(width_px * (1.0 - GAP_MAX_SHARE)).max(1.0);
    // Never more than MAX_BINS bins; snapped (up) to the ladder again, so the step stays a nice one.
    Some(bin_step(x, bounded_step(bin_step(x, shown * min_px / width), full)))
}

pub fn bins_with_step(items: &[(ImageId, &CaptureInfo)], x: XAxis, z: ZAxis, n_bins: usize, view: Option<(f64, f64)>, fixed: Option<f64>) -> Timeline {
    bins_z(items, &[], x, z, n_bins, view, fixed)
}

/// Like `bins_with_step`; `zs[i]` describes `items[i]` for the breakdown (missing entries: capture data only).
pub fn bins_z(items: &[(ImageId, &CaptureInfo)], zs: &[ZSource], x: XAxis, z: ZAxis, n_bins: usize, view: Option<(f64, f64)>, fixed: Option<f64>) -> Timeline {
    let n = clamp_bins(n_bins);
    let log = x.is_log();
    let mut pts: Vec<(ImageId, f64, String)> = Vec::new();
    let mut missing = 0;
    for (i, (id, cap)) in items.iter().enumerate() {
        match x.value(cap) {
            Some(v) => pts.push((*id, v, zs.get(i).map_or_else(|| z.key(&ZSource::from_cap(cap)), |s| z.key(s)))),
            None => missing += 1,
        }
    }
    let mut tl = Timeline { x, z, bins: Vec::new(), z_keys: Vec::new(), z_totals: Vec::new(), ticks: Vec::new(), t0: 0.0, t1: 1.0, edges: Vec::new(), times: Vec::new(), used: pts.len(), missing, max_total: 0 };
    if pts.is_empty() {
        return tl;
    }
    let (mut t0, mut t1) = (f64::MAX, f64::MIN);
    for (_, v, _) in &pts {
        let t = tl.tf(*v);
        t0 = t0.min(t);
        t1 = t1.max(t);
    }
    let degenerate = t1 - t0 < 1e-9;
    if degenerate {
        let pad = if x == XAxis::Time {
            1800.0
        } else if log {
            0.1
        } else {
            (t0.abs() * 0.05).max(0.5)
        };
        t0 -= pad;
        t1 += pad;
    }
    let view = view.filter(|(lo, hi)| lo.is_finite() && hi.is_finite() && hi > lo);
    if let Some((lo, hi)) = view {
        t0 = lo;
        t1 = hi;
    }
    // The bin step is a nice value; the bin GRID stays on multiples of it (so a bin means e.g. "Sept 19"), but the
    // axis itself is NOT snapped out to whole steps: it is the data extent plus a small margin (or the view), and
    // the first and last bin are clipped to it. All bins are half-open, so selection and hit-testing agree.
    let raw = (t1 - t0) / n as f64;
    let step = fixed.map(|s| bin_step(x, s.max((t1 - t0) / 4998.0))).unwrap_or_else(|| bin_step(x, raw));
    // Whatever the data and the view say, the grid never has more than MAX_BINS bins.
    let step = bounded_step(step, t1 - t0);
    if view.is_none() && !degenerate {
        let margin = ((t1 - t0) * EXTENT_MARGIN).max(step * MIN_MARGIN_STEPS);
        t0 -= margin;
        t1 += margin;
    }
    let mut edges = vec![t0];
    let eps = step * 1e-9;
    let mut k = (t0 / step).floor() as i64 + 1;
    while (k as f64) * step < t1 - eps && edges.len() <= MAX_BINS {
        let g = k as f64 * step;
        if g > t0 + eps {
            edges.push(g);
        }
        k += 1;
    }
    edges.push(t1);
    let n = edges.len() - 1;
    tl.t0 = t0;
    tl.t1 = t1;

    // Breakdown keys: the most frequent ones, the rest merged.
    let (keys, other) = legend_keys(z, pts.iter().map(|(_, _, k)| k.as_str()));
    let index: HashMap<String, usize> = keys.iter().enumerate().map(|(i, k)| (k.clone(), i)).collect();

    let inv = |t: f64| if log { t.exp() } else { t };
    let mut out: Vec<Bin> = (0..n)
        .map(|i| Bin { lo: inv(edges[i]), hi: inv(edges[i + 1]), counts: vec![0; keys.len()], total: 0, first: None })
        .collect();
    let mut first_v: Vec<f64> = vec![f64::MAX; n];
    let mut z_totals = vec![0u32; keys.len()];
    for (id, v, k) in &pts {
        if tl.tf(*v) < t0 || tl.tf(*v) >= t1 { continue; }
        let b = locate(&edges, tl.tf(*v));
        let zi = index.get(k).copied().or(other).unwrap_or(0);
        out[b].counts[zi] += 1;
        out[b].total += 1;
        z_totals[zi] += 1;
        if *v < first_v[b] || (*v == first_v[b] && out[b].first.is_some_and(|f| id.0 < f.0)) {
            first_v[b] = *v;
            out[b].first = Some(*id);
        }
    }
    let mut times: Vec<f64> = pts.iter().map(|(_, v, _)| tl.tf(*v)).filter(|t| *t >= t0 && *t < t1).collect();
    times.sort_by(f64::total_cmp);
    tl.times = times;
    tl.max_total = out.iter().map(|b| b.total).max().unwrap_or(0);
    tl.bins = out;
    tl.edges = edges;
    tl.z_keys = keys;
    tl.z_totals = z_totals;
    tl.ticks = ticks(&tl);
    tl
}

pub fn y_ticks(maximum: u32) -> Vec<u32> {
    let max = maximum.max(1);
    let step = nice_step(f64::from(max) / 3.0).ceil().max(1.0) as u32;
    let top = max.div_ceil(step) * step;
    (0..=top / step).map(|i| i * step).collect()
}

pub fn zoom_range(range: (f64, f64), anchor: f64, factor: f64) -> (f64, f64) {
    let span = (range.1 - range.0) * factor.clamp(0.1, 10.0);
    let span = span.clamp(0.001, 1e14);
    let anchor = anchor.clamp(0.0, 1.0);
    let center = range.0 + anchor * (range.1 - range.0);
    (center - anchor * span, center + (1.0 - anchor) * span)
}

/// Span factor for one wheel event, the same direction as the viewer and the node graph: scrolling up
/// (positive `delta`, Slint's wheel-up) zooms in (factor < 1), scrolling down zooms out.
pub fn wheel_zoom_factor(delta: f64) -> f64 {
    if delta > 0.0 { 0.8 } else if delta < 0.0 { 1.25 } else { 1.0 }
}

/// Keeps a zoomed / panned view inside the data extent: a view never shows empty time before the first or after
/// the last image. A view as wide as the extent (or wider) is no zoom at all (`None` = fit).
pub fn clamp_view(extent: (f64, f64), view: (f64, f64)) -> Option<(f64, f64)> {
    let (lo, hi) = extent;
    let full = hi - lo;
    let span = view.1 - view.0;
    if !full.is_finite() || !span.is_finite() || full <= 0.0 || span <= 0.0 || span >= full * 0.999 {
        return None;
    }
    let start = view.0.clamp(lo, hi - span);
    Some((start, start + span))
}

/// Clamp a navigator window to its extent, preserving its span for a pan.
pub fn navigator_range(extent: (f64, f64), range: (f64, f64), delta: f64, mode: i32, min_span: f64) -> (f64, f64) {
    let (lo, hi) = extent;
    let min_span = min_span.max(0.0).min(hi - lo);
    let span = (range.1 - range.0).clamp(min_span, hi - lo);
    let start = range.0.clamp(lo, hi - span);
    let range = (start, start + span);
    match mode {
        1 => ((range.0 + delta).clamp(lo, range.1 - min_span), range.1),
        2 => (range.0, (range.1 + delta).clamp(range.0 + min_span, hi)),
        _ => {
            let span = (range.1 - range.0).clamp(min_span, hi - lo);
            let start = (range.0 + delta).clamp(lo, hi - span);
            (start, start + span)
        }
    }
}

/// Mapping of bin coordinates (bin index + fraction inside the bin) to display coordinates (0..=1).
///
/// Every bin is as wide as its real duration (the first and last bin are clipped to the extent, so they can be
/// narrower than the others). With a threshold, every interval between two consecutive images (sorted
/// `tl.times`; the ends of the extent do not count) that is longer than the threshold is a gap. Only whole bins
/// that lie completely inside the interval are compressed (so the bars next to the gap stay intact); a gap shorter
/// than about two bins at the current bin step therefore is not drawn compressed at this zoom, it is after zooming
/// in or choosing a smaller bin. Every compressed run of bins is drawn exactly `GAP_PX` pixels wide whatever its
/// duration (at most half of the plot in total: then they shrink evenly); the data bins share the rest of the
/// width in proportion to their real duration.
#[derive(Clone, Debug)]
pub struct GapMap {
    edges: Vec<f64>,
    pub gaps: Vec<(usize, usize)>,
}

/// On-screen width of one compressed gap, in pixels.
pub const GAP_PX: f64 = 18.0;
/// All gaps together never take more than this share of the plot width.
const GAP_MAX_SHARE: f64 = 0.5;

impl GapMap {
    /// `threshold_s` None (or not finite / not positive) = true scale, no gaps. `plot_w_px` turns `GAP_PX` into a
    /// fraction of the width. Only the time axis has gaps.
    pub fn new(tl: &Timeline, threshold_s: Option<f64>, plot_w_px: f64) -> Self {
        let n = tl.bins.len().min(tl.edges.len().saturating_sub(1));
        let dur: Vec<f64> = (0..n).map(|i| tl.edges[i + 1] - tl.edges[i]).collect();
        let mut gaps: Vec<(usize, usize)> = Vec::new();
        if let (Some(threshold), true) = (threshold_s.filter(|t| t.is_finite() && *t > 0.0), tl.x == XAxis::Time && n > 0) {
            let edges = &tl.edges[..=n];
            for pair in tl.times.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                if b - a <= threshold { continue; }
                // First bin that starts after `a`, last bin that ends at or before `b` (exclusive end index `m`).
                let start = edges.partition_point(|e| *e <= a);
                let end = edges.partition_point(|e| *e <= b).saturating_sub(1);
                if end > start && start < n { gaps.push((start, end.min(n))); }
            }
        }
        let mut in_gap = vec![false; n];
        for &(a, b) in &gaps { for flag in &mut in_gap[a..b] { *flag = true; } }
        let k = gaps.len() as f64;
        let each = if gaps.is_empty() { 0.0 } else { (GAP_PX / plot_w_px.max(1.0)).min(GAP_MAX_SHARE / k) };
        let data_total: f64 = dur.iter().zip(&in_gap).filter(|(_, g)| !**g).map(|(d, _)| *d).sum();
        let mut widths: Vec<f64> = dur.iter().zip(&in_gap).map(|(d, g)| if *g || data_total <= 0.0 { 0.0 } else { d / data_total * (1.0 - k * each) }).collect();
        for &(a, b) in &gaps {
            let real: f64 = dur[a..b].iter().sum();
            for (w, d) in widths[a..b].iter_mut().zip(&dur[a..b]) { *w = d / real * each; }
        }
        let mut edges = vec![0.0];
        for width in widths { edges.push(edges.last().copied().unwrap_or(0.0) + width); }
        let total = edges.last().copied().unwrap_or(0.0);
        if total > 0.0 {
            for edge in &mut edges { *edge /= total; }
        }
        Self { edges, gaps }
    }

    pub fn x(&self, bin_position: f64) -> f64 {
        let n = self.edges.len() - 1;
        if n == 0 { return 0.0; }
        let p = bin_position.clamp(0.0, n as f64);
        let i = (p.floor() as usize).min(n - 1);
        self.edges[i] + (self.edges[i + 1] - self.edges[i]) * (p - i as f64)
    }

    pub fn position(&self, x: f64) -> f64 {
        let n = self.edges.len() - 1;
        if n == 0 { return 0.0; }
        let x = x.clamp(0.0, 1.0);
        let i = self.edges.partition_point(|edge| *edge <= x).saturating_sub(1).min(n - 1);
        let width = self.edges[i + 1] - self.edges[i];
        if width <= 0.0 { return i as f64; }
        i as f64 + (x - self.edges[i]) / width
    }
}

/// Map labelled ticks through the same compressed coordinates as the bars.
pub fn mapped_ticks(tl: &Timeline, map: &GapMap) -> Vec<Tick> {
    let mut previous_day = None;
    tl.ticks.iter().filter_map(|tick| {
        let t = tl.t0 + f64::from(tick.frac) * (tl.t1 - tl.t0);
        let position = tl.position_of(t);
        if map.gaps.iter().any(|&(a, b)| position > a as f64 + 1e-5 && position < b as f64 - 1e-5) {
            return None;
        }
        let mut label = tick.label.clone();
        if tl.x == XAxis::Time {
            let day = (t as i64).div_euclid(86400);
            if previous_day.is_some_and(|previous| previous != day) {
                let (_, month, date, _, _) = civil(t as i64);
                label = format!("{month:02}-{date:02} {label}");
            }
            previous_day = Some(day);
        }
        Some(Tick { frac: map.x(position) as f32, label })
    }).collect()
}

/// Compact duration for the gap indicator: the two largest units at most, zero second units dropped
/// ("3 d 4 h", "10 h", "45 min", "30 s").
pub fn gap_duration(seconds: f64) -> String {
    let seconds = seconds.max(0.0).round() as u64;
    let pair = |big: u64, big_unit: &str, rest: u64, small_unit: &str| if rest == 0 { format!("{big} {big_unit}") } else { format!("{big} {big_unit} {rest} {small_unit}") };
    if seconds >= 86400 { pair(seconds / 86400, "d", seconds % 86400 / 3600, "h") }
    else if seconds >= 3600 { pair(seconds / 3600, "h", seconds % 3600 / 60, "min") }
    else if seconds >= 60 { format!("{} min", seconds / 60) }
    else { format!("{seconds} s") }
}

/// The shortest form of `gap_duration` (only the largest unit), for a gap label that does not fit.
pub fn gap_duration_short(seconds: f64) -> String {
    let long = gap_duration(seconds);
    let mut parts = long.split(' ');
    match (parts.next(), parts.next()) {
        (Some(n), Some(unit)) => format!("{n} {unit}"),
        _ => long,
    }
}

/// Smallest and largest gap threshold in seconds (1 s .. 7 d).
pub const THRESHOLD_MIN: f64 = 1.0;
pub const THRESHOLD_MAX: f64 = 7.0 * 86400.0;
/// Default gap threshold (1 h).
pub const THRESHOLD_DEFAULT: f64 = 3600.0;
/// The values the drag / wheel on the threshold box steps through (seconds).
pub const THRESHOLD_LADDER: [f64; 21] = [
    1.0, 2.0, 5.0, 10.0, 15.0, 30.0,
    60.0, 120.0, 300.0, 600.0, 900.0, 1800.0,
    3600.0, 7200.0, 10800.0, 21600.0, 43200.0,
    86400.0, 172_800.0, 259_200.0, 604_800.0,
];

/// The ladder value `steps` rungs above (negative: below) `current`. A value between two rungs first moves to the
/// next rung in that direction. Clamped to the ladder (1 s .. 7 d).
pub fn step_threshold(current: f64, steps: i32) -> f64 {
    let current = if current.is_finite() { current } else { THRESHOLD_DEFAULT };
    let last = THRESHOLD_LADDER.len() as i32 - 1;
    let index = {
        // The rung at or below `current` (-1 when below the first); between two rungs a step down lands on that rung.
        let below = THRESHOLD_LADDER.iter().rposition(|r| *r <= current * (1.0 + 1e-9)).map_or(-1, |i| i as i32);
        let exact = below >= 0 && (THRESHOLD_LADDER[below as usize] - current).abs() <= current * 1e-9;
        if steps < 0 && !exact { below + steps + 1 } else { below + steps }
    };
    THRESHOLD_LADDER[index.clamp(0, last) as usize]
}

/// Parses "30s", "30 s", "5m", "2h", "1h30m", "1.5h", "2d", "90" (plain number = seconds), case-insensitive, spaces
/// allowed. The result is clamped to 1 s .. 7 d; `None` for anything else (empty, negative, unknown unit, ...).
pub fn parse_duration(text: &str) -> Option<f64> {
    let s: String = text.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    if s.is_empty() { return None; }
    let mut total = 0.0;
    let mut rest = s.as_str();
    let mut parts = 0;
    while !rest.is_empty() {
        let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ',')).unwrap_or(rest.len());
        let number: f64 = rest[..end].replace(',', ".").parse().ok()?;
        rest = &rest[end..];
        let unit = rest.find(|c: char| c.is_ascii_digit() || c == '.' || c == ',').unwrap_or(rest.len());
        let factor = match &rest[..unit] {
            "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
            "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
            "d" | "day" | "days" => 86400.0,
            "" if parts == 0 && rest.is_empty() => 1.0,
            _ => return None,
        };
        rest = &rest[unit..];
        if !number.is_finite() { return None; }
        total += number * factor;
        parts += 1;
    }
    (total > 0.0).then(|| total.clamp(THRESHOLD_MIN, THRESHOLD_MAX))
}

/// Text of a threshold in the box: "1 s", "45 s", "5 m", "1 h 30 m", "24 h", "2 d 3 h". Round trips through
/// `parse_duration` for whole seconds.
pub fn fmt_threshold(seconds: f64) -> String {
    let total = seconds.clamp(THRESHOLD_MIN, THRESHOLD_MAX).round() as u64;
    // Days only from 2 d on, so a day reads "24 h".
    let (d, rest) = if total >= 2 * 86400 { (total / 86400, total % 86400) } else { (0, total) };
    let (h, m, s) = (rest / 3600, rest % 3600 / 60, rest % 60);
    [(d, "d"), (h, "h"), (m, "m"), (s, "s")].iter().filter(|(n, _)| *n > 0).map(|(n, u)| format!("{n} {u}")).collect::<Vec<_>>().join(" ")
}

/// The images whose value falls into bins `a..=b` of `tl` (same order as `items`).
pub fn ids_in_bins(items: &[(ImageId, &CaptureInfo)], tl: &Timeline, a: usize, b: usize) -> Vec<ImageId> {
    let (a, b) = (a.min(b), a.max(b));
    items
        .iter()
        .filter_map(|(id, cap)| {
            let v = tl.x.value(cap)?;
            if tl.tf(v) < tl.t0 || tl.tf(v) >= tl.t1 { return None; }
            let bin = tl.bin_of(v);
            (a..=b).contains(&bin).then_some(*id)
        })
        .collect()
}

/// Text of the data range of bins `a..=b` (value axes rounded to their display values, "ISO 160 – 400").
pub fn range_label(tl: &Timeline, a: usize, b: usize) -> String {
    let (a, b) = (a.min(b), a.max(b));
    match (tl.bins.get(a), tl.bins.get(b)) {
        (Some(first), Some(last)) if tl.x == XAxis::Time => format!("{} – {}", tl.x.fmt(first.lo), tl.x.fmt(last.hi)),
        (Some(first), Some(last)) => tl.x.fmt_range(first.lo, last.hi),
        _ => String::new(),
    }
}

/// The breakdown key (index into `tl.z_keys`) under a point `frac` (0 = top, 1 = bottom of the plot) in Lanes,
/// for `kz` lanes. Key 0 is the BOTTOM lane, as drawn by `cells` (lane index from the top = `kz - 1 - key`).
/// The plot's TouchArea in ui/timeline.slint computes the same expression (`plot-ta.lane-key`); keep them in step.
#[cfg_attr(not(test), allow(dead_code))]
pub fn lane_key(frac: f64, kz: usize) -> usize {
    if kz == 0 {
        return 0;
    }
    let frac = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
    let lane_from_top = ((frac * kz as f64).floor() as usize).min(kz - 1);
    kz - 1 - lane_from_top
}

/// Index into `tl.z_keys` of an image's breakdown key, by the same rule as `bins_z` (keys not shown on their own
/// go to the merged "Other" key).
fn key_index(tl: &Timeline, key: &str) -> usize {
    key_slot(&tl.z_keys, key)
}

/// Index into legend `keys` (from `legend_keys`) of an image's breakdown key: its own entry, else the merged
/// "Other", else 0.
fn key_slot(keys: &[String], key: &str) -> usize {
    if let Some(i) = keys.iter().position(|k| k == key) {
        return i;
    }
    let other = keys.len() > MAX_Z && keys.last().is_some_and(|k| k == "Other");
    if other { keys.len() - 1 } else { 0 }
}

/// The images of a Lanes box: their value falls into bins `bins.0..=bins.1` (same rule as `ids_in_bins`) and their
/// breakdown key is one of `tl.z_keys[keys.0..=keys.1]`, except the `hidden` (legend-off, not drawn) keys. `zs[i]`
/// describes `items[i]` (missing entries: capture data only, like `bins_z`). Same order as `items`.
pub fn ids_in_box(items: &[(ImageId, &CaptureInfo)], zs: &[ZSource], tl: &Timeline, bins: (usize, usize), keys: (usize, usize), hidden: &[String]) -> Vec<ImageId> {
    let (a, b) = (bins.0.min(bins.1), bins.0.max(bins.1));
    let (k_lo, k_hi) = (keys.0.min(keys.1), keys.0.max(keys.1));
    items
        .iter()
        .enumerate()
        .filter_map(|(i, (id, cap))| {
            let v = tl.x.value(cap)?;
            if tl.tf(v) < tl.t0 || tl.tf(v) >= tl.t1 { return None; }
            if !(a..=b).contains(&tl.bin_of(v)) { return None; }
            let key = zs.get(i).map_or_else(|| tl.z.key(&ZSource::from_cap(cap)), |s| tl.z.key(s));
            let k = key_index(tl, &key);
            let shown = tl.z_keys.get(k).is_some_and(|name| !hidden.contains(name));
            ((k_lo..=k_hi).contains(&k) && shown).then_some(*id)
        })
        .collect()
}

/// Text of a Lanes box: the data range of the bins, then the key range ("100 – 800"; one key: just that key).
pub fn box_label(tl: &Timeline, bins: (usize, usize), keys: (usize, usize)) -> String {
    let (k_lo, k_hi) = (keys.0.min(keys.1), keys.0.max(keys.1));
    let range = range_label(tl, bins.0, bins.1);
    match (tl.z_keys.get(k_lo), tl.z_keys.get(k_hi)) {
        (Some(lo), _) if k_lo == k_hi => format!("{range}, {lo}"),
        (Some(lo), Some(hi)) => format!("{range}, {lo} – {hi}"),
        _ => range,
    }
}

/// One rectangle of the chart, as fractions (0..=1) of the plot area.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Index into `Timeline::z_keys`.
    pub z: usize,
    pub bin: usize,
}

/// Rectangles of the chart in `style` (only bins with images).
pub fn cells(tl: &Timeline, style: Style) -> Vec<Cell> {
    let n = tl.bins.len();
    let kz = tl.z_keys.len();
    if n == 0 || kz == 0 {
        return Vec::new();
    }
    let (w, nf) = (1.0 / n as f32, n as f32);
    let mut out = Vec::new();
    match style {
        Style::Stacked => {
            let max = y_ticks(tl.max_total).last().copied().unwrap_or(1) as f32;
            for (i, b) in tl.bins.iter().enumerate() {
                let mut cum = 0u32;
                for (k, &c) in b.counts.iter().enumerate() {
                    if c == 0 {
                        continue;
                    }
                    cum += c;
                    out.push(Cell { x: i as f32 / nf, y: 1.0 - cum as f32 / max, w, h: c as f32 / max, z: k, bin: i });
                }
            }
        }
        Style::Lanes => {
            // One lane per key, all on the SAME scale (the largest count of any key in any bin): a lane
            // with fewer images must look smaller, not be stretched to full height (#114).
            let lane = 1.0 / kz as f32;
            let max = tl.bins.iter().flat_map(|b| b.counts.iter().copied()).max().unwrap_or(0).max(1) as f32;
            // Key 0 (the lowest value of a numeric breakdown, the most frequent otherwise) is the BOTTOM lane, like
            // the bottom segment of Stacked: values grow upwards (#114).
            for k in 0..kz {
                let bottom = (kz - k) as f32 * lane;
                for (i, b) in tl.bins.iter().enumerate() {
                    let c = b.counts[k];
                    if c == 0 {
                        continue;
                    }
                    let h = c as f32 / max * lane;
                    out.push(Cell { x: i as f32 / nf, y: bottom - h, w, h, z: k, bin: i });
                }
            }
        }
    }
    out
}

/// Legend keys of a breakdown: the [`MAX_Z`] most frequent of `keys` (one entry per image; a numeric breakdown
/// ordered by value), then "Other" when there are more (with its index).
fn legend_keys<'a>(z: ZAxis, keys: impl Iterator<Item = &'a str>) -> (Vec<String>, Option<usize>) {
    let mut freq: HashMap<&'a str, u32> = HashMap::new();
    for k in keys {
        *freq.entry(k).or_default() += 1;
    }
    let mut sorted: Vec<(&str, u32)> = freq.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let mut out: Vec<String> = sorted.iter().take(MAX_Z).map(|(k, _)| (*k).to_owned()).collect();
    z.order_keys(&mut out);
    let other = (sorted.len() > MAX_Z).then(|| {
        out.push("Other".to_owned());
        out.len() - 1
    });
    (out, other)
}

// ---------------------------------------------------------------------------------------------- scatter

/// Most bubbles a Scatter chart has (#154): the grid gets coarser until the groups fit.
pub const MAX_BUBBLES: usize = 2000;
/// Finest grid cell of the Scatter style, in pixels on both axes (doubled while there are too many bubbles).
pub const SCATTER_CELL_PX: f64 = 6.0;
/// Radius of the smallest bubble (one image), in pixels.
pub const BUBBLE_MIN_PX: f64 = 2.5;

fn tf_axis(x: XAxis, v: f64) -> f64 {
    if x.is_log() { v.ln() } else { v }
}

fn inv_axis(x: XAxis, t: f64) -> f64 {
    if x.is_log() { t.exp() } else { t }
}

/// One axis of the Scatter style: range and grid step in the transformed space (ln for log axes), ticks.
#[derive(Clone, Debug, PartialEq)]
pub struct ScatterAxis {
    pub axis: XAxis,
    pub t0: f64,
    pub t1: f64,
    pub step: f64,
    pub ticks: Vec<Tick>,
}

impl ScatterAxis {
    /// Position (0..=1) of the transformed value `t`.
    pub fn frac(&self, t: f64) -> f64 {
        (t - self.t0) / (self.t1 - self.t0)
    }

    /// Transformed value at position `f` (0..=1).
    pub fn at(&self, f: f64) -> f64 {
        self.t0 + f * (self.t1 - self.t0)
    }

    /// Grid cell of the transformed value `t`.
    pub fn cell(&self, t: f64) -> i64 {
        (t / self.step).floor() as i64
    }

    /// "ISO 400 – 800" for a transformed range, rounded to the axis' display values (real ISO stops, shutter
    /// fractions, f-numbers, EV to 1 decimal); values that carry their unit ("f/4", "10.0 EV", times) without the
    /// axis name.
    pub fn range_text(&self, span: (f64, f64)) -> String {
        self.axis.fmt_range(inv_axis(self.axis, span.0), inv_axis(self.axis, span.1))
    }
}

/// One bubble: the images of one grid cell (X cell `cx`, Y cell `cy`) with one breakdown key `z`.
#[derive(Clone, Debug, PartialEq)]
pub struct Bubble {
    /// Centre (0..=1 of the plot; `fy` 0 = bottom): the mean of the images' transformed values, through the same
    /// mapping (`ScatterAxis::frac`) as the axis ticks, so a bubble of value v sits on the grid line of v.
    pub fx: f64,
    pub fy: f64,
    pub count: u32,
    /// Index into `Scatter::z_keys`.
    pub z: usize,
    pub cx: i64,
    pub cy: i64,
    /// The smallest and largest transformed X and Y value of its images (labels name these, not the cell).
    pub xs: (f64, f64),
    pub ys: (f64, f64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scatter {
    pub x: ScatterAxis,
    pub y: ScatterAxis,
    pub z: ZAxis,
    pub z_keys: Vec<String>,
    /// Images per breakdown key (index as in `z_keys`).
    pub z_totals: Vec<u32>,
    /// Largest first (drawn first, so small bubbles stay on top).
    pub bubbles: Vec<Bubble>,
    /// Images drawn (both values, X inside the visible range).
    pub used: usize,
    /// Images without the X or the Y value.
    pub missing: usize,
    pub max_count: u32,
}

/// Grid resolution of a Scatter: the plot size in pixels (cells are automatic, #161: no bin choice).
#[derive(Clone, Copy, Debug)]
pub struct ScatterGrid {
    pub width_px: f64,
    pub height_px: f64,
}

/// Data extent of the transformed values `ts` plus the chart margin (a single value gets a range); `None` if empty.
fn axis_extent(x: XAxis, ts: impl Iterator<Item = f64>) -> Option<(f64, f64)> {
    let (mut t0, mut t1) = (f64::MAX, f64::MIN);
    for t in ts {
        t0 = t0.min(t);
        t1 = t1.max(t);
    }
    if t0 > t1 {
        return None;
    }
    if t1 - t0 < 1e-9 {
        let pad = if x == XAxis::Time {
            1800.0
        } else if x.is_log() {
            0.1
        } else {
            (t0.abs() * 0.05).max(0.5)
        };
        return Some((t0 - pad, t1 + pad));
    }
    let margin = (t1 - t0) * EXTENT_MARGIN;
    Some((t0 - margin, t1 + margin))
}

/// Most labelled ticks on a Scatter axis (#161: ONE rule for X and Y, so the same quantity gets the same tick
/// steps on both axes); fewer on an axis too short for them (at least [`SCATTER_TICK_MIN_PX`] apart).
pub const SCATTER_TICKS: usize = 6;
pub const SCATTER_TICK_MIN_PX: f64 = 18.0;

/// The ticks of a Scatter axis `x` over `t0..t1` (transformed) on an axis `len_px` long: every standard value of
/// the axis in range, thinned (every second one, counted from the TOP so the highest value keeps its label) until
/// they fit.
pub fn scatter_ticks(x: XAxis, t0: f64, t1: f64, len_px: f64) -> Vec<Tick> {
    let fit = if len_px.is_finite() && len_px > 0.0 { (len_px / SCATTER_TICK_MIN_PX).floor() as usize } else { SCATTER_TICKS };
    let n = fit.clamp(2, SCATTER_TICKS);
    let mut v = axis_ticks_from(x, t0, t1, raw_tick_values(x, inv_axis(x, t0), inv_axis(x, t1)));
    while v.len() > n {
        let last = v.len() - 1;
        v = v.into_iter().enumerate().filter(|(i, _)| (last - i).is_multiple_of(2)).map(|(_, t)| t).collect();
    }
    v
}

/// The Y range of a Scatter over the transformed values `ts`: the data extent plus a margin for the bubbles,
/// widened at each end to the next standard tick value beyond the data when that is at most a quarter of the span
/// away, so the outermost labels enclose the data (#161: ISO 16000 above a top label of 12800 read as an axis
/// ending below the data).
fn scatter_y_range(y: XAxis, ts: impl Iterator<Item = f64>) -> Option<(f64, f64)> {
    let (mut dmin, mut dmax) = (f64::MAX, f64::MIN);
    for t in ts {
        dmin = dmin.min(t);
        dmax = dmax.max(t);
    }
    if dmin > dmax {
        return None;
    }
    if dmax - dmin < 1e-9 {
        return axis_extent(y, [dmin].into_iter());
    }
    let span = dmax - dmin;
    let (mut lo, mut hi) = (dmin - span * 0.07, dmax + span * 0.07);
    if y != XAxis::Time {
        let near: Vec<f64> = raw_tick_values(y, inv_axis(y, dmin - span), inv_axis(y, dmax + span)).into_iter().map(|v| tf_axis(y, v)).collect();
        if let Some(t) = near.iter().copied().filter(|t| *t <= dmin + 1e-12 && dmin - *t <= span * 0.25).reduce(f64::max) {
            lo = lo.min(t);
        }
        if let Some(t) = near.iter().copied().filter(|t| *t >= dmax - 1e-12 && *t - dmax <= span * 0.25).reduce(f64::min) {
            hi = hi.max(t);
        }
    }
    Some((lo, hi))
}

/// The Scatter (bubble) chart of `items`: X = `axes.0` over `x_range` (transformed space; the view's zoom),
/// Y = `axes.1` over its data range (`scatter_y_range`), bubbles = images grouped by (X cell, Y cell, breakdown
/// key). The grid is the finest nice step whose cells are [`SCATTER_CELL_PX`] wide and doubles until there are at
/// most [`MAX_BUBBLES`] bubbles. `zs[i]` describes `items[i]` for the breakdown (missing entries: capture data only).
pub fn scatter(items: &[(ImageId, &CaptureInfo)], zs: &[ZSource], axes: (XAxis, XAxis), z: ZAxis, x_range: (f64, f64), grid: ScatterGrid) -> Scatter {
    let (x, y) = axes;
    let mut pts: Vec<(f64, f64, String)> = Vec::new();
    let mut missing = 0;
    for (i, (_, cap)) in items.iter().enumerate() {
        match (x.value(cap), y.value(cap)) {
            (Some(a), Some(b)) => pts.push((tf_axis(x, a), tf_axis(y, b), zs.get(i).map_or_else(|| z.key(&ZSource::from_cap(cap)), |s| z.key(s)))),
            _ => missing += 1,
        }
    }
    // Y over every image with both values, so zooming along X keeps the Y scale.
    let (y0, y1) = scatter_y_range(y, pts.iter().map(|p| p.1)).unwrap_or((0.0, 1.0));
    let (x0, x1) = if x_range.0.is_finite() && x_range.1.is_finite() && x_range.1 > x_range.0 {
        x_range
    } else {
        axis_extent(x, pts.iter().map(|p| p.0)).unwrap_or((0.0, 1.0))
    };
    pts.retain(|p| (x0..x1).contains(&p.0));
    let (z_keys, other) = legend_keys(z, pts.iter().map(|p| p.2.as_str()));
    let zi: Vec<usize> = pts.iter().map(|p| z_keys.iter().position(|k| *k == p.2).or(other).unwrap_or(0)).collect();
    let mut z_totals = vec![0u32; z_keys.len()];
    for &k in &zi {
        z_totals[k] += 1;
    }
    let mut cell_px = SCATTER_CELL_PX;
    loop {
        let sx = auto_step(x, &[], (x0, x1), None, grid.width_px, cell_px).unwrap_or((x1 - x0) / 10.0);
        let sy = auto_step(y, &[], (y0, y1), None, grid.height_px, cell_px).unwrap_or((y1 - y0) / 10.0);
        // Per (X cell, Y cell, key): count, sums, and the value ranges.
        type Group = (u32, f64, f64, (f64, f64), (f64, f64));
        let mut groups: HashMap<(i64, i64, usize), Group> = HashMap::new();
        let (gx, gy) = (ScatterAxis { axis: x, t0: x0, t1: x1, step: sx, ticks: Vec::new() }, ScatterAxis { axis: y, t0: y0, t1: y1, step: sy, ticks: Vec::new() });
        for (p, &k) in pts.iter().zip(&zi) {
            let g = groups.entry((gx.cell(p.0), gy.cell(p.1), k)).or_insert((0, 0.0, 0.0, (p.0, p.0), (p.1, p.1)));
            g.0 += 1;
            g.1 += p.0;
            g.2 += p.1;
            g.3 = (g.3 .0.min(p.0), g.3 .1.max(p.0));
            g.4 = (g.4 .0.min(p.1), g.4 .1.max(p.1));
        }
        if groups.len() > MAX_BUBBLES && cell_px < 1e6 {
            cell_px *= 2.0;
            continue;
        }
        let xa = ScatterAxis { ticks: scatter_ticks(x, x0, x1, grid.width_px), ..gx };
        let ya = ScatterAxis { ticks: scatter_ticks(y, y0, y1, grid.height_px), ..gy };
        let mut bubbles: Vec<Bubble> = groups
            .into_iter()
            .map(|((cx, cy, k), (n, sum_x, sum_y, xs, ys))| Bubble {
                fx: xa.frac(sum_x / f64::from(n)).clamp(0.0, 1.0),
                fy: ya.frac(sum_y / f64::from(n)).clamp(0.0, 1.0),
                count: n,
                z: k,
                cx,
                cy,
                xs,
                ys,
            })
            .collect();
        bubbles.sort_by(|a, b| b.count.cmp(&a.count).then(a.cx.cmp(&b.cx)).then(a.cy.cmp(&b.cy)).then(a.z.cmp(&b.z)));
        let max_count = bubbles.first().map_or(0, |b| b.count);
        return Scatter { x: xa, y: ya, z, z_keys, z_totals, bubbles, used: pts.len(), missing, max_count };
    }
}

/// Narrowest bar of the Scatter view's Images histogram (#161: automatic bins, no bin picker).
pub const HIST_BAR_PX: f64 = 6.0;

/// The bin step of the Images histogram over the transformed `range` on a plot `width_px` wide: the finest nice
/// step of the axis whose bars are at least [`HIST_BAR_PX`] wide. `None` for an empty range.
pub fn histogram_step(x: XAxis, range: (f64, f64), width_px: f64) -> Option<f64> {
    auto_step(x, &[], range, None, width_px, HIST_BAR_PX)
}

/// The text of the Stats panel's filter chip: the view, the image count and the ranges
/// ("Scatter: 12 images · X: ISO 200 · Y: 1/250 – 1/60").
pub fn filter_chip(view: &str, n: usize, ranges: &str) -> String {
    format!("{view}: {n} image{} · {ranges}", if n == 1 { "" } else { "s" })
}

/// Radius in pixels of a bubble of `count` images when the largest has `max_count`: the AREA grows with the count
/// (radius ~ sqrt), from [`BUBBLE_MIN_PX`] (one image) to `max_px`.
pub fn bubble_radius(count: u32, max_count: u32, max_px: f64) -> f64 {
    let max_px = max_px.max(BUBBLE_MIN_PX);
    if max_count <= 1 || count <= 1 {
        return if max_count <= 1 { BUBBLE_MIN_PX.max(max_px * 0.35) } else { BUBBLE_MIN_PX };
    }
    let share = (f64::from(count.min(max_count) - 1) / f64::from(max_count - 1)).sqrt();
    BUBBLE_MIN_PX + (max_px - BUBBLE_MIN_PX) * share
}

/// Largest bubble radius on a plot `height_px` high.
pub fn bubble_max_px(height_px: f64) -> f64 {
    (height_px / 7.0).clamp(5.0, 18.0)
}

/// The bubble under `point` (pixels in a plot of `size`, y from the TOP): the topmost (drawn last) whose disc,
/// plus 2 px, holds the point. Index into `bubbles`.
pub fn bubble_at(bubbles: &[Bubble], max_count: u32, point: (f64, f64), size: (f64, f64)) -> Option<usize> {
    let max_px = bubble_max_px(size.1);
    bubbles.iter().enumerate().rev().find_map(|(i, b)| {
        let (cx, cy) = (b.fx * size.0, (1.0 - b.fy) * size.1);
        let r = bubble_radius(b.count, max_count, max_px) + 2.0;
        ((point.0 - cx).powi(2) + (point.1 - cy).powi(2) <= r * r).then_some(i)
    })
}

/// Hover text of a bubble: count, the X and Y range of its images and the breakdown key.
pub fn bubble_text(sc: &Scatter, b: &Bubble) -> String {
    format!("{} image{} · {}", b.count, if b.count == 1 { "" } else { "s" }, bubble_label(sc, b))
}

/// The labelled X and Y ranges of a selection (#161): "X: ISO 200 – 400 · Y: 1/250 – 1/60", each rounded to the
/// axis' display values (transformed spans).
pub fn xy_label(sc: &Scatter, xs: (f64, f64), ys: (f64, f64)) -> String {
    format!("X: {} · Y: {}", sc.x.range_text(xs), sc.y.range_text(ys))
}

/// The X and Y range of a bubble's images and its breakdown key ("X: ISO 400 · Y: 10.0 – 10.3 EV · Canon R5").
pub fn bubble_label(sc: &Scatter, b: &Bubble) -> String {
    let mut text = xy_label(sc, b.xs, b.ys);
    if let Some(k) = sc.z_keys.get(b.z).filter(|_| sc.z != ZAxis::None) {
        text.push_str(" · ");
        text.push_str(k);
    }
    text
}

/// The images inside the transformed box `xs` x `ys` (half-open ranges) of a Scatter, of breakdown key `key` (an
/// index into `sc.z_keys`; `None` = any shown key), except the `hidden` (legend-off) keys. Same order as `items`.
pub fn ids_in_scatter(items: &[(ImageId, &CaptureInfo)], zs: &[ZSource], sc: &Scatter, xs: (f64, f64), ys: (f64, f64), key: Option<usize>, hidden: &[String]) -> Vec<ImageId> {
    let (xa, xb) = (xs.0.min(xs.1).max(sc.x.t0), xs.0.max(xs.1).min(sc.x.t1));
    let (ya, yb) = (ys.0.min(ys.1), ys.0.max(ys.1));
    items
        .iter()
        .enumerate()
        .filter_map(|(i, (id, cap))| {
            let tx = tf_axis(sc.x.axis, sc.x.axis.value(cap)?);
            let ty = tf_axis(sc.y.axis, sc.y.axis.value(cap)?);
            if !(xa..xb).contains(&tx) || !(ya..yb).contains(&ty) {
                return None;
            }
            let name = zs.get(i).map_or_else(|| sc.z.key(&ZSource::from_cap(cap)), |s| sc.z.key(s));
            let k = key_slot(&sc.z_keys, &name);
            let shown = sc.z_keys.get(k).is_some_and(|n| !hidden.contains(n));
            (shown && key.is_none_or(|want| want == k)).then_some(*id)
        })
        .collect()
}

/// The images of a bubble: same grid cell (computed exactly like `scatter` groups them) and the same key.
pub fn ids_in_bubble(items: &[(ImageId, &CaptureInfo)], zs: &[ZSource], sc: &Scatter, b: &Bubble) -> Vec<ImageId> {
    items
        .iter()
        .enumerate()
        .filter_map(|(i, (id, cap))| {
            let tx = tf_axis(sc.x.axis, sc.x.axis.value(cap)?);
            let ty = tf_axis(sc.y.axis, sc.y.axis.value(cap)?);
            if !(sc.x.t0..sc.x.t1).contains(&tx) || sc.x.cell(tx) != b.cx || sc.y.cell(ty) != b.cy {
                return None;
            }
            let name = zs.get(i).map_or_else(|| sc.z.key(&ZSource::from_cap(cap)), |s| sc.z.key(s));
            (key_slot(&sc.z_keys, &name) == b.z).then_some(*id)
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------- ticks

fn ticks(tl: &Timeline) -> Vec<Tick> {
    axis_ticks(tl.x, tl.t0, tl.t1)
}

/// Ticks of axis `x` over the transformed range `t0..t1` (ln for log axes), `frac` 0..=1 along it.
fn axis_ticks(x: XAxis, t0: f64, t1: f64) -> Vec<Tick> {
    let log = x.is_log();
    let (lo, hi) = if log { (t0.exp(), t1.exp()) } else { (t0, t1) };
    axis_ticks_from(x, t0, t1, tick_values(x, lo, hi))
}

/// Ticks of axis `x` at the given `values` (axis units) over the transformed range `t0..t1`; none = both ends.
fn axis_ticks_from(x: XAxis, t0: f64, t1: f64, values: Vec<f64>) -> Vec<Tick> {
    let log = x.is_log();
    let inv = |t: f64| if log { t.exp() } else { t };
    let (lo, hi) = (inv(t0), inv(t1));
    let frac = |v: f64| ((tf_axis(x, v) - t0) / (t1 - t0)) as f32;
    let values = if values.is_empty() { vec![lo, hi] } else { values };
    values
        .into_iter()
        .map(|v| {
            let label = if x == XAxis::Time { time_label(v as i64, time_step(hi - lo)) } else { x.fmt(v) };
            Tick { frac: frac(v).clamp(0.0, 1.0), label }
        })
        .collect()
}

/// The tick values (axis units) of axis `x` between `lo` and `hi` (at most 8; possibly empty).
fn tick_values(x: XAxis, lo: f64, hi: f64) -> Vec<f64> {
    match x {
        XAxis::Iso | XAxis::Aperture | XAxis::Shutter | XAxis::Hue | XAxis::Persons => thin(raw_tick_values(x, lo, hi)),
        _ => raw_tick_values(x, lo, hi),
    }
}

/// Every standard tick value of axis `x` between `lo` and `hi`, not thinned (whole stops for ISO, aperture and
/// shutter, 60 degree steps for the hue, whole numbers for persons, nice linear steps otherwise).
fn raw_tick_values(x: XAxis, lo: f64, hi: f64) -> Vec<f64> {
    match x {
        XAxis::Time => time_ticks(lo, hi),
        XAxis::Iso => standard(&[25.0, 50.0, 100.0, 200.0, 400.0, 800.0, 1600.0, 3200.0, 6400.0, 12800.0, 25600.0, 51200.0, 102400.0], lo, hi),
        XAxis::Aperture => standard(&[0.7, 1.0, 1.4, 2.0, 2.8, 4.0, 5.6, 8.0, 11.0, 16.0, 22.0, 32.0, 45.0, 64.0], lo, hi),
        XAxis::Shutter => standard(
            &[
                1.0 / 8000.0, 1.0 / 4000.0, 1.0 / 2000.0, 1.0 / 1000.0, 1.0 / 500.0, 1.0 / 250.0, 1.0 / 125.0, 1.0 / 60.0, 1.0 / 30.0, 1.0 / 15.0, 1.0 / 8.0,
                1.0 / 4.0, 0.5, 1.0, 2.0, 4.0, 8.0, 15.0, 30.0, 60.0,
            ],
            lo,
            hi,
        ),
        XAxis::Hue => (0..=6).map(|k| f64::from(k) * 60.0).filter(|v| *v >= lo - 1e-9 && *v <= hi + 1e-9).collect(),
        XAxis::Persons => integer_ticks(lo, hi),
        _ => linear_ticks(lo, hi, 6),
    }
}

fn standard(list: &[f64], lo: f64, hi: f64) -> Vec<f64> {
    list.iter().copied().filter(|v| *v >= lo * 0.999 && *v <= hi * 1.001).collect()
}

/// At most 8 ticks: drops every second one until it fits.
fn thin(mut v: Vec<f64>) -> Vec<f64> {
    while v.len() > 8 {
        v = v.into_iter().step_by(2).collect();
    }
    v
}

/// Bin steps of the time axis (seconds), finest first: nice clock and calendar units, at most 3.5x apart (#154).
pub const TIME_LADDER: [f64; 25] = [
    1.0, 2.0, 5.0, 10.0, 15.0, 30.0,
    60.0, 120.0, 300.0, 600.0, 900.0, 1800.0,
    3600.0, 7200.0, 10800.0, 21600.0, 43200.0,
    86400.0, 172_800.0, 604_800.0, 1_209_600.0, 2_592_000.0, 7_776_000.0, 15_552_000.0, 31_536_000.0,
];

fn bin_step(x: XAxis, raw: f64) -> f64 {
    if x == XAxis::Time {
        TIME_LADDER.iter().copied().find(|step| *step >= raw * (1.0 - 1e-9)).unwrap_or_else(|| nice_step(raw))
    } else if x.is_integer() {
        nice_step(raw).max(1.0)
    } else if x == XAxis::Hue {
        // Divides 60, so the 60 degree ticks fall on bin edges.
        const HUE_STEPS: [f64; 6] = [1.0, 2.0, 5.0, 10.0, 15.0, 30.0];
        HUE_STEPS.iter().copied().find(|s| *s >= raw).unwrap_or(60.0)
    } else {
        nice_step(raw)
    }
}

/// Whole numbers in `lo..=hi` (at most 64).
fn integer_ticks(lo: f64, hi: f64) -> Vec<f64> {
    if !lo.is_finite() || !hi.is_finite() || hi < lo {
        return Vec::new();
    }
    ((lo.ceil() as i64)..=(hi.floor() as i64)).take(64).map(|k| k as f64).collect()
}

fn nice_step(raw: f64) -> f64 {
    let mag = 10f64.powf(raw.log10().floor());
    // A small tolerance, so a value that IS a nice step (0.2 = 2.0000000000000004 * 0.1) stays that step.
    let r = raw / mag * (1.0 - 1e-9);
    let m = if r <= 1.0 {
        1.0
    } else if r <= 2.0 {
        2.0
    } else if r <= 5.0 {
        5.0
    } else {
        10.0
    };
    m * mag
}

fn linear_ticks(lo: f64, hi: f64, target: usize) -> Vec<f64> {
    if hi.is_nan() || lo.is_nan() || hi <= lo {
        return Vec::new();
    }
    let step = nice_step((hi - lo) / target as f64);
    let (k0, k1) = ((lo / step).ceil() as i64, (hi / step).floor() as i64);
    (k0..=k1).take(64).map(|k| k as f64 * step).collect()
}

const TIME_STEPS: [f64; 16] = [1.0, 10.0, 60.0, 300.0, 900.0, 1800.0, 3600.0, 10800.0, 21600.0, 43200.0, 86400.0, 172800.0, 604800.0, 2592000.0, 7776000.0, 31536000.0];

fn time_step(span: f64) -> f64 {
    TIME_STEPS.iter().copied().find(|s| span / s <= 8.0).unwrap_or_else(|| nice_step(span / 6.0))
}

fn time_ticks(lo: f64, hi: f64) -> Vec<f64> {
    if hi.is_nan() || lo.is_nan() || hi <= lo {
        return Vec::new();
    }
    let step = time_step(hi - lo);
    let (k0, k1) = ((lo / step).ceil() as i64, (hi / step).floor() as i64);
    (k0..=k1).take(64).map(|k| k as f64 * step).collect()
}

fn time_label(secs: i64, step: f64) -> String {
    let (y, mo, d, h, mi) = civil(secs);
    if step < 60.0 {
        format!("{h:02}:{mi:02}:{:02}", secs.rem_euclid(60))
    } else if step < 86400.0 {
        if secs.rem_euclid(86400) == 0 {
            format!("{mo:02}-{d:02}")
        } else {
            format!("{h:02}:{mi:02}")
        }
    } else if step >= 31_536_000.0 {
        format!("{y}")
    } else if step >= 2_592_000.0 {
        format!("{y}-{mo:02}")
    } else {
        format!("{y}-{mo:02}-{d:02}")
    }
}

/// UTC calendar fields (year, month, day, hour, minute) of Unix seconds.
fn civil(secs: i64) -> (i64, u32, u32, u32, u32) {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, (rem / 3600) as u32, ((rem % 3600) / 60) as u32)
}

fn fmt_datetime(secs: i64) -> String {
    let (y, mo, d, h, mi) = civil(secs);
    format!("{y}-{mo:02}-{d:02} {h:02}:{mi:02}")
}

fn fmt_num(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(iso: f32, t: i64) -> CaptureInfo {
        CaptureInfo { iso: Some(iso), captured_unix_ms: Some(t * 1000), ..CaptureInfo::default() }
    }

    fn items(caps: &[CaptureInfo]) -> Vec<(ImageId, &CaptureInfo)> {
        caps.iter().enumerate().map(|(i, c)| (ImageId(i as u64 + 1), c)).collect()
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil(1_700_000_000), (2023, 11, 14, 22, 13));
        assert_eq!(civil(0), (1970, 1, 1, 0, 0));
        assert_eq!(fmt_datetime(1_700_000_000), "2023-11-14 22:13");
    }

    #[test]
    fn counts_sum_and_missing() {
        let mut caps: Vec<CaptureInfo> = (0..10).map(|i| cap(100.0, 1_700_000_000 + i * 600)).collect();
        caps.push(CaptureInfo::default());
        let tl = bins(&items(&caps), XAxis::Time, ZAxis::None, 5);
        assert!(!tl.bins.is_empty());
        assert_eq!(tl.used, 10);
        assert_eq!(tl.missing, 1);
        assert_eq!(tl.bins.iter().map(|b| b.total).sum::<u32>(), 10);
        assert_eq!(tl.bins[0].first, Some(ImageId(1)));
        assert!(tl.bins.iter().all(|b| b.counts[0] == b.total));
        assert!(!tl.ticks.is_empty());
    }

    #[test]
    fn count_ticks_are_nice_and_cover_maximum() {
        assert_eq!(y_ticks(1), vec![0, 1]);
        assert_eq!(y_ticks(11), vec![0, 5, 10, 15]);
        for n in 1..1000 { let t = y_ticks(n); assert!((2..=4).contains(&t.len())); assert!(*t.last().unwrap() >= n); }
    }

    #[test]
    fn navigator_clamps_pan_and_handles() {
        assert_eq!(navigator_range((0.0, 100.0), (20.0, 40.0), 100.0, 0, 5.0), (80.0, 100.0));
        assert_eq!(navigator_range((0.0, 100.0), (20.0, 40.0), 100.0, 1, 5.0), (35.0, 40.0));
        assert_eq!(navigator_range((0.0, 100.0), (20.0, 40.0), -100.0, 2, 5.0), (20.0, 25.0));
    }

    #[test]
    fn zoom_preserves_anchor() {
        let zoomed = zoom_range((10.0, 110.0), 0.25, 0.5);
        assert_eq!(zoomed, (22.5, 72.5));
        assert_eq!(zoomed.0 + 0.25 * (zoomed.1 - zoomed.0), 35.0);
    }

    #[test]
    fn wheel_up_zooms_in_and_down_zooms_out_like_the_viewer() {
        let range = (0.0, 100.0);
        let up = zoom_range(range, 0.5, wheel_zoom_factor(60.0));
        let down = zoom_range(range, 0.5, wheel_zoom_factor(-60.0));
        assert!(up.1 - up.0 < 100.0, "wheel up shows less time: {up:?}");
        assert!(down.1 - down.0 > 100.0, "wheel down shows more time: {down:?}");
        assert_eq!(wheel_zoom_factor(0.0), 1.0);
        // Same direction as the viewer's wheel_factor (> 1 = bigger picture on wheel up).
        assert!(crate::viewer::wheel_factor(60.0) > 1.0 && wheel_zoom_factor(60.0) < 1.0);
    }

    #[test]
    fn gap_map_round_trip_and_hit() {
        let caps = vec![cap(100.0, 1000), cap(100.0, 10000)];
        let tl = bins(&items(&caps), XAxis::Time, ZAxis::None, 100);
        let map = GapMap::new(&tl, Some(600.0), 800.0);
        assert!(!map.gaps.is_empty());
        for p in [0.0, 1.5, 20.25, tl.bins.len() as f64] {
            assert!((map.position(map.x(p)) - p).abs() < 1e-8);
        }
        let p = tl.bin_of(10000.0) as f64 + 0.5;
        assert_eq!(map.position(map.x(p)).floor() as usize, tl.bin_of(10000.0));
    }

    /// Two clusters with a long empty stretch between them.
    fn gap_timeline() -> Timeline {
        let caps = vec![cap(100.0, 1000), cap(100.0, 1100), cap(100.0, 90_000), cap(100.0, 90_100)];
        bins_with_step(&items(&caps), XAxis::Time, ZAxis::None, 100, None, Some(600.0))
    }

    /// Three clusters: a 6000 s gap and a 72 000 s gap between them.
    fn two_gap_timeline() -> Timeline {
        let caps = vec![cap(100.0, 1000), cap(100.0, 1100), cap(100.0, 7100), cap(100.0, 7200), cap(100.0, 79_200)];
        bins_with_step(&items(&caps), XAxis::Time, ZAxis::None, 100, None, Some(600.0))
    }

    #[test]
    fn no_threshold_is_the_true_time_scale() {
        let tl = gap_timeline();
        let map = GapMap::new(&tl, None, 800.0);
        assert!(map.gaps.is_empty());
        for t in [tl.t0, 1050.0, 40_000.0, 90_050.0, tl.t1] {
            let expected = (t - tl.t0) / (tl.t1 - tl.t0);
            assert!((map.x(tl.position_of(t)) - expected).abs() < 1e-9, "t={t}");
        }
    }

    #[test]
    fn gaps_only_where_the_interval_exceeds_the_threshold() {
        let tl = two_gap_timeline();
        // Intervals: 100 s, 6000 s, 100 s, 72 000 s.
        assert_eq!(GapMap::new(&tl, Some(100.0), 800.0).gaps.len(), 2);
        assert_eq!(GapMap::new(&tl, Some(3600.0), 800.0).gaps.len(), 2);
        assert_eq!(GapMap::new(&tl, Some(6000.0), 800.0).gaps.len(), 1);
        assert!(GapMap::new(&tl, Some(80_000.0), 800.0).gaps.is_empty());
        // No gap before the first or after the last image (the extent ends).
        let map = GapMap::new(&tl, Some(1.0), 800.0);
        for &(a, b) in &map.gaps {
            assert!(a > tl.bin_of(1000.0) && b <= tl.bin_of(79_200.0));
            assert!(tl.bins[a..b].iter().all(|bin| bin.total == 0));
        }
    }

    #[test]
    fn a_larger_threshold_gives_a_subset_of_the_gaps() {
        let tl = two_gap_timeline();
        let small = GapMap::new(&tl, Some(1000.0), 800.0).gaps;
        let large = GapMap::new(&tl, Some(10_000.0), 800.0).gaps;
        assert!(!large.is_empty() && large.len() < small.len());
        assert!(large.iter().all(|g| small.contains(g)));
    }

    #[test]
    fn every_gap_has_the_same_display_width() {
        let tl = two_gap_timeline();
        for width in [400.0, 800.0] {
            let map = GapMap::new(&tl, Some(1000.0), width);
            assert_eq!(map.gaps.len(), 2);
            let widths: Vec<f64> = map.gaps.iter().map(|&(a, b)| map.x(b as f64) - map.x(a as f64)).collect();
            assert!((widths[0] - widths[1]).abs() < 1e-9);
            assert!((widths[0] * width - GAP_PX).abs() < 1e-6, "{} px", widths[0] * width);
        }
        // Too many gaps for the plot: they shrink evenly and stay equal.
        let map = GapMap::new(&tl, Some(1000.0), 40.0);
        let widths: Vec<f64> = map.gaps.iter().map(|&(a, b)| map.x(b as f64) - map.x(a as f64)).collect();
        assert!((widths[0] - widths[1]).abs() < 1e-9);
        assert!(widths.iter().sum::<f64>() <= GAP_MAX_SHARE + 1e-9);
    }

    #[test]
    fn data_bins_share_the_rest_by_duration() {
        let tl = gap_timeline();
        let map = GapMap::new(&tl, Some(3600.0), 800.0);
        let &(a, b) = map.gaps.first().expect("gap");
        let data: Vec<usize> = (0..tl.bins.len()).filter(|i| *i < a || *i >= b).collect();
        let total: f64 = data.iter().map(|i| map.x((i + 1) as f64) - map.x(*i as f64)).sum();
        assert!((total + (map.x(b as f64) - map.x(a as f64)) - 1.0).abs() < 1e-9);
        let ratio = |i: usize| (map.x((i + 1) as f64) - map.x(i as f64)) / (tl.edges[i + 1] - tl.edges[i]);
        assert!((ratio(data[0]) - ratio(data[data.len() - 1])).abs() < 1e-12);
    }

    #[test]
    fn positions_round_trip_with_gaps_and_hits_agree() {
        let tl = gap_timeline();
        let map = GapMap::new(&tl, Some(3600.0), 800.0);
        let &(a, b) = map.gaps.first().unwrap();
        assert!(tl.bins[a..b].iter().all(|bin| bin.total == 0));
        for p in [0.0, 0.5, 3.25, tl.bin_of(50_000.0) as f64 + 0.5, tl.bins.len() as f64] {
            assert!((map.position(map.x(p)) - p).abs() < 1e-8, "p={p}");
        }
        let mid = (map.x(a as f64) + map.x(b as f64)) / 2.0;
        assert!((a..b).contains(&(map.position(mid).floor() as usize)));
        // A point right of the gap hits the bin with the later cluster.
        let x = map.x(tl.bin_of(90_050.0) as f64 + 0.5);
        assert_eq!(map.position(x).floor() as usize, tl.bin_of(90_050.0));
    }

    #[test]
    fn gap_shorter_than_two_bins_is_not_compressed() {
        // 100 s interval but 600 s bins: no whole bin fits inside it, only the long gap is compressed.
        let tl = gap_timeline();
        assert_eq!(GapMap::new(&tl, Some(10.0), 800.0).gaps.len(), 1);
        let caps = vec![cap(100.0, 1000), cap(100.0, 1100), cap(100.0, 90_000)];
        let tl = bins_with_step(&items(&caps), XAxis::Time, ZAxis::None, 100, None, Some(600.0));
        assert_eq!(GapMap::new(&tl, Some(10.0), 800.0).gaps.len(), 1);
    }

    #[test]
    fn real_durations_set_bin_widths() {
        let first = 1_758_276_000_i64;
        let caps = vec![cap(100.0, first), cap(100.0, first + 32 * 3600)];
        let tl = bins_with_step(&items(&caps), XAxis::Time, ZAxis::None, 100, None, Some(86_400.0));
        let map = GapMap::new(&tl, None, 800.0);
        for i in 0..tl.bins.len() {
            let w = map.x((i + 1) as f64) - map.x(i as f64);
            let expect = (tl.edges[i + 1] - tl.edges[i]) / (tl.t1 - tl.t0);
            assert!((w - expect).abs() < 1e-9);
        }
    }

    #[test]
    fn mapped_ticks_align_with_bins_and_skip_gaps() {
        let caps = vec![cap(100.0, 1000), cap(100.0, 10000)];
        let mut tl = bins(&items(&caps), XAxis::Time, ZAxis::None, 100);
        let map = GapMap::new(&tl, Some(600.0), 800.0);
        let (a, b) = map.gaps[0];
        let frac_of = |p: f64| ((tl.value_at(p) - tl.t0) / (tl.t1 - tl.t0)) as f32;
        // Just before the gap (f32 fractions are not exact enough to sit exactly on its edge).
        let before = a as f64 - 0.05;
        tl.ticks = vec![Tick { frac: frac_of(before), label: "edge".into() }, Tick { frac: frac_of((a + b) as f64 / 2.0), label: "gap".into() }];
        let ticks = mapped_ticks(&tl, &map);
        assert_eq!(ticks.len(), 1);
        assert!((f64::from(ticks[0].frac) - map.x(before)).abs() < 1e-4);
        // The regular ticks never land inside a gap either.
        let tl = bins(&items(&caps), XAxis::Time, ZAxis::None, 100);
        let map = GapMap::new(&tl, Some(600.0), 800.0);
        for tick in mapped_ticks(&tl, &map) {
            for &(a, b) in &map.gaps {
                assert!(f64::from(tick.frac) <= map.x(a as f64) + 1e-6 || f64::from(tick.frac) >= map.x(b as f64) - 1e-6);
            }
        }
    }

    #[test]
    fn parse_duration_accepts_units_and_rejects_nonsense() {
        let ok = |s: &str| parse_duration(s);
        assert_eq!(ok("30s"), Some(30.0));
        assert_eq!(ok("30 s"), Some(30.0));
        assert_eq!(ok("5m"), Some(300.0));
        assert_eq!(ok("2h"), Some(7200.0));
        assert_eq!(ok("1h30m"), Some(5400.0));
        assert_eq!(ok(" 1 H 30 M "), Some(5400.0));
        assert_eq!(ok("1.5h"), Some(5400.0));
        assert_eq!(ok("90"), Some(90.0));
        assert_eq!(ok("2d"), Some(172_800.0));
        // Clamped to 1 s .. 7 d.
        assert_eq!(ok("0.2s"), Some(1.0));
        assert_eq!(ok("30d"), Some(THRESHOLD_MAX));
        for bad in ["", "   ", "abc", "h", "-5m", "5x", "1h30", "0", "1..5h", "5 m m"] {
            assert_eq!(ok(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn fmt_threshold_round_trips() {
        assert_eq!(fmt_threshold(1.0), "1 s");
        assert_eq!(fmt_threshold(45.0), "45 s");
        assert_eq!(fmt_threshold(300.0), "5 m");
        assert_eq!(fmt_threshold(5400.0), "1 h 30 m");
        assert_eq!(fmt_threshold(86_400.0), "24 h");
        assert_eq!(fmt_threshold(2.0 * 86_400.0 + 3.0 * 3600.0), "2 d 3 h");
        for seconds in THRESHOLD_LADDER.iter().copied().chain([5400.0, 3661.0, 90.0]) {
            assert_eq!(parse_duration(&fmt_threshold(seconds)), Some(seconds), "{seconds}");
        }
    }

    #[test]
    fn threshold_ladder_steps_and_clamps() {
        assert_eq!(step_threshold(3600.0, 1), 7200.0);
        assert_eq!(step_threshold(3600.0, -1), 1800.0);
        assert_eq!(step_threshold(3600.0, 3), 21_600.0);
        assert_eq!(step_threshold(1.0, -5), 1.0);
        assert_eq!(step_threshold(THRESHOLD_MAX, 4), THRESHOLD_MAX);
        assert_eq!(step_threshold(86_400.0, 2), 259_200.0);
        // Between two rungs: the next one in the direction of the step.
        assert_eq!(step_threshold(4000.0, 1), 7200.0);
        assert_eq!(step_threshold(4000.0, -1), 3600.0);
        assert_eq!(step_threshold(0.5, 1), 1.0);
        // Up and down are inverse on every rung.
        for pair in THRESHOLD_LADDER.windows(2) {
            assert_eq!(step_threshold(pair[0], 1), pair[1]);
            assert_eq!(step_threshold(pair[1], -1), pair[0]);
        }
    }

    #[test]
    fn gap_labels_are_compact() {
        assert_eq!(gap_duration(36_000.0), "10 h");
        assert_eq!(gap_duration(3.0 * 86400.0 + 4.0 * 3600.0), "3 d 4 h");
        assert_eq!(gap_duration(2700.0), "45 min");
        assert_eq!(gap_duration(30.0), "30 s");
        assert_eq!(gap_duration(5400.0), "1 h 30 min");
        assert_eq!(gap_duration_short(5400.0), "1 h");
        assert_eq!(gap_duration_short(30.0), "30 s");
    }
    #[test]
    fn axis_ends_at_the_data_not_at_the_next_step() {
        // 19.9. 10:00 and 20.9. 18:00 (UTC), as in the bug report.
        let first = 1_758_276_000_i64; // 2025-09-19 10:00:00
        let last = first + 32 * 3600; // 2025-09-20 18:00:00
        let caps = vec![cap(100.0, first), cap(100.0, last)];
        let it = items(&caps);
        for step in [86_400.0, 604_800.0] {
            let tl = bins_with_step(&it, XAxis::Time, ZAxis::None, 100, None, Some(step));
            let margin = (last - first) as f64 * 0.02 + 1.0;
            assert!(tl.t1 <= last as f64 + margin.max(step * 0.05), "step {step}: t1 {} too far", tl.t1);
            assert!(tl.t0 >= first as f64 - margin.max(step * 0.05));
            assert_eq!(tl.edges.len(), tl.bins.len() + 1);
            assert_eq!(tl.edges[0], tl.t0);
            assert_eq!(*tl.edges.last().unwrap(), tl.t1);
            // The last bin is the one of the last image: no empty bin after it.
            assert_eq!(tl.bin_of(last as f64), tl.bins.len() - 1);
            assert!(tl.bins.last().unwrap().total > 0);
            // Edge bins are clipped to the extent, inner boundaries stay on the step grid.
            assert_eq!(tl.bins[0].lo, tl.t0);
            assert_eq!(tl.bins.last().unwrap().hi, tl.t1);
            assert!(tl.bins[0].hi - tl.bins[0].lo <= step + 1e-6);
            for b in &tl.bins[..tl.bins.len() - 1] {
                assert!((b.hi / step - (b.hi / step).round()).abs() < 1e-9);
            }
            // Every image lands in a bin and bin_of agrees with the counts.
            assert_eq!(tl.bins.iter().map(|b| b.total).sum::<u32>(), 2);
            for t in [first, last] {
                assert!(tl.bins[tl.bin_of(t as f64)].total > 0);
            }
            assert_eq!(ids_in_bins(&it, &tl, 0, tl.bins.len() - 1).len(), 2);
            assert!(!tl.ticks.is_empty());
            for tick in &tl.ticks {
                assert!((0.0..=1.0).contains(&tick.frac));
            }
            let hi = tl.t1;
            let lo = tl.t0;
            assert!(time_ticks(lo, hi).iter().all(|t| *t >= lo && *t <= hi));
        }
    }

    #[test]
    fn extent_snaps_to_nice_time_boundaries() {
        let caps = vec![cap(100.0, 1001), cap(100.0, 1599)];
        let tl = bins(&items(&caps), XAxis::Time, ZAxis::None, 10);
        // The grid is on whole minutes, but the edge bins are clipped to the extent (data plus a small margin).
        assert_eq!(tl.bins[0].lo, tl.t0);
        assert!(tl.t0 <= 1001.0 && tl.t0 > 960.0);
        assert!(tl.bins[0].hi % 60.0 == 0.0);
        assert!(tl.t1 >= 1599.0 && tl.t1 < 1620.0);
        assert_eq!(tl.bins.iter().map(|b| b.total).sum::<u32>(), 2);
    }

    #[test]
    fn fixed_steps_are_bounded_and_exact() {
        let caps = vec![cap(100.0, 0), cap(100.0, 100000)];
        let tl = bins_with_step(&items(&caps), XAxis::Time, ZAxis::None, 100, None, Some(1.0));
        assert!(tl.bins.len() <= 5000);
        assert!(tl.bins[0].hi - tl.bins[0].lo > 1.0);
        let tl = bins_with_step(&items(&caps), XAxis::Time, ZAxis::None, 100, Some((0.0, 100.0)), Some(10.0));
        assert_eq!(tl.bins[0].hi - tl.bins[0].lo, 10.0);
    }

    #[test]
    fn adaptive_count_respects_plot_width() {
        let caps = vec![cap(100.0, 1_700_000_000), cap(100.0, 1_700_003_600)];
        let items = items(&caps);
        assert!(adaptive_bin_count(&items, XAxis::Time, 80.0) <= 27);
        assert!(adaptive_bin_count(&items, XAxis::Time, 800.0) <= 267);
        assert!(adaptive_bin_count(&items, XAxis::Time, 800.0) > adaptive_bin_count(&items, XAxis::Time, 80.0));
    }

    #[test]
    fn time_ladder_has_the_fine_steps_and_no_big_jumps() {
        for s in [2.0, 5.0, 30.0, 120.0, 600.0] {
            assert!(TIME_LADDER.contains(&s), "{s}");
        }
        for w in TIME_LADDER.windows(2) {
            assert!(w[1] > w[0] && w[1] / w[0] <= 3.5, "{w:?}");
        }
        // A step that is on the ladder stays that step; anything between goes up to the next rung.
        assert_eq!(bin_step(XAxis::Time, 600.0), 600.0);
        assert_eq!(bin_step(XAxis::Time, 601.0), 900.0);
        assert_eq!(bin_step(XAxis::Time, 1.5), 2.0);
    }

    #[test]
    fn auto_step_is_the_finest_step_with_bars_of_at_least_three_px() {
        // A 10 h shoot on 800 px: 3 px per bar = 135 s at least, so 5 min (120 bins of 6.7 px).
        let range = (0.0, 36_000.0);
        let step = auto_step(XAxis::Time, &[], range, None, 800.0, MIN_BAR_PX).unwrap();
        assert_eq!(step, 300.0);
        let bins = (range.1 - range.0) / step;
        assert!((100.0..=270.0).contains(&bins), "{bins} bins");
        // The finest: the next finer rung would make bars narrower than 3 px.
        let finer = TIME_LADDER[TIME_LADDER.iter().position(|s| *s == step).unwrap() - 1];
        assert!(800.0 / (36_000.0 / finer) < MIN_BAR_PX);
        assert!(800.0 / bins >= MIN_BAR_PX);
        // Zooming in (a smaller range) gives a finer step; a narrower plot a coarser one.
        assert!(auto_step(XAxis::Time, &[], (0.0, 3600.0), None, 800.0, MIN_BAR_PX).unwrap() < step);
        assert!(auto_step(XAxis::Time, &[], range, None, 200.0, MIN_BAR_PX).unwrap() > step);
        // Every width / range: bars at least 3 px wide (up to MAX_BINS), at most one rung coarser than needed.
        for width in [120.0, 333.0, 800.0, 1920.0] {
            for span in [60.0, 5000.0, 86_400.0, 40.0 * 86_400.0, 3.0e7] {
                let s = auto_step(XAxis::Time, &[], (0.0, span), None, width, MIN_BAR_PX).unwrap();
                assert!(width / (span / s) >= MIN_BAR_PX * (1.0 - 1e-6), "w {width} span {span} step {s}");
                if let Some(i) = TIME_LADDER.iter().position(|r| *r == s).filter(|i| *i > 0) {
                    assert!(width / (span / TIME_LADDER[i - 1]) < MIN_BAR_PX, "w {width} span {span}: {} is fine enough", TIME_LADDER[i - 1]);
                }
            }
        }
        assert_eq!(auto_step(XAxis::Time, &[], (5.0, 5.0), None, 800.0, MIN_BAR_PX), None);
        assert_eq!(auto_step(XAxis::Time, &[], range, None, 0.0, MIN_BAR_PX), None);
    }

    #[test]
    fn auto_step_ignores_gaps_that_compression_hides() {
        // Two 2 h shoots 3 days apart: without compression the bins are half hours, with it a minute.
        let day = 86_400.0;
        let times: Vec<f64> = (0..=24).map(|i| f64::from(i) * 300.0).chain((0..=24).map(|i| 3.0 * day + f64::from(i) * 300.0)).collect();
        let range = (0.0, 3.0 * day + 7200.0);
        let plain = auto_step(XAxis::Time, &times, range, None, 800.0, MIN_BAR_PX).unwrap();
        let compressed = auto_step(XAxis::Time, &times, range, Some(3600.0), 800.0, MIN_BAR_PX).unwrap();
        assert_eq!(plain, 1800.0);
        assert_eq!(compressed, 60.0);
        // Months apart: still at most MAX_BINS bins over the whole range, and a step on the ladder.
        let far: Vec<f64> = times.iter().map(|t| if *t > day { t + 300.0 * day } else { *t }).collect();
        let span = 303.0 * day + 7200.0;
        let s = auto_step(XAxis::Time, &far, (0.0, span), Some(3600.0), 800.0, MIN_BAR_PX).unwrap();
        assert!(span / s <= MAX_BINS as f64 && TIME_LADDER.contains(&s), "{s}");
        // Value axes have no gaps: the threshold changes nothing.
        let iso = auto_step(XAxis::Brightness, &[0.0, 90.0], (0.0, 100.0), Some(1.0), 800.0, MIN_BAR_PX).unwrap();
        assert_eq!(iso, auto_step(XAxis::Brightness, &[0.0, 90.0], (0.0, 100.0), None, 800.0, MIN_BAR_PX).unwrap());
        assert_eq!(iso, 0.5);
        // A wider minimum bar (the Scatter view's histogram) gives a coarser step.
        let coarse = auto_step(XAxis::Brightness, &[], (0.0, 100.0), None, 800.0, HIST_BAR_PX).unwrap();
        assert!(coarse > iso);
        assert_eq!(histogram_step(XAxis::Brightness, (0.0, 100.0), 800.0), Some(coarse));
    }

    #[test]
    fn distant_values_land_in_separate_bins_and_match_hit_testing() {
        let caps = vec![cap(100.0, 1_700_000_000), cap(200.0, 1_700_000_600), CaptureInfo::default()];
        let tl = bins(&items(&caps), XAxis::Time, ZAxis::None, 10);
        assert_eq!(tl.bins[0].total, 1);
        assert_eq!(tl.bins.iter().find(|b| b.first == Some(ImageId(2))).unwrap().total, 1);
        let last = tl.bin_of(1_700_000_600.0);
        assert_eq!(tl.z_totals, vec![2]);
        assert_eq!(tl.missing, 1);
        assert_eq!(ids_in_bins(&items(&caps), &tl, last, last), vec![ImageId(2)]);
    }

    #[test]
    fn aperture_uses_standard_log_stops() {
        let caps = vec![
            CaptureInfo { aperture: Some(2.8), ..CaptureInfo::default() },
            CaptureInfo { aperture: Some(11.0), ..CaptureInfo::default() },
        ];
        let tl = bins(&items(&caps), XAxis::Aperture, ZAxis::None, 10);
        assert!(tl.x.is_log());
        assert!(tl.ticks.iter().any(|t| t.label == "f/5.6"));
    }

    #[test]
    fn single_value_gets_a_range() {
        let caps = vec![cap(200.0, 5000), cap(200.0, 5000)];
        let tl = bins(&items(&caps), XAxis::Iso, ZAxis::None, 10);
        assert_eq!(tl.bins.iter().map(|b| b.total).sum::<u32>(), 2);
        assert!(tl.t1 > tl.t0);
    }

    #[test]
    fn z_groups_by_camera_and_merges_rest() {
        let mut caps = Vec::new();
        for i in 0..12 {
            caps.push(CaptureInfo { make: Some("Maker".into()), model: Some(format!("Maker M{i}")), iso: Some(100.0), ..CaptureInfo::default() });
        }
        caps.push(CaptureInfo { make: Some("Maker".into()), model: Some("Maker M0".into()), iso: Some(400.0), ..CaptureInfo::default() });
        let tl = bins(&items(&caps), XAxis::Iso, ZAxis::Camera, 4);
        assert_eq!(tl.z_keys.len(), MAX_Z + 1);
        assert_eq!(tl.z_keys[0], "Maker M0");
        assert_eq!(tl.z_keys[MAX_Z], "Other");
        assert_eq!(tl.z_totals.iter().sum::<u32>(), 13);
        assert_eq!(ZAxis::FileType.key(&ZSource::from_cap(&CaptureInfo { raw: Some(true), ..CaptureInfo::default() })), "RAW");
        assert_eq!(ZAxis::Flash.key(&ZSource::from_cap(&CaptureInfo::default())), "Unknown");
    }

    #[test]
    fn log_axis_and_shutter_ticks() {
        let caps: Vec<CaptureInfo> = [1.0 / 1000.0, 1.0 / 250.0, 1.0 / 60.0, 0.5].iter().map(|s| CaptureInfo { shutter_s: Some(*s as f32), ..CaptureInfo::default() }).collect();
        let tl = bins(&items(&caps), XAxis::Shutter, ZAxis::None, 20);
        assert!(tl.ticks.iter().any(|t| t.label == "1/250"));
        assert!(tl.ticks.len() <= 8);
        assert!(tl.ticks.windows(2).all(|w| w[0].frac < w[1].frac));
        // Zero or negative shutter values are "no data" on a log axis.
        let bad = [CaptureInfo { shutter_s: Some(0.0), ..CaptureInfo::default() }];
        assert_eq!(bins(&items(&bad), XAxis::Shutter, ZAxis::None, 5).missing, 1);
    }

    #[test]
    fn range_to_images() {
        let caps: Vec<CaptureInfo> = (0..10).map(|i| cap(100.0, 1000 + i * 100)).collect();
        let it = items(&caps);
        let tl = bins(&it, XAxis::Time, ZAxis::None, 10);
        let last = tl.bins.len() - 1;
        let ids = ids_in_bins(&it, &tl, 0, last);
        assert_eq!(ids.len(), 10);
        assert_eq!(ids_in_bins(&it, &tl, last, 0), ids);
        assert!(!range_label(&tl, 0, last).is_empty());
    }

    #[test]
    fn cells_per_style() {
        let caps: Vec<CaptureInfo> = (0..6)
            .map(|i| CaptureInfo { raw: Some(i % 2 == 0), iso: Some(100.0 + i as f32), ..CaptureInfo::default() })
            .collect();
        let tl = bins(&items(&caps), XAxis::Iso, ZAxis::FileType, 3);
        let stacked = cells(&tl, Style::Stacked);
        assert!(stacked.iter().all(|c| c.y >= -1e-6 && c.y + c.h <= 1.0 + 1e-6));
        assert!(stacked.iter().map(|c| c.h).fold(0.0f32, f32::max) <= 1.0);
        let lanes = cells(&tl, Style::Lanes);
        assert!(lanes.iter().all(|c| c.y + c.h <= 1.0 + 1e-6));
        assert!(cells(&bins(&[], XAxis::Time, ZAxis::None, 5), Style::Stacked).is_empty());
    }

    /// Lanes share one scale: a key with half the images in a bin draws half as tall as the busiest one,
    /// instead of every lane being stretched to its own maximum (#114).
    #[test]
    fn lanes_use_one_scale_for_every_key() {
        // ISO 100: 4 RAW + 1 JPEG, ISO 200: 2 RAW + 1 JPEG (two bins, key 0 = RAW, key 1 = JPEG or reverse).
        let mut caps = Vec::new();
        for (iso, raws, jpgs) in [(100.0, 4, 1), (200.0, 2, 1)] {
            caps.extend((0..raws).map(|_| CaptureInfo { raw: Some(true), iso: Some(iso), ..CaptureInfo::default() }));
            caps.extend((0..jpgs).map(|_| CaptureInfo { raw: Some(false), iso: Some(iso), ..CaptureInfo::default() }));
        }
        let tl = bins(&items(&caps), XAxis::Iso, ZAxis::FileType, 2);
        let lanes = cells(&tl, Style::Lanes);
        let lane = 1.0 / tl.z_keys.len() as f32;
        let tallest = lanes.iter().map(|c| c.h).fold(0.0f32, f32::max);
        assert!((tallest - lane).abs() < 1e-6, "the busiest cell fills its lane");
        let max = tl.bins.iter().flat_map(|b| b.counts.iter().copied()).max().unwrap() as f32;
        for c in &lanes {
            let count = tl.bins[c.bin].counts[c.z] as f32;
            assert!((c.h - count / max * lane).abs() < 1e-6, "cell {c:?}: height follows the shared scale");
        }
        // The JPEG lane (1 image per bin) is a quarter of the RAW maximum (4), not full height.
        let jpeg_max = lanes.iter().filter(|c| tl.bins[c.bin].counts[c.z] == 1).map(|c| c.h).fold(0.0f32, f32::max);
        assert!((jpeg_max - lane / 4.0).abs() < 1e-6);
        // Key 0 sits in the bottom lane, the last key in the top one (values grow upwards).
        for c in &lanes {
            let lane_index_from_top = tl.z_keys.len() - 1 - c.z;
            let bottom = (lane_index_from_top + 1) as f32 * lane;
            assert!((c.y + c.h - bottom).abs() < 1e-6, "key {} stands on the bottom of its lane", c.z);
        }
    }

    /// Numeric breakdowns list their keys from low to high (ISO 100 before ISO 800), so the lowest value is the
    /// bottom lane.
    #[test]
    fn iso_lanes_go_from_low_at_the_bottom_to_high_at_the_top() {
        let caps: Vec<CaptureInfo> = [800.0, 100.0, 3200.0, 100.0].iter().enumerate().map(|(i, &iso)| cap(iso, 1000 + i as i64 * 60)).collect();
        let tl = bins(&items(&caps), XAxis::Time, ZAxis::Iso, 2);
        let lanes = cells(&tl, Style::Lanes);
        let y_of = |iso: &str| lanes.iter().find(|c| tl.z_keys[c.z].contains(iso)).map(|c| c.y + c.h).unwrap();
        assert!(y_of("100") > y_of("800") && y_of("800") > y_of("3200"), "keys {:?}", tl.z_keys);
    }

    /// Two shots of ISO 100/400/800 at t=1000 and ISO 100/800 at t=5000, 10 min bins (keys 0 = "100", 1 = "400",
    /// 2 = "800").
    fn box_caps() -> Vec<CaptureInfo> {
        vec![cap(100.0, 1000), cap(400.0, 1000), cap(800.0, 1000), cap(100.0, 5000), cap(800.0, 5000)]
    }

    #[test]
    fn box_picks_only_the_selected_keys_in_the_selected_bins() {
        let caps = box_caps();
        let it = items(&caps);
        let tl = bins_with_step(&it, XAxis::Time, ZAxis::Iso, 100, None, Some(600.0));
        assert_eq!(tl.z_keys, vec!["100", "400", "800"]);
        let (b1, b2) = (tl.bin_of(1000.0), tl.bin_of(5000.0));
        assert!(b2 > b1 + 1);
        let zs: Vec<ZSource> = caps.iter().map(ZSource::from_cap).collect();
        // A single cell: one bin, one lane.
        assert_eq!(ids_in_box(&it, &zs, &tl, (b1, b1), (0, 0), &[]), vec![ImageId(1)]);
        assert_eq!(ids_in_box(&it, &zs, &tl, (b2, b2), (2, 2), &[]), vec![ImageId(5)]);
        // A key range over several lanes and both bins (ends in either order).
        assert_eq!(ids_in_box(&it, &zs, &tl, (b1, b2), (1, 2), &[]), vec![ImageId(2), ImageId(3), ImageId(5)]);
        assert_eq!(ids_in_box(&it, &zs, &tl, (b2, b1), (2, 1), &[]), vec![ImageId(2), ImageId(3), ImageId(5)]);
        // All lanes = the plain bin range; without `zs` the capture data gives the same keys.
        assert_eq!(ids_in_box(&it, &zs, &tl, (b1, b2), (0, 2), &[]), ids_in_bins(&it, &tl, b1, b2));
        assert_eq!(ids_in_box(&it, &[], &tl, (b1, b2), (1, 2), &[]), vec![ImageId(2), ImageId(3), ImageId(5)]);
        // Hidden legend keys are not drawn, so a box never picks them.
        assert_eq!(ids_in_box(&it, &zs, &tl, (b1, b1), (0, 2), &["400".to_owned()]), vec![ImageId(1), ImageId(3)]);
        // An empty box: empty bins between the shots, or a lane without images in that bin.
        assert!(ids_in_box(&it, &zs, &tl, (b1 + 1, b2 - 1), (0, 2), &[]).is_empty());
        assert!(ids_in_box(&it, &zs, &tl, (b2, b2), (1, 1), &[]).is_empty());
        // Label: the time range, then the key range (one key: just that key).
        let range = range_label(&tl, b1, b2);
        assert_eq!(box_label(&tl, (b1, b2), (1, 2)), format!("{range}, 400 – 800"));
        assert_eq!(box_label(&tl, (b1, b2), (2, 2)), format!("{range}, 800"));
    }

    /// The pointer → key mapping of the box agrees with the drawing: key 0 is the bottom lane.
    #[test]
    fn lane_key_puts_key_zero_at_the_bottom() {
        assert_eq!(lane_key(0.0, 3), 2);
        assert_eq!(lane_key(0.5, 3), 1);
        assert_eq!(lane_key(0.99, 3), 0);
        assert_eq!(lane_key(1.0, 3), 0);
        assert_eq!(lane_key(-0.5, 3), 2);
        assert_eq!(lane_key(0.7, 1), 0);
        assert_eq!(lane_key(0.7, 0), 0);
        let caps = box_caps();
        let tl = bins_with_step(&items(&caps), XAxis::Time, ZAxis::Iso, 100, None, Some(600.0));
        for c in cells(&tl, Style::Lanes) {
            assert_eq!(lane_key(f64::from(c.y + c.h / 2.0), tl.z_keys.len()), c.z, "cell {c:?}");
        }
    }

    #[test]
    fn linear_ticks_are_nice() {
        assert_eq!(linear_ticks(0.0, 10.0, 5), vec![0.0, 2.0, 4.0, 6.0, 8.0, 10.0]);
        assert_eq!(fmt_num(2.8), "2.8");
        assert_eq!(fmt_num(5600.0), "5600");
    }

    fn zk(z: ZAxis, c: &CaptureInfo) -> String {
        z.key(&ZSource::from_cap(c))
    }

    #[test]
    fn z_menu_indices_zero_to_four_keep_their_meaning() {
        assert_eq!(&Z_AXES[..5], &[ZAxis::None, ZAxis::Camera, ZAxis::Lens, ZAxis::FileType, ZAxis::Flash]);
        assert_eq!(ZAxis::from_index(3), ZAxis::FileType);
        assert_eq!(ZAxis::from_index(999), ZAxis::None);
        // Every breakdown is in the menu exactly once; headers are not selectable.
        for z in Z_AXES {
            assert_eq!(Z_MENU.iter().filter(|r| **r == ZRow::Item(z)).count(), 1, "{z:?}");
        }
        let header = Z_MENU.iter().position(|r| matches!(r, ZRow::Header(_))).unwrap();
        assert_eq!(z_from_menu(header), None);
        assert_eq!(z_from_menu(0), Some(ZAxis::None));
        assert_eq!(z_from_menu(Z_MENU.len()), None);
        // The Slint picker shows rows 0..16 in its first column and 16.. in the second; the second column must
        // start with a section header (TmGroupPick `split` in ui/timeline.slint).
        assert!(matches!(Z_MENU[16], ZRow::Header("White balance")));
    }

    #[test]
    fn x_menu_covers_every_axis_once_and_keeps_old_indices() {
        for (i, x) in X_AXES.iter().enumerate().take(11) {
            assert_eq!(XAxis::from_index(i), *x);
        }
        assert_eq!(XAxis::from_index(11), XAxis::Brightness);
        assert_eq!(XAxis::from_index(20), XAxis::Persons);
        assert_eq!(XAxis::from_index(21), XAxis::Ev);
        assert_eq!(XAxis::from_index(99), XAxis::Time);
        for x in X_AXES {
            assert_eq!(X_MENU.iter().filter(|r| **r == XRow::Item(x)).count(), 1, "{x:?}");
        }
        assert_eq!(x_from_menu(0), None);
        assert_eq!(x_from_menu(1), Some(XAxis::Time));
        assert_eq!(x_from_menu(X_MENU.len()), None);
        // The picker's second column starts at the "Content" header (`split-at: 13` in ui/timeline.slint).
        assert!(matches!(X_MENU[13], XRow::Header("Content")));
    }

    #[test]
    fn ev_axis_is_the_metadata_ev100() {
        // f/16, 1/125 s, ISO 100 = EV100 ~14.97 (sunny 16); one stop more ISO = one EV less.
        let c = CaptureInfo { iso: Some(100.0), shutter_s: Some(1.0 / 125.0), aperture: Some(16.0), ..CaptureInfo::default() };
        let v = XAxis::Ev.value(&c).unwrap();
        assert!((v - 14.966).abs() < 1e-2, "{v}");
        assert_eq!(v, f64::from(c.ev100().unwrap()));
        let c2 = CaptureInfo { iso: Some(200.0), ..c.clone() };
        assert!((XAxis::Ev.value(&c2).unwrap() - (v - 1.0)).abs() < 1e-4);
        // Any part missing: no value (counted as missing). EV can be negative (night), so it is a linear axis.
        assert_eq!(XAxis::Ev.value(&CaptureInfo { aperture: None, ..c.clone() }), None);
        assert!(!XAxis::Ev.is_log());
        let night = CaptureInfo { iso: Some(6400.0), shutter_s: Some(30.0), aperture: Some(2.8), ..CaptureInfo::default() };
        assert!(XAxis::Ev.value(&night).unwrap() < 0.0);
        assert_eq!(XAxis::Ev.fmt(14.97), "14.97 EV");
        assert_eq!(XAxis::Ev.label(), "EV");
        // In the Capture group of the picker, before the Content header.
        let row = X_MENU.iter().position(|r| *r == XRow::Item(XAxis::Ev)).unwrap();
        assert!(row < 13);
        let tl = bins(&items(&[c, c2, night]), XAxis::Ev, ZAxis::None, 20);
        assert_eq!((tl.used, tl.missing), (3, 0));
    }

    #[test]
    fn content_axes_read_values_and_missing() {
        let c = CaptureInfo {
            brightness: Some(42.0),
            saturation: Some(30.0),
            hue: Some(200.0),
            hue_strength: Some(55.0),
            contrast: Some(60.0),
            warmth: Some(-20.0),
            sharpness: Some(70.0),
            noise: Some(5.0),
            colourfulness: Some(33.0),
            sky_share: Some(12.5),
            persons: Some(3),
            ..CaptureInfo::default()
        };
        let want = [
            (XAxis::Brightness, 42.0),
            (XAxis::Saturation, 30.0),
            (XAxis::Hue, 200.0),
            (XAxis::Contrast, 60.0),
            (XAxis::Warmth, -20.0),
            (XAxis::Sharpness, 70.0),
            (XAxis::Noise, 5.0),
            (XAxis::Colourfulness, 33.0),
            (XAxis::SkyShare, 12.5),
            (XAxis::Persons, 3.0),
        ];
        for (x, v) in want {
            assert_eq!(x.value(&c), Some(v), "{x:?}");
            assert_eq!(x.value(&CaptureInfo::default()), None, "{x:?}");
            assert!(!x.is_log(), "{x:?}");
        }
    }

    #[test]
    fn hue_without_dominant_hue_is_missing() {
        let weak = CaptureInfo { hue: Some(120.0), hue_strength: Some(9.0), ..CaptureInfo::default() };
        let strong = CaptureInfo { hue: Some(120.0), hue_strength: Some(10.0), ..CaptureInfo::default() };
        assert_eq!(XAxis::Hue.value(&weak), None);
        assert_eq!(XAxis::Hue.value(&strong), Some(120.0));
        let caps = vec![weak, strong];
        let tl = bins(&items(&caps), XAxis::Hue, ZAxis::None, 20);
        assert_eq!((tl.used, tl.missing), (1, 1));
    }

    #[test]
    fn hue_ticks_every_sixty_degrees_and_degree_labels() {
        let caps: Vec<CaptureInfo> = [5.0f32, 100.0, 355.0].iter().map(|h| CaptureInfo { hue: Some(*h), hue_strength: Some(50.0), ..CaptureInfo::default() }).collect();
        let tl = bins(&items(&caps), XAxis::Hue, ZAxis::None, 36);
        let labels: Vec<&str> = tl.ticks.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["0°", "60°", "120°", "180°", "240°", "300°", "360°"]);
        assert_eq!(XAxis::Hue.fmt(330.0), "330°");
        // Bin steps divide 60 so a tick never falls inside a bin.
        for raw in [0.5, 3.0, 8.0, 12.0, 25.0, 100.0] {
            assert_eq!(60.0 % bin_step(XAxis::Hue, raw), 0.0, "raw {raw}");
        }
    }

    #[test]
    fn warmth_axis_spans_negative_values() {
        let caps: Vec<CaptureInfo> = [-80.0f32, -10.0, 40.0].iter().map(|w| CaptureInfo { warmth: Some(*w), ..CaptureInfo::default() }).collect();
        let tl = bins(&items(&caps), XAxis::Warmth, ZAxis::None, 20);
        assert_eq!(tl.used, 3);
        assert!(tl.t0 < -80.0 && tl.t1 > 40.0);
        assert!(tl.ticks.iter().any(|t| t.label == "0"));
        assert_eq!(tl.bins.iter().map(|b| b.total).sum::<u32>(), 3);
    }

    #[test]
    fn persons_use_whole_number_bins_and_ticks() {
        let caps: Vec<CaptureInfo> = [0u16, 0, 1, 2, 2, 2, 5].iter().map(|p| CaptureInfo { persons: Some(*p), ..CaptureInfo::default() }).collect();
        let tl = bins(&items(&caps), XAxis::Persons, ZAxis::None, 600);
        assert!(XAxis::Persons.is_integer());
        assert_eq!(bin_step(XAxis::Persons, 0.01), 1.0);
        assert_eq!(tl.used, 7);
        assert_eq!(tl.bins.iter().map(|b| b.total).sum::<u32>(), 7);
        let labels: Vec<&str> = tl.ticks.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["0", "1", "2", "3", "4", "5"]);
        assert_eq!(XAxis::Persons.fmt(2.0), "2");
    }

    #[test]
    fn sky_share_label_has_percent() {
        assert_eq!(XAxis::SkyShare.fmt(12.5), "12.5 %");
        assert_eq!(XAxis::Brightness.fmt(42.0), "42");
    }

    #[test]
    fn z_new_axes_give_expected_keys_and_unknown_when_missing() {
        let empty = CaptureInfo::default();
        let c = CaptureInfo {
            model: Some("A7 IV".into()),
            body_serial: Some("123".into()),
            lens_serial: Some("L9".into()),
            software: Some("Fw 1.2".into()),
            iso: Some(400.0),
            aperture: Some(2.8),
            shutter_s: Some(1.0 / 250.0),
            exposure_bias: Some(0.7),
            exposure_program: Some(3),
            exposure_mode: Some(1),
            metering_mode: Some(5),
            wb_mode: Some(0),
            light_source: Some(21),
            as_shot_kelvin: Some(5237.0),
            as_shot_tint: Some(4.6),
            focal_mm: Some(35.0),
            focal_35mm: Some(52.0),
            ..CaptureInfo::default()
        };
        let expect = [
            (ZAxis::CameraSerial, "A7 IV · 123"),
            (ZAxis::LensSerial, "L9"),
            (ZAxis::Software, "Fw 1.2"),
            (ZAxis::Iso, "400"),
            (ZAxis::Aperture, "f/2.8"),
            (ZAxis::Shutter, "1/250"),
            (ZAxis::ExposureBias, "+0.7 EV"),
            (ZAxis::ExposureProgram, "Aperture priority"),
            (ZAxis::ExposureMode, "Manual"),
            (ZAxis::MeteringMode, "Pattern"),
            (ZAxis::WbMode, "Auto"),
            (ZAxis::LightSource, "D65"),
            (ZAxis::Kelvin, "5200 K"),
            (ZAxis::Tint, "5"),
            (ZAxis::Focal, "35 mm"),
            (ZAxis::Focal35, "52 mm"),
        ];
        for (z, want) in expect {
            assert_eq!(zk(z, &c), want, "{z:?}");
            assert_eq!(zk(z, &empty), "Unknown", "{z:?} missing");
        }
        let no_model = CaptureInfo { body_serial: Some("77".into()), ..CaptureInfo::default() };
        assert_eq!(zk(ZAxis::CameraSerial, &no_model), "77");
        assert_eq!(zk(ZAxis::ExposureBias, &CaptureInfo { exposure_bias: Some(-0.67), ..CaptureInfo::default() }), "-0.7 EV");
        assert_eq!(zk(ZAxis::ExposureBias, &CaptureInfo { exposure_bias: Some(0.05), ..CaptureInfo::default() }), "0 EV");
        assert_eq!(zk(ZAxis::ExposureMode, &CaptureInfo { exposure_mode: Some(9), ..CaptureInfo::default() }), "Other (9)");
    }

    #[test]
    fn z_library_axes_rating_label_folder_keyword() {
        let cap = CaptureInfo::default();
        let kws = vec!["zebra".to_owned(), "Apple".to_owned(), "mango".to_owned()];
        let path = std::path::PathBuf::from("/photos/2024/trip/a.nef");
        let s = ZSource { cap: &cap, rating: 3, label: Some(ColorLabel::Green), path: Some(&path), keywords: &kws };
        assert_eq!(ZAxis::Rating.key(&s), "3 stars");
        assert_eq!(ZAxis::ColorLabel.key(&s), "Green");
        assert_eq!(ZAxis::Folder.key(&s), "trip");
        assert_eq!(ZAxis::Keyword.key(&s), "Apple");
        assert_eq!(ZAxis::Keyword.label(), "Keyword (first)");
        let none = ZSource::from_cap(&cap);
        assert_eq!(ZAxis::Rating.key(&none), "Unrated");
        assert_eq!(ZAxis::ColorLabel.key(&none), "No label");
        assert_eq!(ZAxis::Folder.key(&none), "Unknown");
        assert_eq!(ZAxis::Keyword.key(&none), "Unknown");
        let win = CaptureInfo { path: Some("C:\\Shots\\Day 1\\b.jpg".into()), keywords: vec!["x".into()], ..CaptureInfo::default() };
        assert_eq!(zk(ZAxis::Folder, &win), "Day 1");
        assert_eq!(zk(ZAxis::Keyword, &win), "x");
    }

    #[test]
    fn z_numeric_keys_are_ordered_by_value_in_the_legend() {
        let isos = [800.0, 100.0, 100.0, 100.0, 25600.0, 200.0, 400.0];
        let caps: Vec<CaptureInfo> = isos.iter().enumerate().map(|(i, v)| CaptureInfo { iso: Some(*v), captured_unix_ms: Some(i as i64 * 1000), ..CaptureInfo::default() }).chain([CaptureInfo { captured_unix_ms: Some(9000), ..CaptureInfo::default() }]).collect();
        let tl = bins(&items(&caps), XAxis::Time, ZAxis::Iso, 5);
        assert_eq!(tl.z_keys, vec!["100", "200", "400", "800", "25600", "Unknown"]);
        assert_eq!(tl.z_totals.iter().sum::<u32>(), 8);
        let mut shutters = vec!["1s".to_owned(), "1/250".to_owned(), "Unknown".to_owned(), "1/8000".to_owned()];
        ZAxis::Shutter.order_keys(&mut shutters);
        assert_eq!(shutters, vec!["1/8000", "1/250", "1s", "Unknown"]);
        let mut stars = vec!["3 stars".to_owned(), "Unrated".to_owned(), "1 star".to_owned()];
        ZAxis::Rating.order_keys(&mut stars);
        assert_eq!(stars, vec!["Unrated", "1 star", "3 stars"]);
        // Non-numeric breakdowns keep the frequency order.
        let mut cams = vec!["b".to_owned(), "a".to_owned()];
        ZAxis::Camera.order_keys(&mut cams);
        assert_eq!(cams, vec!["b", "a"]);
    }

    #[test]
    fn z_bins_use_project_fields() {
        let caps: Vec<CaptureInfo> = (0..3).map(|i| cap(100.0, 1000 + i * 10)).collect();
        let it = items(&caps);
        let zs: Vec<ZSource> = caps.iter().enumerate().map(|(i, c)| ZSource { rating: if i == 0 { 5 } else { 0 }, ..ZSource::from_cap(c) }).collect();
        let tl = bins_z(&it, &zs, XAxis::Time, ZAxis::Rating, 3, None, None);
        assert_eq!(tl.z_keys, vec!["Unrated", "5 stars"]);
        assert_eq!(tl.z_totals, vec![2, 1]);
    }

    #[test]
    fn zoom_and_pan_never_leave_the_data() {
        let extent = (1000.0, 2000.0);
        // Zooming out past the data is a fit, not empty time around it.
        assert_eq!(clamp_view(extent, (500.0, 2500.0)), None);
        assert_eq!(clamp_view(extent, (1000.0, 2000.0)), None);
        // A zoomed view dragged before the first image stops at it, keeping its width.
        assert_eq!(clamp_view(extent, (700.0, 900.0)), Some((1000.0, 1200.0)));
        assert_eq!(clamp_view(extent, (1900.0, 2300.0)), Some((1600.0, 2000.0)));
        // Zooming at the left edge keeps the first image at the left edge.
        let v = clamp_view(extent, zoom_range(extent, 0.0, 0.8)).unwrap();
        assert_eq!(v.0, 1000.0);
        assert!(v.1 < 2000.0);
        assert_eq!(clamp_view(extent, (1200.0, 1300.0)), Some((1200.0, 1300.0)));
    }

    #[test]
    fn bin_counts_and_steps_are_bounded() {
        assert_eq!((clamp_bins(0), clamp_bins(80), clamp_bins(usize::MAX)), (1, 80, MAX_BINS));
        let span = 5000.0 * 86400.0;
        assert_eq!(bounded_step(86400.0, span), 86400.0, "a sane step is kept");
        assert_eq!(bounded_step(1.0, span), span / MAX_BINS as f64, "a tiny step is raised");
        for bad in [0.0, -3.0, f64::NAN, f64::INFINITY] {
            let s = bounded_step(bad, span);
            assert!(s.is_finite() && s > 0.0, "{bad} -> {s}");
        }
        assert!(bounded_step(0.0, 0.0) > 0.0, "an empty span still gives a positive step");
    }

    #[test]
    fn a_fixed_step_over_a_huge_or_mixed_time_span_stays_within_max_bins() {
        // Camera clocks at the epoch mixed with a 2026 shoot: a span of 56 years, asked in 1 s bins.
        let caps: Vec<CaptureInfo> = [0, 86_400, 1_790_000_000, 1_790_003_600].iter().map(|t| cap(100.0, *t)).collect();
        let it = items(&caps);
        for fixed in [Some(1.0), Some(10.0), None] {
            let tl = bins_with_step(&it, XAxis::Time, ZAxis::None, 80, None, fixed);
            assert!(tl.bins.len() <= MAX_BINS + 1, "{fixed:?}: {} bins", tl.bins.len());
            assert_eq!(tl.bins.iter().map(|b| b.total).sum::<u32>(), 4);
        }
        // An absurd request for bins is clamped as well.
        let tl = bins(&it, XAxis::Time, ZAxis::None, usize::MAX);
        assert!(tl.bins.len() <= MAX_BINS + 1);
        // Garbage timestamps far outside any real date do not blow the grid up.
        let wild: Vec<CaptureInfo> = [-100_000_000_000_000i64, 100_000_000_000_000, 0].iter().map(|t| cap(100.0, *t)).collect();
        let tl = bins_with_step(&items(&wild), XAxis::Time, ZAxis::None, 80, None, Some(1.0));
        assert!(tl.bins.len() <= MAX_BINS + 1, "{} bins", tl.bins.len());
    }

    fn sc_cap(iso: f32, ev_aperture: f32, model: &str) -> CaptureInfo {
        CaptureInfo { iso: Some(iso), shutter_s: Some(1.0 / 125.0), aperture: Some(ev_aperture), model: Some(model.into()), ..CaptureInfo::default() }
    }

    const GRID: ScatterGrid = ScatterGrid { width_px: 800.0, height_px: 160.0 };

    #[test]
    fn scatter_groups_by_cell_and_key_and_counts_missing() {
        let caps = vec![
            sc_cap(100.0, 8.0, "A"),
            sc_cap(100.0, 8.0, "A"),
            sc_cap(100.0, 8.0, "B"),
            sc_cap(3200.0, 2.8, "A"),
            // No aperture: no EV, so missing on a Y = EV chart.
            CaptureInfo { iso: Some(400.0), model: Some("A".into()), ..CaptureInfo::default() },
            CaptureInfo::default(),
        ];
        let it = items(&caps);
        let sc = scatter(&it, &[], (XAxis::Iso, XAxis::Ev), ZAxis::Camera, (f64::NAN, f64::NAN), GRID);
        assert_eq!((sc.used, sc.missing), (4, 2));
        assert_eq!(sc.bubbles.iter().map(|b| b.count).sum::<u32>(), 4);
        // Two cameras at the same point: two bubbles (colour = key); the A one holds 2 images and is the largest.
        assert_eq!(sc.bubbles.len(), 3);
        assert_eq!(sc.max_count, 2);
        let big = &sc.bubbles[0];
        assert_eq!((big.count, sc.z_keys[big.z].as_str()), (2, "A"));
        assert_eq!(sc.z_totals.iter().sum::<u32>(), 4);
        // Log X (ISO): the 100 and 3200 bubbles sit at the two ends; higher EV is higher up.
        let low = sc.bubbles.iter().find(|b| b.count == 1 && sc.z_keys[b.z] == "A").unwrap();
        assert!(big.fx < 0.1 && low.fx > 0.9, "{} {}", big.fx, low.fx);
        assert!(big.fy > low.fy);
        // The bubble's images are exactly the ones counted, and the text names both ranges and the key.
        assert_eq!(ids_in_bubble(&it, &[], &sc, big), vec![ImageId(1), ImageId(2)]);
        assert_eq!(ids_in_bubble(&it, &[], &sc, low), vec![ImageId(4)]);
        let text = bubble_text(&sc, big);
        assert!(text.starts_with("2 images · X: ISO 100 · Y: ") && text.ends_with(" EV · A"), "{text}");
        // A box over everything picks every drawn image; a hidden key is left out.
        let all = ids_in_scatter(&it, &[], &sc, (sc.x.t0, sc.x.t1), (sc.y.t0, sc.y.t1), None, &[]);
        assert_eq!(all, vec![ImageId(1), ImageId(2), ImageId(3), ImageId(4)]);
        let no_b = ids_in_scatter(&it, &[], &sc, (sc.x.t0, sc.x.t1), (sc.y.t0, sc.y.t1), None, &["B".to_owned()]);
        assert_eq!(no_b, vec![ImageId(1), ImageId(2), ImageId(4)]);
        // A box around the low-ISO corner only.
        let corner = ids_in_scatter(&it, &[], &sc, (sc.x.t0, sc.x.at(0.5)), (sc.y.t0, sc.y.t1), None, &[]);
        assert_eq!(corner, vec![ImageId(1), ImageId(2), ImageId(3)]);
    }

    #[test]
    fn scatter_hit_testing_finds_the_bubble_under_the_pointer() {
        let caps = vec![sc_cap(100.0, 8.0, "A"), sc_cap(100.0, 8.0, "A"), sc_cap(3200.0, 2.8, "A")];
        let sc = scatter(&items(&caps), &[], (XAxis::Iso, XAxis::Ev), ZAxis::None, (f64::NAN, f64::NAN), GRID);
        let size = (800.0, 160.0);
        for (i, b) in sc.bubbles.iter().enumerate() {
            let centre = (b.fx * size.0, (1.0 - b.fy) * size.1);
            assert_eq!(bubble_at(&sc.bubbles, sc.max_count, centre, size), Some(i));
        }
        assert_eq!(bubble_at(&sc.bubbles, sc.max_count, (400.0, 80.0), size), None);
    }

    #[test]
    fn bubble_area_grows_with_the_count() {
        let max = 18.0;
        assert_eq!(bubble_radius(1, 100, max), BUBBLE_MIN_PX);
        assert_eq!(bubble_radius(100, 100, max), max);
        // Area ~ count: 4x the images (above the one-image minimum) = 2x the extra radius.
        let r = |n| bubble_radius(n, 101, max) - BUBBLE_MIN_PX;
        assert!((r(101) / r(26) - 2.0).abs() < 1e-9);
        assert!(bubble_radius(50, 100, max) < bubble_radius(51, 100, max));
        // All bubbles of one image: one size, visible.
        assert!(bubble_radius(1, 1, max) >= BUBBLE_MIN_PX);
        assert!((5.0..=18.0).contains(&bubble_max_px(20.0)) && (5.0..=18.0).contains(&bubble_max_px(900.0)));
    }

    #[test]
    fn scatter_caps_the_number_of_bubbles() {
        // 6000 images spread over a 100 x 60 grid of distinct points, 3 keys.
        let caps: Vec<CaptureInfo> = (0..6000)
            .map(|i| CaptureInfo {
                brightness: Some((i % 100) as f32),
                saturation: Some(((i / 100) % 60) as f32),
                model: Some(["A", "B", "C"][i % 3].into()),
                ..CaptureInfo::default()
            })
            .collect();
        let grid = ScatterGrid { width_px: 2400.0, height_px: 600.0 };
        let sc = scatter(&items(&caps), &[], (XAxis::Brightness, XAxis::Saturation), ZAxis::Camera, (f64::NAN, f64::NAN), grid);
        assert!(sc.bubbles.len() <= MAX_BUBBLES, "{} bubbles", sc.bubbles.len());
        assert_eq!(sc.bubbles.iter().map(|b| u64::from(b.count)).sum::<u64>(), 6000);
        assert_eq!(sc.used, 6000);
        // Sorted largest first (small bubbles drawn on top).
        assert!(sc.bubbles.windows(2).all(|w| w[0].count >= w[1].count));
    }

    #[test]
    fn scatter_with_time_on_x_uses_the_view_and_log_y() {
        let caps: Vec<CaptureInfo> = (0..10).map(|i| cap(if i < 5 { 100.0 } else { 6400.0 }, 1_700_000_000 + i * 600)).collect();
        let it = items(&caps);
        // Only the first half of the shoot is in view: the rest is not drawn (and not missing either).
        let view = (1_700_000_000.0 - 10.0, 1_700_000_000.0 + 2700.0);
        let sc = scatter(&it, &[], (XAxis::Time, XAxis::Iso), ZAxis::None, view, GRID);
        assert_eq!((sc.used, sc.missing), (5, 0));
        assert_eq!((sc.x.t0, sc.x.t1), view);
        // Y keeps the scale of every image (ISO 100 .. 6400, log), so zooming along X does not rescale Y.
        assert!(sc.y.t0 < 100f64.ln() && sc.y.t1 > 6400f64.ln());
        assert!(sc.y.ticks.len() <= SCATTER_TICKS && sc.y.ticks.iter().any(|t| t.label == "400" || t.label == "800"));
        assert!(!sc.x.ticks.is_empty());
        // The ISO 100 images sit low (the axis reaches down to the ISO 50 label below them).
        assert!(sc.bubbles.iter().all(|b| b.fy < 0.2), "{:?}", sc.bubbles.iter().map(|b| b.fy).collect::<Vec<_>>());
        // Empty input: no bubbles, no panic.
        let none = scatter(&[], &[], (XAxis::Time, XAxis::Iso), ZAxis::None, (f64::NAN, f64::NAN), GRID);
        assert!(none.bubbles.is_empty() && none.used == 0);
    }

    #[test]
    fn style_index_and_cells() {
        assert_eq!(Style::from_index(1), Style::Lanes);
        assert_eq!(Style::from_index(2), Style::Stacked, "the old Scatter index is no style any more");
        assert_eq!(Style::from_index(9), Style::Stacked);
    }

    /// The pixel row of transformed value `t` on a plot `h` px high, as the Slint side draws a Y tick line / label
    /// centre (`(1 - frac) * h`) and a bubble centre (`b.y * h`, `b.y = 1 - fy`).
    fn tick_px(sc: &Scatter, label: &str, h: f64) -> f64 {
        let t = sc.y.ticks.iter().find(|t| t.label == label).unwrap_or_else(|| panic!("no tick {label}: {:?}", sc.y.ticks));
        (1.0 - f64::from(t.frac)) * h
    }

    /// #161: a bubble of value v sits on the Y tick of v (within 0.5 px), for log and linear axes; the reported
    /// "ISO 200 reads ~150" came from labels drawn above their grid line (fixed in ui/timeline.slint, where the
    /// label is now centred on the line) on top of the same mapping tested here.
    #[test]
    fn a_bubble_sits_on_the_y_tick_of_its_value() {
        let h = 160.0;
        // X = Y = ISO (as in the report) is moved off X by the views, but the mapping must hold for it too.
        let caps: Vec<CaptureInfo> = [100.0f32, 200.0, 400.0, 800.0, 1600.0, 3200.0, 6400.0, 16000.0].iter().map(|i| CaptureInfo { iso: Some(*i), shutter_s: Some(1.0 / 250.0), ..CaptureInfo::default() }).collect();
        for axes in [(XAxis::Iso, XAxis::Iso), (XAxis::Shutter, XAxis::Iso)] {
            let sc = scatter(&items(&caps), &[], axes, ZAxis::None, (f64::NAN, f64::NAN), ScatterGrid { width_px: 800.0, height_px: h });
            for t in &sc.y.ticks {
                let v: f64 = t.label.parse().unwrap();
                let Some(b) = sc.bubbles.iter().find(|b| (b.ys.0.exp() - v).abs() < 1e-3) else { continue };
                let bubble_px = (1.0 - b.fy) * h;
                assert!((bubble_px - tick_px(&sc, &t.label, h)).abs() <= 0.5, "ISO {v}: bubble {bubble_px} tick {}", tick_px(&sc, &t.label, h));
            }
            // The ISO 200 bubble is checked explicitly (ISO 200 is a tick whenever ticks are thinned to every stop).
            let b200 = sc.bubbles.iter().find(|b| (b.ys.0.exp() - 200.0).abs() < 1e-3).unwrap();
            let px200 = (1.0 - sc.y.frac(200f64.ln())) * h;
            assert!(((1.0 - b200.fy) * h - px200).abs() <= 0.5);
        }
        // A linear axis (brightness).
        let caps: Vec<CaptureInfo> = (0..=10).map(|i| CaptureInfo { brightness: Some(i as f32 * 10.0), iso: Some(100.0), ..CaptureInfo::default() }).collect();
        let sc = scatter(&items(&caps), &[], (XAxis::Iso, XAxis::Brightness), ZAxis::None, (f64::NAN, f64::NAN), ScatterGrid { width_px: 800.0, height_px: h });
        for t in &sc.y.ticks {
            let v: f64 = t.label.parse().unwrap();
            if let Some(b) = sc.bubbles.iter().find(|b| (b.ys.0 - v).abs() < 1e-6 && b.count == 1) {
                assert!(((1.0 - b.fy) * h - tick_px(&sc, &t.label, h)).abs() <= 0.5, "brightness {v}");
            }
        }
    }

    /// #161: the Y domain covers the data (ISO 16000 lies inside the axis, and a tick at or above it is in range)
    /// and X and Y use the same tick rule (ISO gets the same steps on either axis of the same length).
    #[test]
    fn y_domain_covers_the_data_and_both_axes_share_the_tick_rule() {
        let caps: Vec<CaptureInfo> = [200.0f32, 400.0, 1600.0, 16000.0].iter().map(|i| CaptureInfo { iso: Some(*i), aperture: Some(4.0), shutter_s: Some(0.01), ..CaptureInfo::default() }).collect();
        let sc = scatter(&items(&caps), &[], (XAxis::Shutter, XAxis::Iso), ZAxis::None, (f64::NAN, f64::NAN), ScatterGrid { width_px: 400.0, height_px: 400.0 });
        assert!(sc.y.t1 >= 16000f64.ln() && sc.y.t0 <= 200f64.ln());
        // Every bubble inside the plot, none clamped onto the edge.
        assert!(sc.bubbles.iter().all(|b| b.fy > 0.0 && b.fy < 1.0));
        // The top label is at or beyond the data (no "12800" as the highest label under 16000).
        let top: f64 = sc.y.ticks.last().unwrap().label.parse().unwrap();
        assert!(top >= 12800.0);
        assert!(sc.y.ticks.iter().all(|t| (0.0..=1.0).contains(&t.frac)));
        // Same rule on both axes: ISO on X and on Y of the same length and range gets the same ticks.
        let on_x = scatter_ticks(XAxis::Iso, sc.y.t0, sc.y.t1, 400.0);
        assert_eq!(on_x, sc.y.ticks);
        // A short axis has fewer ticks, a long one at most SCATTER_TICKS.
        assert!(scatter_ticks(XAxis::Iso, sc.y.t0, sc.y.t1, 40.0).len() <= 2);
        assert!(scatter_ticks(XAxis::Iso, 25f64.ln(), 102400f64.ln(), 4000.0).len() <= SCATTER_TICKS);
    }

    /// #161: the default Scatter Y is never the X axis.
    #[test]
    fn default_y_differs_from_x() {
        for x in X_AXES {
            assert_ne!(default_y(x), x, "{x:?}");
        }
        assert_eq!(default_y(XAxis::Iso), XAxis::Shutter);
        assert_eq!(default_y(XAxis::Time), XAxis::Iso);
        // The Y picker: Images first, then every X axis; headers are not selectable; rows round-trip.
        assert_eq!(y_from_menu(0), Some(ScatterY::Images));
        assert_eq!(y_from_menu(1), None, "the Capture header");
        for x in X_AXES {
            assert_eq!(y_from_menu(y_menu_row(ScatterY::Axis(x))), Some(ScatterY::Axis(x)));
        }
        assert_eq!(y_menu_row(ScatterY::Images), 0);
        assert_eq!(y_from_menu(Y_MENU_LEN), None);
    }

    /// #161: chips and hover lines show the axis' display values, not raw floats.
    #[test]
    fn chip_values_are_rounded_to_the_axis_display_values() {
        assert_eq!(XAxis::Iso.fmt_range(196.37, 200.34), "ISO 200");
        assert_eq!(XAxis::Iso.fmt_range(148.41, 244.69), "ISO 160 – 250");
        assert_eq!(XAxis::Shutter.fmt_range(0.0041, 0.0162), "1/250 – 1/60");
        assert_eq!(XAxis::Shutter.fmt_display(1.03), "1s");
        assert_eq!(XAxis::Aperture.fmt_range(3.93, 5.71), "f/4 – f/5.6");
        assert_eq!(XAxis::Ev.fmt_range(9.96, 12.04), "10.0 EV – 12.0 EV");
        assert_eq!(XAxis::Ev.fmt_display(-0.04), "0.0 EV");
        assert_eq!(XAxis::Kelvin.fmt_display(5212.7), "5213 K");
        assert_eq!(XAxis::Brightness.fmt_range(10.0, 42.5), "Brightness 10 – 42.5");
        // A Scatter selection names both axes.
        let caps = vec![sc_cap(200.0, 4.0, "A"), sc_cap(400.0, 5.6, "A")];
        let sc = scatter(&items(&caps), &[], (XAxis::Iso, XAxis::Aperture), ZAxis::None, (f64::NAN, f64::NAN), GRID);
        let label = xy_label(&sc, (196.37f64.ln(), 200.34f64.ln()), (3.93f64.ln(), 4.1f64.ln()));
        assert_eq!(label, "X: ISO 200 · Y: f/4");
        let label = xy_label(&sc, (196.37f64.ln(), 410.0f64.ln()), (3.9f64.ln(), 5.7f64.ln()));
        assert_eq!(label, "X: ISO 200 – 400 · Y: f/4 – f/5.6");
        assert_eq!(filter_chip("Scatter", 12, &label), "Scatter: 12 images · X: ISO 200 – 400 · Y: f/4 – f/5.6");
        assert_eq!(filter_chip("Timeline", 1, "10:00 – 11:00"), "Timeline: 1 image · 10:00 – 11:00");
    }

    /// #161: Y = Images is a histogram of X with automatic bins (at least HIST_BAR_PX wide), every image counted
    /// once, split by the colour breakdown.
    #[test]
    fn images_histogram_bins_are_automatic_and_count_every_image() {
        let caps: Vec<CaptureInfo> = (0..200u32).map(|i| CaptureInfo { brightness: Some((i % 100) as f32), raw: Some(i.is_multiple_of(2)), ..CaptureInfo::default() }).collect();
        let it = items(&caps);
        for width in [120.0, 600.0, 1800.0] {
            let probe = bins(&it, XAxis::Brightness, ZAxis::None, 10);
            let range = (probe.t0, probe.t1);
            let step = histogram_step(XAxis::Brightness, range, width).unwrap();
            let tl = bins_z(&it, &[], XAxis::Brightness, ZAxis::FileType, 10, Some(range), Some(step));
            assert_eq!(tl.bins.iter().map(|b| b.total).sum::<u32>(), 200);
            assert_eq!(tl.z_keys.len(), 2);
            // Inner bins are at least HIST_BAR_PX wide on this plot.
            let span = tl.t1 - tl.t0;
            for b in &tl.bins[1..tl.bins.len().saturating_sub(1)] {
                assert!((b.hi - b.lo) / span * width >= HIST_BAR_PX * (1.0 - 1e-6), "w {width}: {} .. {}", b.lo, b.hi);
            }
        }
    }
}
