//! Fast capture metadata from the head of a file, without the RAW decoder (#145).
//!
//! [`read_header_capture`] reads one buffered chunk from the start of the file ([`HEAD`]) and parses
//! the EXIF fields of the capture record from it; structures that lie further in cost one extra seek
//! and read each (at most a few). The RAW decoder maps the whole file (on a network drive that is the
//! whole file over the wire, ~0.4 s per CR3); this reader moves a few hundred kilobytes.
//!
//! Containers: Canon CR3 (ISO BMFF: `moov` / Canon `uuid` / CMT1 = IFD0, CMT2 = EXIF IFD, CMT4 = GPS
//! IFD), TIFF-based RAW (ARW, NEF, DNG, CR2, PEF, ORF, RW2, ...) and TIFF, JPEG (APP1 Exif). Anything
//! else is an error, so the caller falls back to [`crate::read_capture_info`].
//!
//! The record follows the conventions of [`crate::read_capture_info`] field by field (camera names
//! cleaned like the RAW decoder does, ISO / shutter / aperture rules, the 35-mm focal length and
//! Software only where the full read has them). White balance, baseline exposure, camera angles and
//! the developed size are left out: [`CaptureInfo::header_only`] is set, the full read follows.

use std::io::{Read, Seek};
use std::path::Path;

use rawgraph_core::CaptureInfo;

use crate::{IoError, SourceKind};

mod cr3;
mod reader;
mod tiff;
#[cfg(test)]
mod tests;

use reader::{Bytes, Reader};

/// Bytes read in one go from the start of every file.
pub const HEAD: usize = 256 * 1024;

/// The EXIF values the capture record is made of, as stored in the file.
#[derive(Clone, Debug, Default)]
pub(crate) struct Fields {
    make: Option<String>,
    model: Option<String>,
    orientation: Option<u32>,
    software: Option<String>,
    /// IFD0 carries DNGVersion.
    dng: bool,
    exposure_time: Option<(u32, u32)>,
    fnumber: Option<(u32, u32)>,
    program: Option<u32>,
    iso_ratings: Option<u32>,
    rei: Option<u32>,
    iso_speed: Option<u32>,
    date_original: Option<String>,
    bias: Option<(i32, i32)>,
    metering: Option<u32>,
    light: Option<u32>,
    flash: Option<u32>,
    focal: Option<(u32, u32)>,
    exposure_mode: Option<u32>,
    wb: Option<u32>,
    focal_35: Option<u32>,
    body_serial: Option<String>,
    lens: Option<String>,
    lens_serial: Option<String>,
    /// `Some(true)`: a usable GPS position; `Some(false)`: looked, none.
    gps: Option<bool>,
    panasonic_iso: Option<u32>,
}

/// The container the fields came from (decides which conventions of the full read apply).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Container {
    /// A TIFF structure with this magic number (42 = classic TIFF).
    Tiff(u16),
    Cr3,
    Jpeg,
}

/// Capture metadata from the file header only; see the module documentation. `Err` for containers
/// this reader does not know and for anything malformed: the caller then uses the full read.
pub fn read_header_capture(path: &Path) -> Result<CaptureInfo, IoError> {
    let kind = crate::source_kind(path).ok_or_else(|| IoError::Unsupported(format!("unknown file extension: {}", path.display())))?;
    let file = std::fs::File::open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => IoError::NotFound(path.to_path_buf()),
        _ => IoError::Io(format!("{}: {e}", path.display())),
    })?;
    crate::rendered::guard("header", || read_from(file, kind))
}

/// [`read_header_capture`] on any seekable source (tests use in-memory files).
pub(crate) fn read_from<R: Read + Seek>(src: R, kind: SourceKind) -> Result<CaptureInfo, IoError> {
    let mut r = Reader::new(src, HEAD).map_err(|e| IoError::Io(e.to_string()))?;
    if r.file_len() < 16 {
        return Err(IoError::Decode("file too short".into()));
    }
    let start = r.start(12).to_vec();
    let (container, fields) = if start.starts_with(b"II") || start.starts_with(b"MM") {
        let (t, f) = tiff::read(&mut r, 0).ok_or_else(|| bad("TIFF"))?;
        (Container::Tiff(t.magic), f)
    } else if start.get(4..8) == Some(&b"ftyp"[..]) && start.get(8..12) == Some(&b"crx "[..]) {
        let len = r.file_len();
        (Container::Cr3, cr3::read(&mut r, len).ok_or_else(|| bad("CR3"))?)
    } else if start.starts_with(&[0xFF, 0xD8]) {
        (Container::Jpeg, jpeg(&mut r).ok_or_else(|| bad("JPEG"))?)
    } else {
        return Err(IoError::Unsupported("no header reader for this container".into()));
    };
    Ok(capture(fields, kind, container))
}

fn bad(what: &str) -> IoError {
    IoError::Decode(format!("{what}: header not readable"))
}

