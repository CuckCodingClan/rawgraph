//! The per-field edits of Metadata nodes applied to the metadata an export writes.
//!
//! The full writer accepts IPTC and XMP edits in addition to typed EXIF. The reduced
//! writer and keyword-only XMP behavior remain available for legacy export paths.

use std::collections::BTreeMap;
use std::path::Path;

use rawgraph_core::{resolve_tokens_with, FieldEdit, MetaEdits, MetaKey};

use crate::meta::{exposure_rational, tenth_rational, ExportMetadata, GpsInfo};

/// The fields the reduced export writer can write: (what it writes, the Metadata node field names that reach it).
/// EXIF names are matched ignoring case, in any group that starts with `EXIF`; `ISO` is also accepted.
pub const WRITABLE_FIELDS: &[(&str, &[&str])] = &[
    ("Make", &["Make"]),
    ("Model", &["Model"]),
    ("Lens", &["LensModel"]),
    ("ISO", &["PhotographicSensitivity", "ISOSpeedRatings", "ISO"]),
    ("Exposure time", &["ExposureTime"]),
    ("F-number", &["FNumber"]),
    ("Focal length", &["FocalLength"]),
    ("Capture date", &["DateTimeOriginal"]),
    ("Artist", &["Artist"]),
    ("Copyright", &["Copyright"]),
    ("Software", &["Software"]),
    ("Description", &["ImageDescription"]),
    ("GPS latitude / longitude", &["GPSLatitude", "GPSLatitudeRef", "GPSLongitude", "GPSLongitudeRef"]),
    ("GPS altitude", &["GPSAltitude", "GPSAltitudeRef"]),
    ("Keywords (XMP dc:subject, lr:hierarchicalSubject)", &["IPTC: Keywords", "XMP: any property path containing dc:subject"]),
];

/// What happens to fields outside [`WRITABLE_FIELDS`].
pub const UNWRITABLE_NOTE: &str = "Other fields are not written: excluding them is already the case, a value set on them is ignored";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Field {
    Make,
    Model,
    Lens,
    Iso,
    Exposure,
    FNumber,
    Focal,
    Date,
    Artist,
    Copyright,
    Software,
    Description,
    Latitude,
    Longitude,
    /// Latitude / longitude reference: derived from the signed position, so it cannot be set alone.
    GpsRef,
    Altitude,
    Keywords,
}

fn classify(key: &MetaKey) -> Option<Field> {
    let group = key.group.to_ascii_uppercase();
    let name = key.name.as_str();
    if group.starts_with("EXIF") {
        let n = name.to_ascii_lowercase();
        return Some(match n.as_str() {
            "make" => Field::Make,
            "model" => Field::Model,
            "lensmodel" => Field::Lens,
            "photographicsensitivity" | "isospeedratings" | "iso" => Field::Iso,
            "exposuretime" => Field::Exposure,
            "fnumber" => Field::FNumber,
            "focallength" => Field::Focal,
            "datetimeoriginal" => Field::Date,
            "artist" => Field::Artist,
            "copyright" => Field::Copyright,
            "software" => Field::Software,
            "imagedescription" => Field::Description,
            "gpslatitude" => Field::Latitude,
            "gpslongitude" => Field::Longitude,
            "gpslatituderef" | "gpslongituderef" => Field::GpsRef,
            "gpsaltitude" | "gpsaltituderef" => Field::Altitude,
            _ => return None,
        });
    }
    if group.starts_with("IPTC") {
        return matches!(name, "Keywords" | "Iptc.Keywords").then_some(Field::Keywords);
    }
    if group.contains("XMP") && name.split('/').any(|p| p.trim_start_matches('@') == "dc:subject") {
        return Some(Field::Keywords);
    }
    None
}

#[derive(Clone, Debug, PartialEq)]
enum Decision {
    Drop,
    Set(String),
}

fn rational(v: f32) -> Option<(u32, u32)> {
    if v.is_finite() && v > 0.0 && v.fract() == 0.0 && v < u32::MAX as f32 {
        Some((v as u32, 1))
    } else {
        tenth_rational(v)
    }
}

