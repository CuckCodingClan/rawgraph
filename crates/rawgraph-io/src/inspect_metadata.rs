//! Bounded, read-only metadata inspection; never decodes image pixels.
use std::{fs::File, io::{BufReader, Read}, path::Path};

#[path = "inspect_raw_format.rs"]
mod raw_format;

const MAX_FIELDS: usize = 4096;
const MAX_VALUE: usize = 2048;
const MAX_SIDECAR: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataField { pub group: String, pub name: String, pub value: String }
#[derive(Clone, Debug, Default)]
pub struct InspectedMetadata { pub fields: Vec<MetadataField>, pub notices: Vec<String> }

fn bounded(s: &str) -> String {
    let mut out: String = s.chars().take(MAX_VALUE).collect();
    if s.chars().count() > MAX_VALUE { out.push_str(" … [truncated]"); }
    out
}
fn add(out: &mut InspectedMetadata, group: &str, name: &str, value: &str) {
    let summary = match group {
        "Embedded XMP" | "Sidecar XMP" => [
            ("dc:title", "Title"), ("dc:description", "Description"), ("dc:creator", "Creator"),
            ("dc:rights", "Rights"), ("dc:subject", "Keywords"), ("photoshop:City", "City"),
            ("photoshop:State", "State"), ("photoshop:Country", "Country"),
            ("photoshop:Headline", "Headline"), ("Iptc4xmpCore:Location", "Location"),
            ("xmp:Rating", "Rating"), ("xmp:Label", "Label"),
        ].into_iter().find(|(key, _)| name.split('/').any(|part| part.trim_start_matches('@') == *key)).map(|(_, label)| label),
        _ => None,
    };
    if out.fields.len() < MAX_FIELDS {
        out.fields.push(MetadataField { group: group.into(), name: bounded(name), value: bounded(value) });
    }
    if let Some(label) = summary { add(out, "Description", label, value); }
}

