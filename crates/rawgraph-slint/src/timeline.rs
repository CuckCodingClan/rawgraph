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
}

pub const X_AXES: [XAxis; 11] = [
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
];

impl XAxis {
    pub fn from_index(i: usize) -> XAxis {
        X_AXES.get(i).copied().unwrap_or(XAxis::Time)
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
            XAxis::Iso | XAxis::Tint => fmt_num(v),
        }
    }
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
            } else if k.starts_with('★') {
                Some(k.chars().count() as f64)
            } else {
                None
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
            ZAxis::Rating => match s.rating {
                0 => "Unrated".to_owned(),
                n => "★".repeat(usize::from(n.min(5))),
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

/// How the breakdown is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Stacked,
    Lanes,
    Heatmap,
}

impl Style {
    pub fn from_index(i: usize) -> Style {
        match i {
            1 => Style::Lanes,
            2 => Style::Heatmap,
            _ => Style::Stacked,
        }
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

    /// The bin that holds the value `v`.
    pub fn bin_of(&self, v: f64) -> usize {
        let n = self.bins.len().max(1);
        let f = (self.tf(v) - self.t0) / (self.t1 - self.t0);
        ((f * n as f64).floor().max(0.0) as usize).min(n - 1)
    }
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

pub fn bins_with_step(items: &[(ImageId, &CaptureInfo)], x: XAxis, z: ZAxis, n_bins: usize, view: Option<(f64, f64)>, fixed: Option<f64>) -> Timeline {
    bins_z(items, &[], x, z, n_bins, view, fixed)
}

/// Like `bins_with_step`; `zs[i]` describes `items[i]` for the breakdown (missing entries: capture data only).
pub fn bins_z(items: &[(ImageId, &CaptureInfo)], zs: &[ZSource], x: XAxis, z: ZAxis, n_bins: usize, view: Option<(f64, f64)>, fixed: Option<f64>) -> Timeline {
    let n = n_bins.max(1);
    let log = x.is_log();
    let mut pts: Vec<(ImageId, f64, String)> = Vec::new();
    let mut missing = 0;
    for (i, (id, cap)) in items.iter().enumerate() {
        match x.value(cap) {
            Some(v) => pts.push((*id, v, zs.get(i).map_or_else(|| z.key(&ZSource::from_cap(cap)), |s| z.key(s)))),
            None => missing += 1,
        }
    }
    let mut tl = Timeline { x, z, bins: Vec::new(), z_keys: Vec::new(), z_totals: Vec::new(), ticks: Vec::new(), t0: 0.0, t1: 1.0, used: pts.len(), missing, max_total: 0 };
    if pts.is_empty() {
        return tl;
    }
    let (mut t0, mut t1) = (f64::MAX, f64::MIN);
    for (_, v, _) in &pts {
        let t = tl.tf(*v);
        t0 = t0.min(t);
        t1 = t1.max(t);
    }
    if t1 - t0 < 1e-9 {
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
    if let Some((lo, hi)) = view.filter(|(lo, hi)| lo.is_finite() && hi.is_finite() && hi > lo) {
        t0 = lo;
        t1 = hi;
    }
    // Snap both edges to a nice step. Include the maximum even when it lies
    // exactly on a boundary, so all bins are half-open and selection agrees.
    let raw = (t1 - t0) / n as f64;
    let step = fixed.map(|s| bin_step(x, s.max((t1 - t0) / 4998.0))).unwrap_or_else(|| bin_step(x, raw));
    t0 = (t0 / step).floor() * step;
    t1 = ((t1 / step).floor() + 1.0) * step;
    let n = ((t1 - t0) / step).round().max(1.0) as usize;
    tl.t0 = t0;
    tl.t1 = t1;

    // Breakdown keys: the most frequent ones, the rest merged.
    let mut freq: HashMap<&str, u32> = HashMap::new();
    for (_, _, k) in &pts {
        *freq.entry(k.as_str()).or_default() += 1;
    }
    let mut sorted: Vec<(&str, u32)> = freq.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let mut keys: Vec<String> = sorted.iter().take(MAX_Z).map(|(k, _)| (*k).to_owned()).collect();
    z.order_keys(&mut keys);
    let other = (sorted.len() > MAX_Z).then(|| {
        keys.push("Other".to_owned());
        keys.len() - 1
    });
    let index: HashMap<String, usize> = keys.iter().enumerate().map(|(i, k)| (k.clone(), i)).collect();

    let inv = |t: f64| if log { t.exp() } else { t };
    let width = (t1 - t0) / n as f64;
    let mut out: Vec<Bin> = (0..n)
        .map(|i| Bin { lo: inv(t0 + i as f64 * width), hi: inv(t0 + (i + 1) as f64 * width), counts: vec![0; keys.len()], total: 0, first: None })
        .collect();
    let mut first_v: Vec<f64> = vec![f64::MAX; n];
    let mut z_totals = vec![0u32; keys.len()];
    for (id, v, k) in &pts {
        if tl.tf(*v) < t0 || tl.tf(*v) >= t1 { continue; }
        // `tl.bins` is populated only after this loop; use the requested bin count.
        let fraction = (tl.tf(*v) - t0) / (t1 - t0);
        let b = ((fraction * n as f64).floor().max(0.0) as usize).min(n - 1);
        let zi = index.get(k).copied().or(other).unwrap_or(0);
        out[b].counts[zi] += 1;
        out[b].total += 1;
        z_totals[zi] += 1;
        if *v < first_v[b] || (*v == first_v[b] && out[b].first.is_some_and(|f| id.0 < f.0)) {
            first_v[b] = *v;
            out[b].first = Some(*id);
        }
    }
    tl.max_total = out.iter().map(|b| b.total).max().unwrap_or(0);
    tl.bins = out;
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

/// Piecewise-linear mapping of bin coordinates to display coordinates.
/// Long runs of empty bins occupy the width of two ordinary bins.
#[derive(Clone, Debug)]
pub struct GapMap {
    edges: Vec<f64>,
    pub gaps: Vec<(usize, usize)>,
}

impl GapMap {
    pub fn new(tl: &Timeline, enabled: bool) -> Self {
        let n = tl.bins.len();
        let mut widths = vec![1.0; n];
        let mut gaps = Vec::new();
        let mut i = 0;
        while i < n {
            if tl.bins[i].total != 0 { i += 1; continue; }
            let start = i;
            while i < n && tl.bins[i].total == 0 { i += 1; }
            if enabled && tl.x == XAxis::Time && i - start > 10 {
                for width in &mut widths[start..i] { *width = 2.0 / (i - start) as f64; }
                gaps.push((start, i));
            }
        }
        let mut edges = vec![0.0];
        for width in widths { edges.push(edges.last().copied().unwrap_or(0.0) + width); }
        let total = edges.last().copied().unwrap_or(0.0).max(1.0);
        for edge in &mut edges { *edge /= total; }
        Self { edges, gaps }
    }

    pub fn x(&self, bin_position: f64) -> f64 {
        let n = self.edges.len() - 1;
        let p = bin_position.clamp(0.0, n as f64);
        let i = (p.floor() as usize).min(n.saturating_sub(1));
        if n == 0 { return 0.0; }
        self.edges[i] + (self.edges[i + 1] - self.edges[i]) * (p - i as f64)
    }

    pub fn position(&self, x: f64) -> f64 {
        let n = self.edges.len() - 1;
        if n == 0 { return 0.0; }
        let x = x.clamp(0.0, 1.0);
        let i = self.edges.partition_point(|edge| *edge <= x).saturating_sub(1).min(n - 1);
        i as f64 + (x - self.edges[i]) / (self.edges[i + 1] - self.edges[i])
    }
}

/// Map labelled ticks through the same compressed bin coordinates as the bars.
pub fn mapped_ticks(tl: &Timeline, map: &GapMap) -> Vec<Tick> {
    let n = tl.bins.len();
    let mut previous_day = None;
    tl.ticks.iter().filter_map(|tick| {
        let position = f64::from(tick.frac) * n as f64;
        if map.gaps.iter().any(|&(a, b)| position > a as f64 + 1e-5 && position < b as f64 - 1e-5) {
            return None;
        }
        let mut label = tick.label.clone();
        if tl.x == XAxis::Time {
            let value = tl.t0 + f64::from(tick.frac) * (tl.t1 - tl.t0);
            let day = (value as i64).div_euclid(86400);
            if previous_day.is_some_and(|previous| previous != day) {
                let (_, month, date, _, _) = civil(value as i64);
                label = format!("{month:02}-{date:02} {label}");
            }
            previous_day = Some(day);
        }
        Some(Tick { frac: map.x(position) as f32, label })
    }).collect()
}

pub fn gap_duration(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    if seconds >= 86400 { format!("{} d {} h", seconds / 86400, seconds % 86400 / 3600) }
    else if seconds >= 3600 { format!("{} h {} min", seconds / 3600, seconds % 3600 / 60) }
    else if seconds >= 60 { format!("{} min", seconds / 60) }
    else { format!("{} s", seconds) }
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

/// Text of the data range of bins `a..=b`.
pub fn range_label(tl: &Timeline, a: usize, b: usize) -> String {
    let (a, b) = (a.min(b), a.max(b));
    match (tl.bins.get(a), tl.bins.get(b)) {
        (Some(first), Some(last)) => format!("{} – {}", tl.x.fmt(first.lo), tl.x.fmt(last.hi)),
        _ => String::new(),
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
    /// 1.0 for bars, 0.15..=1.0 for heatmap cells.
    pub intensity: f32,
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
                    out.push(Cell { x: i as f32 / nf, y: 1.0 - cum as f32 / max, w, h: c as f32 / max, z: k, bin: i, intensity: 1.0 });
                }
            }
        }
        Style::Lanes => {
            let lane = 1.0 / kz as f32;
            for k in 0..kz {
                let max = tl.bins.iter().map(|b| b.counts[k]).max().unwrap_or(0).max(1) as f32;
                for (i, b) in tl.bins.iter().enumerate() {
                    let c = b.counts[k];
                    if c == 0 {
                        continue;
                    }
                    let h = c as f32 / max * lane;
                    out.push(Cell { x: i as f32 / nf, y: (k + 1) as f32 * lane - h, w, h, z: k, bin: i, intensity: 1.0 });
                }
            }
        }
        Style::Heatmap => {
            let lane = 1.0 / kz as f32;
            let max = tl.bins.iter().flat_map(|b| b.counts.iter().copied()).max().unwrap_or(0).max(1) as f32;
            for (i, b) in tl.bins.iter().enumerate() {
                for (k, &c) in b.counts.iter().enumerate() {
                    if c == 0 {
                        continue;
                    }
                    out.push(Cell { x: i as f32 / nf, y: k as f32 * lane, w, h: lane, z: k, bin: i, intensity: (0.15 + 0.85 * c as f32 / max).min(1.0) });
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------- ticks

fn ticks(tl: &Timeline) -> Vec<Tick> {
    let log = tl.x.is_log();
    let inv = |t: f64| if log { t.exp() } else { t };
    let (lo, hi) = (inv(tl.t0), inv(tl.t1));
    let frac = |v: f64| ((tl.tf(v) - tl.t0) / (tl.t1 - tl.t0)) as f32;
    let values: Vec<f64> = match tl.x {
        XAxis::Time => time_ticks(lo, hi),
        XAxis::Iso => thin(standard(&[25.0, 50.0, 100.0, 200.0, 400.0, 800.0, 1600.0, 3200.0, 6400.0, 12800.0, 25600.0, 51200.0, 102400.0], lo, hi)),
        XAxis::Aperture => thin(standard(&[0.7, 1.0, 1.4, 2.0, 2.8, 4.0, 5.6, 8.0, 11.0, 16.0, 22.0, 32.0, 45.0, 64.0], lo, hi)),
        XAxis::Shutter => thin(standard(
            &[
                1.0 / 8000.0, 1.0 / 4000.0, 1.0 / 2000.0, 1.0 / 1000.0, 1.0 / 500.0, 1.0 / 250.0, 1.0 / 125.0, 1.0 / 60.0, 1.0 / 30.0, 1.0 / 15.0, 1.0 / 8.0,
                1.0 / 4.0, 0.5, 1.0, 2.0, 4.0, 8.0, 15.0, 30.0, 60.0,
            ],
            lo,
            hi,
        )),
        _ => linear_ticks(lo, hi, 6),
    };
    let values = if values.is_empty() { vec![lo, hi] } else { values };
    values
        .into_iter()
        .map(|v| {
            let label = if tl.x == XAxis::Time { time_label(v as i64, time_step(hi - lo)) } else { tl.x.fmt(v) };
            Tick { frac: frac(v).clamp(0.0, 1.0), label }
        })
        .collect()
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

fn bin_step(x: XAxis, raw: f64) -> f64 {
    if x == XAxis::Time {
        const STEPS: [f64; 17] = [1.0, 10.0, 60.0, 120.0, 300.0, 900.0, 1800.0, 3600.0, 7200.0, 10800.0, 21600.0, 43200.0, 86400.0, 604800.0, 2592000.0, 7776000.0, 31536000.0];
        STEPS.iter().copied().find(|step| *step >= raw).unwrap_or_else(|| nice_step(raw))
    } else {
        nice_step(raw)
    }
}

fn nice_step(raw: f64) -> f64 {
    let mag = 10f64.powf(raw.log10().floor());
    let r = raw / mag;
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
    fn gap_map_round_trip_and_hit() {
        let caps = vec![cap(100.0, 1000), cap(100.0, 10000)];
        let tl = bins(&items(&caps), XAxis::Time, ZAxis::None, 100);
        let map = GapMap::new(&tl, true);
        assert!(!map.gaps.is_empty());
        for p in [0.0, 1.5, 20.25, tl.bins.len() as f64] {
            assert!((map.position(map.x(p)) - p).abs() < 1e-8);
        }
        let p = tl.bin_of(10000.0) as f64 + 0.5;
        assert_eq!(map.position(map.x(p)).floor() as usize, tl.bin_of(10000.0));
    }

    #[test]
    fn mapped_ticks_align_with_bins_and_skip_gaps() {
        let caps = vec![cap(100.0, 1000), cap(100.0, 10000)];
        let mut tl = bins(&items(&caps), XAxis::Time, ZAxis::None, 100);
        let map = GapMap::new(&tl, true);
        let (a, b) = map.gaps[0];
        let n = tl.bins.len() as f32;
        tl.ticks = vec![Tick { frac: a as f32 / n, label: "edge".into() }, Tick { frac: (a + b) as f32 / (2.0 * n), label: "gap".into() }];
        let ticks = mapped_ticks(&tl, &map);
        assert_eq!(ticks.len(), 1);
        assert!((f64::from(ticks[0].frac) - map.x(a as f64)).abs() < 1e-6);
    }

    #[test]
    fn extent_snaps_to_nice_time_boundaries() {
        let caps = vec![cap(100.0, 1001), cap(100.0, 1599)];
        let tl = bins(&items(&caps), XAxis::Time, ZAxis::None, 10);
        assert_eq!(tl.bins[0].lo, 960.0);
        assert_eq!(tl.bins[0].hi, 1020.0);
        assert!(tl.t1 > 1599.0 && tl.t1 < 1660.0);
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
        let heat = cells(&tl, Style::Heatmap);
        assert!(heat.iter().all(|c| c.intensity >= 0.15 && c.intensity <= 1.0));
        assert!(cells(&bins(&[], XAxis::Time, ZAxis::None, 5), Style::Stacked).is_empty());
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
        assert_eq!(ZAxis::Rating.key(&s), "★★★");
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
        let mut stars = vec!["★★★".to_owned(), "Unrated".to_owned(), "★".to_owned()];
        ZAxis::Rating.order_keys(&mut stars);
        assert_eq!(stars, vec!["Unrated", "★", "★★★"]);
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
        assert_eq!(tl.z_keys, vec!["Unrated", "★★★★★"]);
        assert_eq!(tl.z_totals, vec![2, 1]);
    }
}