/// The EXIF block of a JPEG: the first APP1 `Exif` segment before the image data.
fn jpeg(src: &mut dyn Bytes) -> Option<Fields> {
    let mut pos = 2u64;
    for _ in 0..64 {
        let m = src.bytes(pos, 4)?;
        let (&ff, &marker) = (m.first()?, m.get(1)?);
        if ff != 0xFF {
            return None;
        }
        if marker == 0xFF {
            pos += 1; // fill byte
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            return None; // image data: no EXIF before it
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            pos += 2;
            continue;
        }
        let len = u64::from(u16::from_be_bytes([*m.get(2)?, *m.get(3)?]));
        if len < 2 {
            return None;
        }
        if marker == 0xE1 && src.bytes(pos + 4, 6).as_deref() == Some(&b"Exif\0\0"[..]) {
            return tiff::read(src, pos + 10).map(|(_, f)| f);
        }
        pos = pos.checked_add(2 + len)?;
    }
    None
}

/// Camera names as the RAW decoder reports them: the clean names of its camera database (every camera
/// has an entry for the empty mode, the one DNG files are looked up with); a camera the database does not
/// know keeps the names written in the file.
fn clean_names(make: Option<String>, model: Option<String>) -> (Option<String>, Option<String>) {
    let (Some(mk), Some(md)) = (make.as_deref(), model.as_deref()) else { return (make, model) };
    let nonempty = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
    match rawler::global_loader().get_cameras().get(&(mk.to_owned(), md.to_owned(), String::new())) {
        Some(c) => (nonempty(&c.clean_make).or(make), nonempty(&c.clean_model).or(model)),
        None => (make, model),
    }
}

/// Canon RAW: the decoder replaces the EXIF lens name by its lens database's model name when the
/// database knows the name as a key (its first, exact lookup).
fn canon_lens(make: Option<&str>, model: Option<&str>, lens: Option<String>) -> Option<String> {
    let name = lens.as_deref()?;
    let cameras = rawler::global_loader().get_cameras();
    let camera = make.zip(model).and_then(|(mk, md)| cameras.get(&(mk.to_owned(), md.to_owned(), String::new())));
    let key = camera.and_then(|c| c.param_str("fixed_lens_key")).unwrap_or(name);
    let found = rawler::lens::get_lenses()
        .iter()
        .find(|l| l.identifiers.name.as_deref() == Some(key))
        .map(|l| l.lens_model.trim().to_owned())
        .filter(|s| !s.is_empty());
    found.or(lens)
}

fn ratio((n, d): (u32, u32)) -> Option<f32> {
    (d != 0 && n != 0).then(|| n as f32 / d as f32).filter(|v| v.is_finite())
}

fn small(v: Option<u32>) -> Option<u8> {
    v.and_then(|v| u8::try_from(v).ok())
}

/// The capture record from the raw fields, with the conventions of the full read for this kind of file.
fn capture(f: Fields, kind: SourceKind, container: Container) -> CaptureInfo {
    let raw = kind == SourceKind::Raw;
    // The full RAW read takes the 35-mm focal length and Software from classic TIFF files only.
    let tiff42 = container == Container::Tiff(tiff::MAGIC_TIFF);
    let full_tiff_fields = !raw || tiff42;
    let mut ratings = f.iso_ratings;
    if raw && container == Container::Tiff(tiff::MAGIC_RW2) && [f.iso_ratings, f.iso_speed, f.rei].iter().all(|v| v.unwrap_or(0) == 0) {
        ratings = f.panasonic_iso.or(ratings);
    }
    let iso = ratings.filter(|v| *v != 0 && *v != 65535).or(f.iso_speed.filter(|v| *v != 0)).or(f.rei.filter(|v| *v != 0));
    let (make, model) = if raw { clean_names(f.make.clone(), f.model.clone()) } else { (f.make.clone(), f.model.clone()) };
    let canon = raw && f.make.as_deref() == Some("Canon") && !f.dng;
    let lens = if canon { canon_lens(f.make.as_deref(), f.model.as_deref(), f.lens) } else { f.lens };
    CaptureInfo {
        make,
        model,
        lens,
        iso: iso.map(|v| v as f32),
        shutter_s: f.exposure_time.and_then(ratio),
        aperture: f.fnumber.and_then(ratio),
        flash_fired: f.flash.map(|v| v & 1 == 1),
        raw: Some(raw),
        captured_unix_ms: f.date_original.as_deref().and_then(crate::exif_date),
        focal_mm: f.focal.and_then(ratio),
        focal_35mm: f.focal_35.filter(|v| full_tiff_fields && (1..=2000).contains(v)).map(|v| v as f32),
        focal_read: true,
        body_serial: f.body_serial,
        lens_serial: f.lens_serial,
        exposure_program: small(f.program),
        exposure_mode: small(f.exposure_mode),
        metering_mode: small(f.metering),
        wb_mode: small(f.wb),
        light_source: f.light.and_then(|v| u16::try_from(v).ok()),
        exposure_bias: f.bias.and_then(|(n, d)| (d != 0).then(|| n as f32 / d as f32)).filter(|v| v.is_finite()),
        software: f.software.filter(|_| full_tiff_fields),
        extra_read: true,
        orientation: f.orientation.and_then(|o| u16::try_from(o).ok()).filter(|o| (1..=8).contains(o)),
        has_gps: Some(f.gps.unwrap_or(false)),
        layout_read: true,
        header_only: true,
        ..Default::default()
    }
}