/// Reads decoded EXIF and embedded/sidecar XMP. Failures are reported as notices, not panics.
pub fn inspect_metadata(path: &Path) -> InspectedMetadata {
    let mut out = InspectedMetadata::default();
    add(&mut out, "File", "Path", &path.to_string_lossy());
    match std::fs::metadata(path) {
        Ok(m) => add(&mut out, "File", "Size", &format!("{} bytes", m.len())),
        Err(e) => { out.notices.push(format!("File unavailable: {e}")); return out; }
    }
    let mut orientation = None;
    match File::open(path).and_then(|f| exif::Reader::new().read_from_container(&mut BufReader::new(f)).map_err(std::io::Error::other)) {
        Ok(ex) => {
            orientation = ex.get_field(exif::Tag::Orientation, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0));
            if let Some(gps) = crate::meta::gps_from_exif(&ex) { add_gps(&mut out, gps); }
            for field in ex.fields().take(MAX_FIELDS) {
                let group = if field.ifd_num == exif::In::THUMBNAIL { "EXIF: Thumbnail" } else {
                    match field.tag.context() {
                        exif::Context::Tiff => "EXIF: Image", exif::Context::Exif => "EXIF: Photo",
                        exif::Context::Gps => "EXIF: GPS", exif::Context::Interop => "EXIF: Interop",
                        _ => "EXIF: Image",
                    }
                };
                let name = field.tag.to_string();
                let value = match &field.value {
                    exif::Value::Undefined(bytes, _) => format_undefined(field.tag, bytes, ex.little_endian(), ex.get_field(exif::Tag::Make, exif::In::PRIMARY).map(|f| f.display_value().to_string()).as_deref()),
                    _ => field.display_value().with_unit(&ex).to_string(),
                };
                add(&mut out, group, &name, &value);
                let summary = match field.tag {
                    exif::Tag::Make | exif::Tag::Model | exif::Tag::BodySerialNumber => Some("Camera"),
                    exif::Tag::LensModel | exif::Tag::LensMake | exif::Tag::LensSerialNumber | exif::Tag::LensSpecification => Some("Lens"),
                    exif::Tag::ExposureTime | exif::Tag::FNumber | exif::Tag::PhotographicSensitivity |
                    exif::Tag::FocalLength | exif::Tag::FocalLengthIn35mmFilm | exif::Tag::DateTimeOriginal |
                    exif::Tag::ExposureBiasValue | exif::Tag::MeteringMode | exif::Tag::WhiteBalance |
                    exif::Tag::Flash | exif::Tag::ExposureMode | exif::Tag::ExposureProgram |
                    exif::Tag::LightSource | exif::Tag::BrightnessValue | exif::Tag::SubjectDistance |
                    exif::Tag::SubjectArea | exif::Tag::DigitalZoomRatio => Some("Capture"),
                    exif::Tag::Orientation | exif::Tag::PixelXDimension | exif::Tag::PixelYDimension |
                    exif::Tag::ImageWidth | exif::Tag::ImageLength | exif::Tag::ColorSpace | exif::Tag::BitsPerSample => Some("Image"),
                    exif::Tag::ImageDescription | exif::Tag::Artist | exif::Tag::Copyright | exif::Tag::Software => Some("Description"),
                    _ if field.tag.context() == exif::Context::Gps => Some("GPS"),
                    _ => None,
                };
                if let Some(group) = summary.filter(|_| field.ifd_num == exif::In::PRIMARY) {
                    add(&mut out, group, &name, &value);
                }
            }
        }
        Err(e) => {
            out.notices.push(format!("Container EXIF unavailable or unrecognized: {e}"));
            let md = crate::read_export_metadata(path);
            if let Some(gps) = md.gps { add_gps(&mut out, gps); }
            for (group, name, value) in [
                ("Camera", "Make", md.make), ("Camera", "Model", md.model),
                ("Lens", "Lens", md.lens), ("Capture", "Date", md.datetime_original),
                ("Description", "Artist", md.artist), ("Description", "Copyright", md.copyright),
                ("Description", "Description", md.description),
                ("Capture", "ISO", md.iso.map(|x| x.to_string())),
                ("Capture", "Exposure", md.exposure_time.map(|(n,d)| format!("{n}/{d} s"))),
                ("Capture", "Aperture", md.f_number.map(|(n,d)| format!("f/{:.1}", n as f64 / d as f64))),
                ("Capture", "Focal length", md.focal_length.map(|(n,d)| format!("{:.1} mm", n as f64 / d as f64))),
            ] { if let Some(value) = value { add(&mut out, group, name, &value); } }
        }
    }
    inspect_raw(path, &mut out);
    // Only rendered formats: TIFF-like RAW headers can report sensor/thumbnail dimensions,
    // not the developed active crop. Never call those dimensions processed output.
    let rendered = path.extension().and_then(|s| s.to_str()).is_some_and(|s| ["jpg", "jpeg", "png", "webp", "tif", "tiff"].iter().any(|ext| s.eq_ignore_ascii_case(ext)));
    if let Some((w, h)) = rendered.then(|| image::image_dimensions(path).ok()).flatten() {
        add_rendered_dimensions(&mut out, w, h, orientation);
    }
    if let Some(packet) = crate::read_xmp_packet(path) { parse_xmp(&mut out, "Embedded XMP", &packet); }
    else { out.notices.push("Embedded XMP: absent or unsupported container".into()); }
    let sidecar = path.with_extension("xmp");
    let mut appended = path.as_os_str().to_os_string();
    appended.push(".xmp");
    let appended = std::path::PathBuf::from(appended);
    for sidecar in [sidecar, appended] {
    match File::open(&sidecar) {
        Ok(f) => {
            let mut bytes = Vec::new();
            match f.take(MAX_SIDECAR + 1).read_to_end(&mut bytes) {
                Ok(_) if bytes.len() as u64 <= MAX_SIDECAR => match std::str::from_utf8(&bytes) {
                    Ok(s) => parse_xmp(&mut out, "Sidecar XMP", s),
                    Err(_) => out.notices.push("Sidecar XMP: invalid UTF-8".into()),
                },
                Ok(_) => out.notices.push("Sidecar XMP exceeds 4 MiB limit".into()),
                Err(e) => out.notices.push(format!("Sidecar XMP unavailable: {e}")),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
        Err(e) => out.notices.push(format!("Sidecar XMP unavailable: {e}")),
    }
    }
    inspect_iptc(path, &mut out);
    if out.fields.len() == MAX_FIELDS { out.notices.push("Metadata field limit reached; additional fields omitted".into()); }
    out.notices.push("Proprietary MakerNotes are not decoded. Source dimensions do not reflect graph edits; RAW active dimensions are before edits and may not match the final crop.".into());
    out
}

fn format_undefined(tag: exif::Tag, bytes: &[u8], le: bool, make: Option<&str>) -> String {
    let fallback = || format!("present, {} bytes, not decoded", bytes.len());
    if tag == exif::Tag::MakerNote {
        return match make.filter(|m| !m.trim().is_empty()) { Some(m) => format!("{}; Maker: {m}", fallback()), None => fallback() };
    }
    if tag == exif::Tag::ExifVersion || tag == exif::Tag::FlashpixVersion {
        return std::str::from_utf8(bytes).ok().filter(|s| s.bytes().all(|b| b.is_ascii_graphic())).map(str::to_owned).unwrap_or_else(fallback);
    }
    if tag == exif::Tag::UserComment { return decode_user_comment(bytes, le).unwrap_or_else(fallback); }
    if tag == exif::Tag::ComponentsConfiguration {
        let names = ["-", "Y", "Cb", "Cr", "R", "G", "B"];
        return bytes.iter().map(|b| names.get(*b as usize).copied().unwrap_or("?")).collect::<Vec<_>>().join(", ");
    }
    if tag == exif::Tag::FileSource && bytes == [3] { return "Digital still camera".into(); }
    if tag == exif::Tag::SceneType && bytes == [1] { return "Directly photographed".into(); }
    if tag == exif::Tag::CFAPattern && bytes.len() >= 4 {
        let read = |a, b| (if le { u16::from_le_bytes([a, b]) } else { u16::from_be_bytes([a, b]) }) as usize;
        let (h, w) = (read(bytes[0], bytes[1]), read(bytes[2], bytes[3]));
        if w > 0 && h > 0 && w.checked_mul(h) == Some(bytes.len() - 4) {
            let colors = ["Red", "Green", "Blue", "Cyan", "Magenta", "Yellow", "White"];
            return bytes[4..].chunks(w).map(|r| r.iter().map(|c| colors.get(*c as usize).copied().unwrap_or("?")).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(" / ");
        }
    }
    fallback()
}

fn decode_user_comment(bytes: &[u8], le: bool) -> Option<String> {
    let (prefix, text) = (bytes.get(..8)?, bytes.get(8..)?);
    if prefix == b"ASCII\0\0\0" { return Some(String::from_utf8_lossy(text).trim_end_matches('\0').to_owned()); }
    if prefix == b"UNICODE\0" {
        let (le, text) = if text.starts_with(&[0xff, 0xfe]) { (true, &text[2..]) } else if text.starts_with(&[0xfe, 0xff]) { (false, &text[2..]) } else { (le, text) };
        if text.len() % 2 != 0 { return None; }
        let units: Vec<u16> = text.as_chunks::<2>().0.iter().map(|&b| if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) }).take_while(|v| *v != 0).collect();
        return String::from_utf16(&units).ok();
    }
    None
}

