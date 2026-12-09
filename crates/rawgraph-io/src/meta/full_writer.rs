use exif::{Context, Tag};

use super::{long_entry, serialize_ifd, short_entry, Entry};
use crate::FullExif;

pub(super) struct Ifds {
    pub ifd0: Vec<Entry>,
    pub exif: Vec<Entry>,
    pub gps: Vec<Entry>,
    pub interop: Vec<Entry>,
}

impl Ifds {
    pub fn from_full(full: &FullExif, srgb: bool, (width, height): (u32, u32)) -> Self {
        let mut out = Self {
            ifd0: vec![short_entry(Tag::Orientation.number(), 1)],
            exif: vec![
                short_entry(Tag::ColorSpace.number(), if srgb { 1 } else { 0xffff }),
                long_entry(Tag::PixelXDimension.number(), width),
                long_entry(Tag::PixelYDimension.number(), height),
            ],
            gps: Vec::new(),
            interop: Vec::new(),
        };
        for field in &full.fields {
            let entries = match field.tag.context() {
                Context::Tiff => &mut out.ifd0,
                Context::Exif => &mut out.exif,
                Context::Gps => &mut out.gps,
                Context::Interop => &mut out.interop,
                _ => continue,
            };
            entries.push(Entry::New {
                tag: field.tag.number(), typ: field.typ, count: field.count, data: field.data.clone(),
            });
        }
        out
    }
}

// Append child IFDs at `base` in TIFF coordinates. Their offsets are relative to the TIFF header,
// not to the start of this fragment, so the same code works in standalone EXIF and rendered TIFF.
pub(super) fn children(
    mut exif: Vec<Entry>, gps: Vec<Entry>, interop: Vec<Entry>, base: u32,
) -> (Vec<u8>, Vec<Entry>) {
    let mut pointers = vec![long_entry(Tag::ExifIFDPointer.number(), base)];
    if !interop.is_empty() {
        let interop_base = base + super::ifd_size(&exif) as u32 + 12;
        exif.push(long_entry(Tag::InteropIFDPointer.number(), interop_base));
    }
    let mut bytes = serialize_ifd(exif, base);
    if !interop.is_empty() {
        bytes.extend(serialize_ifd(interop, base + bytes.len() as u32));
    }
    if !gps.is_empty() {
        let gps_base = base + bytes.len() as u32;
        pointers.push(long_entry(Tag::GPSInfoIFDPointer.number(), gps_base));
        bytes.extend(serialize_ifd(gps, gps_base));
    }
    (bytes, pointers)
}