fn parse_exposure(t: &str) -> Option<(u32, u32)> {
    let t = t.trim().trim_end_matches('s').trim();
    if let Some((n, d)) = t.split_once('/') {
        let (n, d): (u32, u32) = (n.trim().parse().ok()?, d.trim().parse().ok()?);
        return (n != 0 && d != 0).then_some((n, d));
    }
    exposure_rational(t.parse::<f32>().ok()?)
}

fn parse_f_number(t: &str) -> Option<(u32, u32)> {
    let t = t.trim();
    let t = t.strip_prefix("f/").or_else(|| t.strip_prefix('f')).or_else(|| t.strip_prefix('F')).unwrap_or(t);
    tenth_rational(t.trim().parse::<f32>().ok()?)
}

fn parse_focal(t: &str) -> Option<(u32, u32)> {
    rational(t.trim().trim_end_matches("mm").trim().parse::<f32>().ok()?)
}

/// `YYYY:MM:DD HH:MM:SS`; `-` in the date and a `T` separator are accepted.
fn parse_date(t: &str) -> Option<String> {
    let b: Vec<char> = t.trim().chars().collect();
    if b.len() != 19 {
        return None;
    }
    let fixed: String = b.iter().enumerate().map(|(i, c)| if (i == 4 || i == 7) && *c == '-' { ':' } else if i == 10 && *c == 'T' { ' ' } else { *c }).collect();
    let ok = fixed.chars().enumerate().all(|(i, c)| match i {
        4 | 7 | 13 | 16 => c == ':',
        10 => c == ' ',
        _ => c.is_ascii_digit(),
    });
    ok.then_some(fixed)
}

/// Decimal degrees with an optional `°`, and `N`/`S`/`E`/`W` for the sign (south / west negative).
fn parse_degrees(t: &str, neg: char) -> Option<f64> {
    let t = t.trim();
    let negative = t.to_ascii_uppercase().contains(neg);
    let number: String = t.chars().take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+')).collect();
    let v: f64 = number.parse().ok()?;
    v.is_finite().then_some(if negative { -v.abs() } else { v })
}

fn parse_meters(t: &str) -> Option<f64> {
    let number: String = t.trim().chars().take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+')).collect();
    number.parse::<f64>().ok().filter(|v| v.is_finite())
}