// The decoder's dummy image request reads headers/calibration only, not pixel data.
fn inspect_raw(path: &Path, out: &mut InspectedMetadata) {
    if !path.extension().and_then(|e| e.to_str()).is_some_and(|e| ["arw", "cr2", "cr3", "nef", "nrw", "dng", "raf", "rw2", "orf", "pef", "srw", "iiq", "3fr", "erf", "mos", "mrw", "kdc", "dcr", "x3f"].iter().any(|x| e.eq_ignore_ascii_case(x))) { return; }
    let Ok(src) = rawler::rawsource::RawSource::new(path) else { return };
    let Ok(decoder) = rawler::get_decoder(&src) else { return };
    let params = rawler::decoders::RawDecodeParams::default();
    if let Ok(md) = decoder.raw_metadata(&src, &params) {
        let ex = &md.exif;
        let mut put = |group: &str, name: &str, value: String| {
            if value.trim().is_empty() { return; }
            add(out, "EXIF (RAW decoder)", name, &value);
            if !out.fields.iter().any(|f| f.group == group && f.name == name) { add(out, group, name, &value); }
        };
        use raw_format as fmt;
        macro_rules! strings { ($group:literal; $($field:ident => $name:literal),* $(,)?) => { $(if let Some(v) = &ex.$field { put($group, $name, v.clone()); })* }; }
        put("Camera", "Make", md.make.clone()); put("Camera", "Model", md.model.clone());
        strings!("Description"; copyright => "Copyright", artist => "Artist", user_comment => "UserComment");
        strings!("Camera"; owner_name => "OwnerName", serial_number => "BodySerialNumber");
        strings!("Lens"; lens_make => "LensMake", lens_model => "LensModel", lens_serial_number => "LensSerialNumber");
        strings!("Capture"; date_time_original => "DateTimeOriginal", create_date => "DateTimeDigitized", modify_date => "DateTime", offset_time => "OffsetTime", offset_time_original => "OffsetTimeOriginal", offset_time_digitized => "OffsetTimeDigitized", sub_sec_time => "SubSecTime", sub_sec_time_original => "SubSecTimeOriginal", sub_sec_time_digitized => "SubSecTimeDigitized");
        macro_rules! plain { ($group:literal; $($field:ident => $name:literal),* $(,)?) => { $(if let Some(v) = ex.$field { put($group, $name, v.to_string()); })* }; }
        macro_rules! formatted { ($group:literal; $($field:ident => $name:literal : $func:expr),* $(,)?) => { $(if let Some(v) = ex.$field.and_then($func) { put($group, $name, v); })* }; }
        macro_rules! enums { ($group:literal; $($field:ident => $name:literal : $values:expr),* $(,)?) => { $(if let Some(v) = ex.$field { put($group, $name, fmt::enumeration(v, $values)); })* }; }
        plain!("Capture"; iso_speed_ratings => "PhotographicSensitivity", iso_speed => "ISOSpeed", recommended_exposure_index => "RecommendedExposureIndex", image_number => "ImageNumber");
        formatted!("Capture";
            exposure_time => "ExposureTime": fmt::exposure,
            fnumber => "FNumber": |v| fmt::ratio(v).map(fmt::aperture),
            aperture_value => "ApertureValue": fmt::apex_aperture,
            max_aperture_value => "MaxApertureValue": fmt::apex_aperture,
            shutter_speed_value => "ShutterSpeedValue": fmt::apex_shutter,
            brightness_value => "BrightnessValue": |v| fmt::signed(v).map(|x| format!("{x:.2} EV")),
            exposure_bias => "ExposureBiasValue": fmt::ev,
            focal_length => "FocalLength": |v| fmt::ratio(v).map(|x| format!("{} mm", fmt::num(x))),
            subject_distance => "SubjectDistance": |v| fmt::ratio(v).map(|x| format!("{x:.2} m")),
            flash_energy => "FlashEnergy": |v| fmt::ratio(v).map(|x| format!("{} BCPS", fmt::num(x))));
        enums!("Capture";
            exposure_program => "ExposureProgram": &[(0,"Not defined"),(1,"Manual"),(2,"Normal program"),(3,"Aperture priority"),(4,"Shutter priority"),(5,"Creative"),(6,"Action"),(7,"Portrait"),(8,"Landscape")],
            metering_mode => "MeteringMode": &[(0,"Unknown"),(1,"Average"),(2,"Center-weighted average"),(3,"Spot"),(4,"Multi-spot"),(5,"Pattern"),(6,"Partial"),(255,"Other")],
            light_source => "LightSource": &[(0,"Unknown"),(1,"Daylight"),(2,"Fluorescent"),(3,"Tungsten"),(4,"Flash"),(9,"Fine weather"),(10,"Cloudy"),(11,"Shade"),(12,"Daylight fluorescent"),(13,"Day white fluorescent"),(14,"Cool white fluorescent"),(15,"White fluorescent"),(17,"Standard light A"),(18,"Standard light B"),(19,"Standard light C"),(20,"D55"),(21,"D65"),(22,"D75"),(23,"D50"),(24,"ISO studio tungsten"),(255,"Other")],
            exposure_mode => "ExposureMode": &[(0,"Auto"),(1,"Manual"),(2,"Auto bracket")],
            white_balance => "WhiteBalance": &[(0,"Auto"),(1,"Manual")],
            scene_capture_type => "SceneCaptureType": &[(0,"Standard"),(1,"Landscape"),(2,"Portrait"),(3,"Night")],
            subject_distance_range => "SubjectDistanceRange": &[(0,"Unknown"),(1,"Macro"),(2,"Close"),(3,"Distant")],
            sensitivity_type => "SensitivityType": &[(0,"Unknown"),(1,"Standard output sensitivity"),(2,"Recommended exposure index"),(3,"ISO speed"),(4,"Standard output sensitivity and recommended exposure index"),(5,"Standard output sensitivity and ISO speed"),(6,"Recommended exposure index and ISO speed"),(7,"Standard output sensitivity, recommended exposure index and ISO speed")]);
        enums!("Image"; orientation => "Orientation": &[(1,"Normal"),(2,"Mirror horizontal"),(3,"Rotate 180"),(4,"Mirror vertical"),(5,"Mirror horizontal and rotate 270 CW"),(6,"Rotate 90 CW"),(7,"Mirror horizontal and rotate 90 CW"),(8,"Rotate 270 CW")], color_space => "ColorSpace": &[(1,"sRGB"),(2,"Adobe RGB"),(65535,"Uncalibrated")]);
        if let Some(v) = ex.flash { put("Capture", "Flash", fmt::flash(v)); }
        if let Some(v) = &ex.timezone_offset { put("Capture", "TimeZoneOffset", v.iter().map(|x| format!("{x:+} h")).collect::<Vec<_>>().join(", ")); }
        if let Some(v) = &ex.lens_spec { put("Lens", "LensSpecification", fmt::lens(v)); }
        if let Some(gps) = &ex.gps {
            macro_rules! gps_text { ($($field:ident),* $(,)?) => { $(if let Some(v) = &gps.$field { put("GPS", stringify!($field), v.clone()); })* }; }
            macro_rules! gps_num { ($($field:ident),* $(,)?) => { $(if let Some(v) = gps.$field.and_then(fmt::ratio) { put("GPS", stringify!($field), fmt::num(v)); })* }; }
            gps_text!(gps_latitude_ref, gps_longitude_ref, gps_satellites, gps_status, gps_measure_mode, gps_speed_ref, gps_track_ref, gps_img_direction_ref, gps_map_datum, gps_dest_latitude_ref, gps_dest_longitude_ref, gps_dest_bearing_ref, gps_dest_distance_ref, gps_date_stamp);
            gps_num!(gps_dop, gps_speed, gps_track, gps_img_direction, gps_dest_bearing, gps_dest_distance, gps_h_positioning_error);
            for (name, value, reference, pos, neg) in [("Latitude", &gps.gps_latitude, &gps.gps_latitude_ref, 'N', 'S'), ("Longitude", &gps.gps_longitude, &gps.gps_longitude_ref, 'E', 'W'), ("Destination latitude", &gps.gps_dest_latitude, &gps.gps_dest_latitude_ref, 'N', 'S'), ("Destination longitude", &gps.gps_dest_longitude, &gps.gps_dest_longitude_ref, 'E', 'W')] {
                if let (Some(v), Some(r)) = (value, reference) { if let Some(x) = fmt::coordinate(v, r) { put("GPS", name, fmt::coordinate_text(x, pos, neg)); } }
            }
            if let Some(v) = gps.gps_altitude.and_then(fmt::ratio) { let sign = if gps.gps_altitude_ref == Some(1) { -1.0 } else { 1.0 }; put("GPS", "Altitude", format!("{:.1} m", v * sign)); }
            if let Some(v) = gps.gps_altitude_ref { put("GPS", "gps_altitude_ref", if v == 0 { "Above sea level".into() } else if v == 1 { "Below sea level".into() } else { format!("Unknown ({v})") }); }
            if let Some(v) = gps.gps_differential { put("GPS", "gps_differential", v.to_string()); }
            if let Some(v) = &gps.gps_timestamp { if let (Some(h), Some(m), Some(s)) = (fmt::ratio(v[0]), fmt::ratio(v[1]), fmt::ratio(v[2])) { let date = gps.gps_date_stamp.as_deref().map(|d| format!("{d} ")).unwrap_or_default(); put("GPS", "Timestamp", format!("{date}{:02}:{:02}:{:02} UTC", h as u32, m as u32, s as u32)); } }
            for (name, value) in [("gps_processing_method", &gps.gps_processing_method), ("gps_area_information", &gps.gps_area_information)] { if let Some(v) = value { let text = decode_user_comment(v, true).unwrap_or_else(|| String::from_utf8_lossy(v).trim_matches('\0').to_owned()); put("GPS", name, text); } }
        }
        if let Some(v) = md.rating { put("Description", "Rating", v.to_string()); }
        if let Some(v) = md.unique_image_id { put("Image", "UniqueImageID", format!("{v:032x}")); }
    }
    if let Ok(raw) = decoder.raw_image(&src, &params, true) {
        if raw.width > 0 && raw.height > 0 { add(out, "Sensor", "Sensor size", &format!("{} × {} px", raw.width, raw.height)); }
        if raw.bps > 0 { add(out, "Sensor", "Bit depth", &format!("{} bit", raw.bps)); }
        if let Some(area) = raw.active_area {
            add(out, "Sensor", "Active area", &format!("{} × {} px", area.d.w, area.d.h));
            add(out, "Sensor", "Active area origin", &format!("{}, {}", area.p.x, area.p.y));
        }
        if let Some(area) = raw.crop_area { add(out, "Sensor", "Crop area", &format!("{} × {} px at {}, {}", area.d.w, area.d.h, area.p.x, area.p.y)); }
        use rawler::rawimage::RawPhotometricInterpretation;
        let photometric = match &raw.photometric { RawPhotometricInterpretation::BlackIsZero => "Black is zero".to_owned(), RawPhotometricInterpretation::LinearRaw => "Linear RAW".to_owned(), RawPhotometricInterpretation::Cfa(cfa) => if cfa.cfa.name.is_empty() { "CFA".to_owned() } else { cfa.cfa.name.clone() } };
        add(out, "Sensor", "CFA / photometric", &photometric);
        let black = raw.blacklevel.levels.iter().map(|v| raw_format::ratio(*v).map(raw_format::num).unwrap_or_else(|| "Unknown".into())).collect::<Vec<_>>().join(" ");
        if !black.is_empty() { add(out, "Sensor", "Black level", &black); }
        let white = raw.whitelevel.0.iter().map(u32::to_string).collect::<Vec<_>>().join(" ");
        if !white.is_empty() { add(out, "Sensor", "White level", &white); }
        if raw.wb_coeffs[..3].iter().all(|v| v.is_finite() && *v > 0.0) { add(out, "Sensor", "As-shot WB coefficients", &format!("R {} · G {} · B {}", raw_format::num(raw.wb_coeffs[0] as f64), raw_format::num(raw.wb_coeffs[1] as f64), raw_format::num(raw.wb_coeffs[2] as f64))); }
        if !raw.color_matrix.is_empty() { add(out, "Sensor", "Color matrices", &format!("{} available", raw.color_matrix.len())); }
    }
}

fn add_rendered_dimensions(out: &mut InspectedMetadata, w: u32, h: u32, orientation: Option<u32>) {
    if w == 0 || h == 0 { return; }
    add(out, "Image", "Stored dimensions", &format!("{w} × {h} px"));
    let orientation = match orientation {
        None => { out.notices.push("EXIF orientation absent; display dimensions assume no rotation".into()); 1 },
        Some(n @ 1..=8) => n,
        Some(_) => { out.notices.push("EXIF orientation unrecognized; display dimensions unavailable".into()); return; }
    };
    let (w, h) = if (5..=8).contains(&orientation) { (h, w) } else { (w, h) };
    add(out, "Image", "Displayed source dimensions", &format!("{w} × {h} px (before edits)"));
    let shape = if w > h { "Landscape" } else if w < h { "Portrait" } else { "Square" };
    add(out, "Image", "Displayed orientation", shape);
    add(out, "Image", "Aspect ratio (long / short)", &format!("{:.6} (derived from displayed source dimensions)", f64::from(w.max(h)) / f64::from(w.min(h))));
}

fn add_gps(out: &mut InspectedMetadata, gps: crate::meta::GpsInfo) {
    for (name, value, positive, negative) in [("Latitude", gps.latitude, 'N', 'S'), ("Longitude", gps.longitude, 'E', 'W')] {
        let abs = value.abs();
        let deg = abs.floor();
        let mins = ((abs - deg) * 60.0).floor();
        let secs = ((abs - deg) * 60.0 - mins) * 60.0;
        let hemisphere = if value.is_sign_negative() { negative } else { positive };
        add(out, "GPS", name, &format!("{value:.6}° ({deg:.0}° {mins:.0}′ {secs:.2}″ {hemisphere})"));
    }
    if let Some(altitude) = gps.altitude_m { add(out, "GPS", "Altitude", &format!("{altitude:.1} m")); }
}