pub(crate) fn parse_keywords(t: &str) -> Vec<String> {
    t.split([',', ';', '\n']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

fn text(t: &str) -> Option<String> {
    (!t.is_empty()).then(|| t.to_owned())
}

/// Applies the edits of the Metadata nodes upstream of an Export (nearest to the Export last) to `md`, the
/// metadata the source gives (software, keywords and everything else, nothing switched off). Untouched
/// fields stay; `Exclude` removes the field; `Set` replaces or adds it (a text that does not parse is left
/// out); strip all removes every writable field that has no `Set`. `{Model}`-style tokens of a `Set` text
/// are resolved against the fields of `source` (read only when a token is used) and `{filename}` /
/// `{name}`. Returns the metadata to write and the warnings (values that were not usable, `Set` on fields
/// the writer cannot write, see [`WRITABLE_FIELDS`]).
pub fn apply_meta_edits(md: ExportMetadata, edits: &[MetaEdits], source: &Path) -> (ExportMetadata, Vec<String>) {
    let mut md = md;
    let mut warnings = md.full.as_mut().map_or_else(Vec::new, |full| full.apply_edits(edits, source));
    let mut originals: Option<Vec<(MetaKey, String)>> = None;
    let extra = [
        ("filename".to_owned(), source.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()),
        ("name".to_owned(), source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()),
    ];
    if md.full.as_ref().is_some_and(|full| full.xmp.unreadable()) {
        warnings.push("Source XMP is not valid RDF/XML; original XMP was omitted".into());
    }
    let mut iptc_keywords_excluded = false;
    for e in edits {
        if let Some(full) = md.full.as_mut() {
            let mut resolve = |t: &str| {
                if t.contains('{') {
                    let o = originals.get_or_insert_with(|| crate::read_all_metadata(source));
                    resolve_tokens_with(t, o, &extra)
                } else {
                    t.to_owned()
                }
            };
            full.iptc.apply(e, &mut resolve, &mut warnings);
            full.xmp.apply(e, &mut resolve, &mut warnings);
            for (key, action) in &e.fields {
                if crate::full_iptc::is_keywords(key) {
                    iptc_keywords_excluded = matches!(action, FieldEdit::Exclude);
                }
            }
        }
        let mut decisions: BTreeMap<Field, Decision> = BTreeMap::new();
        let mut ignored: Vec<String> = Vec::new();
        for (key, edit) in &e.fields {
            if md.full.is_some() && (crate::full_exif::is_exif_key(key) || matches!(key.group.as_str(), "IPTC" | "XMP")) {
                continue;
            }
            match (classify(key), edit) {
                (Some(f), FieldEdit::Exclude) => {
                    decisions.entry(f).or_insert(Decision::Drop);
                }
                (Some(f), FieldEdit::Set(t)) => {
                    let t = if t.contains('{') {
                        let o = originals.get_or_insert_with(|| crate::read_all_metadata(source));
                        resolve_tokens_with(t, o, &extra)
                    } else {
                        t.clone()
                    };
                    decisions.insert(f, Decision::Set(t));
                }
                (None, FieldEdit::Set(_)) if matches!(key.name.as_str(), "DateTimeDigitized" | "DateTime") => {
                    // Written by the corrected capture time with the full writer only; the reduced one has no such field.
                }
                (None, FieldEdit::Set(_)) => ignored.push(key.name.clone()),
                (None, FieldEdit::Exclude) => {}
            }
        }
        if e.strip_all {
            use Field::*;
            for f in [Make, Model, Lens, Iso, Exposure, FNumber, Focal, Date, Artist, Copyright, Software, Description, Latitude, Longitude, GpsRef, Altitude, Keywords] {
                decisions.entry(f).or_insert(Decision::Drop);
            }
        }
        if !ignored.is_empty() {
            let shown: Vec<&str> = ignored.iter().take(5).map(String::as_str).collect();
            let more = if ignored.len() > 5 { format!(" and {} more", ignored.len() - 5) } else { String::new() };
            warnings.push(format!("{} metadata fields cannot be written and were left out: {}{more}", ignored.len(), shown.join(", ")));
        }
        let (mut lat, mut lon) = (None, None);
        for (f, d) in decisions {
            let bad = |what: &str, t: &str, w: &mut Vec<String>| w.push(format!("{what} \"{t}\" is not a usable value and was left out"));
            match d {
                Decision::Drop => match f {
                    Field::Make => md.make = None,
                    Field::Model => md.model = None,
                    Field::Lens => md.lens = None,
                    Field::Iso => md.iso = None,
                    Field::Exposure => md.exposure_time = None,
                    Field::FNumber => md.f_number = None,
                    Field::Focal => md.focal_length = None,
                    Field::Date => md.datetime_original = None,
                    Field::Artist => md.artist = None,
                    Field::Copyright => md.copyright = None,
                    Field::Software => md.software = Some(String::new()),
                    Field::Description => md.description = None,
                    Field::Latitude | Field::Longitude | Field::GpsRef => md.gps = None,
                    Field::Altitude => {
                        if let Some(g) = md.gps.as_mut() {
                            g.altitude_m = None;
                        }
                    }
                    Field::Keywords => md.keywords.clear(),
                },
                Decision::Set(t) => match f {
                    Field::Make => md.make = text(&t),
                    Field::Model => md.model = text(&t),
                    Field::Lens => md.lens = text(&t),
                    Field::Iso => match t.trim().parse::<u32>().ok().filter(|v| *v > 0) {
                        Some(v) => md.iso = Some(v),
                        None => bad("ISO", &t, &mut warnings),
                    },
                    Field::Exposure => match parse_exposure(&t) {
                        Some(v) => md.exposure_time = Some(v),
                        None => bad("Exposure time", &t, &mut warnings),
                    },
                    Field::FNumber => match parse_f_number(&t) {
                        Some(v) => md.f_number = Some(v),
                        None => bad("F-number", &t, &mut warnings),
                    },
                    Field::Focal => match parse_focal(&t) {
                        Some(v) => md.focal_length = Some(v),
                        None => bad("Focal length", &t, &mut warnings),
                    },
                    Field::Date => match parse_date(&t) {
                        Some(v) => md.datetime_original = Some(v),
                        None => bad("Capture date", &t, &mut warnings),
                    },
                    Field::Artist => md.artist = text(&t),
                    Field::Copyright => md.copyright = text(&t),
                    Field::Software => md.software = Some(t),
                    Field::Description => md.description = text(&t),
                    Field::Latitude => match parse_degrees(&t, 'S') {
                        Some(v) => lat = Some(v),
                        None => bad("GPS latitude", &t, &mut warnings),
                    },
                    Field::Longitude => match parse_degrees(&t, 'W') {
                        Some(v) => lon = Some(v),
                        None => bad("GPS longitude", &t, &mut warnings),
                    },
                    Field::GpsRef => warnings.push("GPS references follow the sign of the position and cannot be set on their own".to_owned()),
                    Field::Altitude => match (parse_meters(&t), md.gps.as_mut()) {
                        (Some(v), Some(g)) => g.altitude_m = Some(v),
                        (Some(_), None) => warnings.push("GPS altitude needs a latitude and longitude and was left out".to_owned()),
                        (None, _) => bad("GPS altitude", &t, &mut warnings),
                    },
                    Field::Keywords => md.keywords = parse_keywords(&t),
                },
            }
        }
        if lat.is_some() || lon.is_some() {
            let old = md.gps;
            match (lat.or(old.map(|g| g.latitude)), lon.or(old.map(|g| g.longitude))) {
                (Some(latitude), Some(longitude)) => md.gps = Some(GpsInfo { latitude, longitude, altitude_m: old.and_then(|g| g.altitude_m) }),
                _ => warnings.push("GPS needs both latitude and longitude; the position was left out".to_owned()),
            }
        }
    }
    if let Some(full) = md.full.as_mut().filter(|_| !iptc_keywords_excluded) {
        full.iptc.set_keywords(&rawgraph_core::keywords::normalize_keywords(&md.keywords));
    }
    (md, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> ExportMetadata {
        ExportMetadata {
            make: Some("SONY".into()),
            model: Some("ILCE-7M4".into()),
            lens: Some("FE 35".into()),
            iso: Some(640),
            exposure_time: Some((1, 250)),
            f_number: Some((28, 10)),
            focal_length: Some((35, 1)),
            datetime_original: Some("2026:09:26 14:03:09".into()),
            artist: Some("Src".into()),
            copyright: Some("(c) Src".into()),
            software: None,
            gps: Some(GpsInfo { latitude: 47.07, longitude: 15.44, altitude_m: Some(353.0) }),
            description: Some("old".into()),
            keywords: vec!["a".into(), "b".into()],
            full: None,
        }
    }

    fn run(e: MetaEdits) -> (ExportMetadata, Vec<String>) {
        apply_meta_edits(base(), &[e], Path::new("/x/IMG_1.CR3"))
    }

    #[test]
    fn no_edits_and_noop_edits_change_nothing() {
        assert_eq!(apply_meta_edits(base(), &[], Path::new("a.jpg")), (base(), vec![]));
        assert_eq!(run(MetaEdits::default()), (base(), vec![]));
    }

    #[test]
    fn exclude_drops_exactly_that_field() {
        let mut e = MetaEdits::default();
        e.exclude(MetaKey::exif("GPSLatitude"));
        e.exclude(MetaKey::exif("Artist"));
        e.exclude(MetaKey::exif("Software"));
        e.exclude(MetaKey::iptc("Keywords"));
        let (md, w) = run(e);
        assert!(w.is_empty());
        assert_eq!((md.gps, md.artist, md.software, md.keywords.len()), (None, None, Some(String::new()), 0));
        assert_eq!((md.make.as_deref(), md.iso, md.copyright.as_deref()), (Some("SONY"), Some(640), Some("(c) Src")));
    }

    #[test]
    fn set_replaces_and_adds_with_parsing() {
        let mut e = MetaEdits::default();
        e.set(MetaKey::exif("Artist"), "Me");
        e.set(MetaKey::exif("ImageDescription"), "{Model} at {filename}");
        e.set(MetaKey::exif("ISOSpeedRatings"), "800");
        e.set(MetaKey::exif("ExposureTime"), "1/500");
        e.set(MetaKey::exif("FNumber"), "f/4");
        e.set(MetaKey::exif("DateTimeOriginal"), "2020-01-02T03:04:05");
        e.set(MetaKey::exif("GPSLatitude"), "10.5 S");
        e.set(MetaKey::xmp("dc:subject"), "x, y;z");
        let (md, w) = run(e);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(md.artist.as_deref(), Some("Me"));
        assert_eq!(md.iso, Some(800));
        assert_eq!(md.exposure_time, Some((1, 500)));
        assert_eq!(md.f_number, Some((40, 10)));
        assert_eq!(md.datetime_original.as_deref(), Some("2020:01:02 03:04:05"));
        assert_eq!(md.gps.map(|g| (g.latitude, g.longitude)), Some((-10.5, 15.44)));
        assert_eq!(md.keywords, ["x", "y", "z"]);
        // The token {Model} reads the (non-existent here) source file: left as written, {filename} is known.
        assert_eq!(md.description.as_deref(), Some("{Model} at IMG_1.CR3"));
    }

    #[test]
    fn strip_all_keeps_only_set_fields_and_reports_unwritable_sets() {
        let mut e = MetaEdits { strip_all: true, ..Default::default() };
        e.set(MetaKey::exif("Copyright"), "(c) Me");
        e.set(MetaKey::exif("Orientation"), "3");
        e.set(MetaKey::custom("Project"), "Alps");
        let (md, w) = run(e);
        assert_eq!(md, ExportMetadata { copyright: Some("(c) Me".into()), software: Some(String::new()), ..Default::default() });
        assert_eq!(w.len(), 1);
        assert!(w[0].starts_with("2 metadata fields cannot be written"), "{w:?}");
    }

    #[test]
    fn unusable_values_are_reported_and_left_out() {
        let mut e = MetaEdits::default();
        e.set(MetaKey::exif("PhotographicSensitivity"), "fast");
        e.set(MetaKey::exif("DateTimeOriginal"), "yesterday");
        let (md, w) = run(e);
        assert_eq!((md.iso, md.datetime_original), (base().iso, base().datetime_original));
        assert_eq!(w.len(), 2);
    }

    #[test]
    fn corrected_capture_time_edit_writes_the_dates_and_an_explicit_set_wins() {
        let mut time = MetaEdits::default();
        for n in ["DateTimeOriginal", "DateTimeDigitized", "DateTime"] {
            time.set(MetaKey::exif(n), "2026:09:26 14:08:21");
        }
        let (md, w) = apply_meta_edits(base(), std::slice::from_ref(&time), Path::new("a.jpg"));
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(md.datetime_original.as_deref(), Some("2026:09:26 14:08:21"));
        // The user sets the date explicitly on a later (nearer) Metadata node: that wins.
        let mut user = MetaEdits::default();
        user.set(MetaKey::exif("DateTimeOriginal"), "2020:01:02 03:04:05");
        let (md, _) = apply_meta_edits(base(), &[time, user], Path::new("a.jpg"));
        assert_eq!(md.datetime_original.as_deref(), Some("2020:01:02 03:04:05"));
    }

    #[test]
    fn later_nodes_win() {
        let mut one = MetaEdits::default();
        one.set(MetaKey::exif("Artist"), "First");
        let mut two = MetaEdits::default();
        two.exclude(MetaKey::exif("Artist"));
        let (md, _) = apply_meta_edits(base(), &[one.clone(), two], Path::new("a.jpg"));
        assert_eq!(md.artist, None);
        let mut three = MetaEdits::default();
        three.set(MetaKey::exif("Artist"), "Last");
        let (md, _) = apply_meta_edits(base(), &[one, three], Path::new("a.jpg"));
        assert_eq!(md.artist.as_deref(), Some("Last"));
    }
}