fn inspect_iptc(path: &Path, out: &mut InspectedMetadata) {
    let Ok(mut file) = File::open(path) else { return };
    let mut soi = [0; 2];
    if file.read_exact(&mut soi).is_err() || soi != [0xff, 0xd8] { return; }
    let mut reader = BufReader::new(file);
    // JPEG metadata segments are each limited to 65533 bytes; stop before image data.
    for _ in 0..1024 {
        let mut marker = [0; 2];
        if reader.read_exact(&mut marker).is_err() || marker[0] != 0xff { break; }
        if marker[1] == 0xda || marker[1] == 0xd9 { break; }
        if marker[1] == 0xff { continue; }
        let mut length = [0; 2];
        if reader.read_exact(&mut length).is_err() { break; }
        let len = u16::from_be_bytes(length) as usize;
        if len < 2 { break; }
        let mut segment = vec![0; len - 2];
        if reader.read_exact(&mut segment).is_err() { break; }
        if marker[1] == 0xed { parse_app13(&segment, out); }
    }
}

fn parse_app13(data: &[u8], out: &mut InspectedMetadata) {
    let Some(mut rest) = data.strip_prefix(b"Photoshop 3.0\0") else { return };
    while rest.len() >= 12 && &rest[..4] == b"8BIM" {
        let id = u16::from_be_bytes([rest[4], rest[5]]);
        let name_len = rest[6] as usize;
        let name_total = (1 + name_len + 1) & !1;
        let pos = 6 + name_total;
        if rest.len() < pos + 4 { break; }
        let len = u32::from_be_bytes(rest[pos..pos+4].try_into().unwrap_or([0; 4])) as usize;
        let start = pos + 4;
        let Some(end) = start.checked_add(len).filter(|&end| end <= rest.len()) else { break };
        if id == 0x0404 { parse_iim(&rest[start..end], out); }
        let Some(next) = end.checked_add(len & 1).filter(|&next| next <= rest.len()) else { break };
        rest = &rest[next..];
    }
}

fn parse_iim(data: &[u8], out: &mut InspectedMetadata) {
    let mut entries = Vec::new();
    let mut p = 0;
    let mut utf8 = false;
    while p + 5 <= data.len() && data[p] == 0x1c {
        let record = data[p + 1];
        let dataset = data[p + 2];
        let len = u16::from_be_bytes([data[p + 3], data[p + 4]]) as usize;
        p += 5;
        if len & 0x8000 != 0 || p + len > data.len() { break; }
        let value = &data[p..p + len];
        if record == 1 && dataset == 90 && value == b"\x1b%G" { utf8 = true; }
        if record == 2 { entries.push((dataset, value)); }
        p += len;
    }
    for (dataset, bytes) in entries {
        let name = match dataset {
            5 => "Object name", 25 => "Keywords", 55 => "Date created", 80 => "By-line",
            90 => "City", 95 => "State", 101 => "Country", 105 => "Headline",
            110 => "Credit", 115 => "Source", 116 => "Copyright", 120 => "Caption", _ => continue,
        };
        let value = if utf8 { String::from_utf8_lossy(bytes).into_owned() } else { bytes.iter().map(|&b| char::from(b)).collect() };
        add(out, "IPTC", name, &value);
        add(out, "Description", name, &value);
    }
}

fn parse_xmp(out: &mut InspectedMetadata, group: &str, packet: &str) {
    use quick_xml::{events::Event, Reader};
    let mut reader = Reader::from_str(packet);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<String> = Vec::new();
    let mut text = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if stack.len() >= 64 { out.notices.push(format!("{group}: XML nesting limit reached")); break; }
                for a in e.attributes().flatten().take(128) {
                    let key = String::from_utf8_lossy(a.key.as_ref());
                    if !key.starts_with("xmlns") {
                        let raw = String::from_utf8_lossy(&a.value);
                        if let Ok(value) = quick_xml::escape::unescape(&raw) { add(out, group, &format!("{name}/@{key}"), &value); }
                    }
                }
                if !e.is_empty() { stack.push(name); }
            }
            Ok(Event::Text(t)) => text.push_str(&String::from_utf8_lossy(t.as_ref())),
            Ok(Event::CData(t)) => text.push_str(&String::from_utf8_lossy(t.as_ref())),
            Ok(Event::GeneralRef(r)) => match r.resolve_char_ref() {
                Ok(Some(c)) => text.push(c),
                _ => match &*r {
                    b"amp" => text.push('&'), b"lt" => text.push('<'),
                    b"gt" => text.push('>'), b"quot" => text.push('"'),
                    b"apos" => text.push('\''), _ => {}
                },
            },
            Ok(Event::End(_)) => {
                if !text.trim().is_empty() { add(out, group, &stack.join("/"), text.trim()); }
                text.clear();
                stack.pop();
            }
            Ok(Event::Eof) => break,
            Err(e) => { out.notices.push(format!("{group}: invalid XML: {e}")); break; }
            _ => {}
        }
        if out.fields.len() >= MAX_FIELDS { break; }
    }
}

/// Every metadata field of the file that the Metadata panel lists in its detail groups, as Metadata node
/// keys: group `EXIF` (container EXIF, thumbnail excluded; the RAW decoder's fields only where the container
/// has no field of that name), `IPTC` and `XMP` (embedded and sidecar). The names are those of the panel
/// (`Make`, `GPSLatitude`, `Keywords`, `x:xmpmeta/rdf:RDF/.../dc:creator`). The panel's summary groups
/// (Camera, Capture, ...), the File group and the sensor / dimension lines are left out: they repeat or
/// derive from these. Bounded like [`inspect_metadata`]; an unreadable file gives an empty list.
pub fn read_all_metadata(path: &Path) -> Vec<(rawgraph_core::MetaKey, String)> {
    use rawgraph_core::MetaKey;
    let mut out: Vec<(MetaKey, String)> = Vec::new();
    for f in inspect_metadata(path).fields {
        let (key, from_decoder) = match f.group.as_str() {
            "EXIF: Image" | "EXIF: Photo" | "EXIF: GPS" | "EXIF: Interop" => (MetaKey::exif(&f.name), false),
            "EXIF (RAW decoder)" => (MetaKey::exif(&f.name), true),
            "IPTC" => (MetaKey::iptc(&f.name), false),
            "Embedded XMP" | "Sidecar XMP" => (MetaKey::xmp(&f.name), false),
            _ => continue,
        };
        let present = if from_decoder { out.iter().any(|(k, _)| *k == key) } else { out.iter().any(|(k, v)| *k == key && *v == f.value) };
        if !present {
            let value = if key.group == "EXIF" { unquote(&f.value) } else { f.value };
            out.push((key, value));
        }
    }
    out
}

/// EXIF text values display in quotes (`"Canon"`, several as `"a", "b"`); the node works with the text.
fn unquote(s: &str) -> String {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1].replace("\", \"", ", ")
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn undefined_values_and_comments() {
        assert_eq!(decode_user_comment(b"ASCII\0\0\0hello\0", true).as_deref(), Some("hello"));
        assert_eq!(decode_user_comment(b"UNICODE\0\xfe\xff\0H\0i\0\0", true).as_deref(), Some("Hi"));
        assert_eq!(decode_user_comment(b"UNICODE\0x", true), None);
        assert_eq!(format_undefined(exif::Tag::ExifVersion, b"0231", true, None), "0231");
        assert_eq!(format_undefined(exif::Tag::ComponentsConfiguration, &[1, 2, 3, 0], true, None), "Y, Cb, Cr, -");
        assert_eq!(format_undefined(exif::Tag::CFAPattern, &[2, 0, 2, 0, 0, 1, 1, 2], true, None), "Red Green / Green Blue");
        assert!(format_undefined(exif::Tag::MakerNote, &[1, 2], true, Some("Sony")).contains("Maker: Sony"));
    }
    #[test] fn external_sony_raw_metadata() {
        let path = Path::new("/mnt/nas/tmp/rawgraph-work/zoom-raw-fixture/Sony-a7III.ARW");
        if !path.exists() { return; }
        let out = inspect_metadata(path);
        for (group, names) in [("Capture", &["PhotographicSensitivity", "ISO"][..]), ("Capture", &["ExposureTime", "Exposure"][..]), ("Capture", &["FNumber", "Aperture"][..]), ("Capture", &["FocalLength", "Focal length"][..]), ("Lens", &["LensModel", "Lens"][..]), ("Sensor", &["Sensor size"][..])] {
            assert!(out.fields.iter().any(|f| f.group == group && names.contains(&f.name.as_str()) && !f.value.is_empty()), "missing {group} {names:?}: {out:?}");
        }
    }
    #[test] fn xmp_properties_and_bounds() {
        let mut out = InspectedMetadata::default();
        parse_xmp(&mut out, "XMP", "<rdf:RDF><rdf:Description Iptc4xmpCore:Location=\"Vienna\"><dc:title>Test &amp; more</dc:title></rdf:Description></rdf:RDF>");
        assert!(out.fields.iter().any(|f| f.name.contains("Location") && f.value == "Vienna"));
        assert!(out.fields.iter().any(|f| f.value == "Test & more"));
        assert!(bounded(&"x".repeat(3000)).contains("truncated"));
    }
    #[test] fn iptc_encodings_and_broken_records() {
        let mut out = InspectedMetadata::default();
        parse_iim(b"\x1c\x02\x19\x00\x04caf\xe9", &mut out);
        assert!(out.fields.iter().any(|f| f.group == "IPTC" && f.value == "café"));
        let mut out = InspectedMetadata::default();
        parse_iim(b"\x1c\x01\x5a\x00\x03\x1b%G\x1c\x02\x19\x00\x05caf\xc3\xa9", &mut out);
        assert!(out.fields.iter().any(|f| f.group == "IPTC" && f.value == "café"));
        parse_iim(b"\x1c\x02\x19\xff\xff", &mut out);
        parse_app13(b"Photoshop 3.0\0" , &mut out);
    }
    #[test] fn xmp_keyword_bag() {
        let mut out = InspectedMetadata::default();
        parse_xmp(&mut out, "Embedded XMP", "<dc:subject><rdf:Bag><rdf:li>one</rdf:li><rdf:li>two</rdf:li></rdf:Bag></dc:subject>");
        assert!(out.fields.iter().any(|f| f.group == "Description" && f.name == "Keywords" && f.value == "one"));
        assert!(out.fields.iter().any(|f| f.group == "Description" && f.name == "Keywords" && f.value == "two"));
    }
    #[test] fn gps_south_west() {
        let mut out = InspectedMetadata::default();
        add_gps(&mut out, crate::meta::GpsInfo { latitude: -33.5, longitude: -70.5, altitude_m: Some(-10.0) });
        assert!(out.fields.iter().any(|f| f.name == "Latitude" && f.value.contains(" S)")));
        assert!(out.fields.iter().any(|f| f.name == "Longitude" && f.value.contains(" W)")));
    }
    #[test] fn external_real_jpeg_orientation_fixtures() {
        let Ok(dir) = std::env::var("RAWGRAPH_METADATA_FIXTURES") else { return };
        for (name, shape) in [("Landscape_6.jpg", "Landscape"), ("Portrait_1.jpg", "Portrait")] {
            let out = inspect_metadata(&Path::new(&dir).join(name));
            assert!(out.fields.iter().any(|f| f.name == "Displayed orientation" && f.value == shape), "{name}: {out:?}");
            assert!(out.fields.iter().any(|f| f.name.starts_with("Aspect ratio") && f.value.starts_with("1.500000")), "{name}: {out:?}");
        }
    }
    #[test] fn displayed_aspects_and_unknown_orientation() {
        for (w, h, o, shape, ratio) in [(600,400,Some(1),"Landscape","1.500000"), (600,400,Some(6),"Portrait","1.500000"), (300,400,Some(1),"Portrait","1.333333"), (1600,900,Some(1),"Landscape","1.777778"), (400,400,None,"Square","1.000000")] {
            let mut out = InspectedMetadata::default();
            add_rendered_dimensions(&mut out, w, h, o);
            assert!(out.fields.iter().any(|f| f.name == "Displayed orientation" && f.value == shape));
            assert!(out.fields.iter().any(|f| f.name.starts_with("Aspect ratio") && f.value.starts_with(ratio)));
        }
        let mut out = InspectedMetadata::default();
        add_rendered_dimensions(&mut out, 600, 400, Some(9));
        assert!(!out.fields.iter().any(|f| f.name == "Displayed orientation"));
        assert!(out.notices.iter().any(|n| n.contains("unrecognized")));
    }
    #[test] fn missing_file_is_explicit() { assert!(inspect_metadata(Path::new("/nonexistent/rawgraph-metadata-test")).notices[0].contains("unavailable")); }
}
