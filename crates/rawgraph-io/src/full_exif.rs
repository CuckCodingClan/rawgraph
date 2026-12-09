//! Exportable source EXIF, distinct from the reduced capture metadata used by legacy exports.

use std::{fs::File, io::BufReader, path::Path};

use exif::{Context, In, Tag, Value};

mod edit;
mod edit_value;
mod tag_types;
pub(crate) use edit::is_exif_key;

/// The context in an `exif::Tag` identifies its IFD within the primary image.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FullExif {
    pub(crate) fields: Vec<ExifField>,
    pub(crate) iptc: crate::full_iptc::Iptc,
    pub(crate) xmp: crate::full_xmp::Xmp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExifField {
    pub(crate) tag: Tag,
    pub(crate) typ: u16,
    pub(crate) count: u32,
    /// TIFF value bytes, with numeric components in little-endian order.
    pub(crate) data: Vec<u8>,
}

impl FullExif {
    /// Read source EXIF without decoding pixels. Recover valid fields from a partly damaged IFD.
    pub fn read(path: &Path) -> Result<Self, exif::Error> {
        let exif = exif::Reader::new()
            .continue_on_error(true)
            .read_from_container(&mut BufReader::new(File::open(path)?))
            .or_else(|e| e.distill_partial_result(|_| {}))?;
        Ok(Self::from_exif(&exif))
    }

    pub(crate) fn from_exif(exif: &exif::Exif) -> Self {
        Self {
            fields: exif.fields()
                .filter(|f| f.ifd_num == In::PRIMARY && copyable(f.tag))
                .filter_map(|f| {
                    let mut field = ExifField::from_value(f.tag, &f.value)?;
                    if !exif.little_endian() && field.typ == 7 {
                        field.normalize_undefined_order();
                    }
                    Some(field)
                })
                .collect(),
            ..Default::default()
        }
    }
}

pub(crate) fn copyable(tag: Tag) -> bool {
    match tag.context() {
        Context::Tiff => !matches!(tag.number(),
            // Image layout, source offsets and encoding, all owned by the output encoder.
            0x00fe | 0x00ff | 0x0100..=0x0103 | 0x0106 | 0x010a | 0x0111..=0x0112 |
            0x0115..=0x0117 | 0x011c | 0x0120..=0x0121 | 0x0122..=0x0125 | 0x012d |
            0x013d..=0x0140 | 0x0142..=0x0145 | 0x014a | 0x0152..=0x015b |
            0x0200..=0x0209 | 0x0211..=0x0214 | 0x8769 | 0x8825 |
            // XMP, IPTC, Photoshop resources and the colour profile are separate export concerns.
            0x02bc | 0x83bb | 0x8649 | 0x8773
        ),
        // MakerNote contains vendor offsets that may still point into the source file after relocation.
        Context::Exif => !matches!(tag, Tag::MakerNote | Tag::InteropIFDPointer | Tag::ColorSpace |
            Tag::PixelXDimension | Tag::PixelYDimension),
        Context::Gps | Context::Interop => true,
        _ => false,
    }
}

impl ExifField {
    fn normalize_undefined_order(&mut self) {
        // Unlike other opaque payloads, these EXIF-defined structures contain values whose
        // endianness inherits from the containing TIFF header.
        match self.tag {
            Tag::CFAPattern if self.data.len() >= 4 => {
                self.data.swap(0, 1);
                self.data.swap(2, 3);
            }
            Tag::UserComment | Tag::GPSProcessingMethod | Tag::GPSAreaInformation
                if self.data.starts_with(b"UNICODE\0") && !self.data[8..].starts_with(&[0xfe, 0xff])
                    && !self.data[8..].starts_with(&[0xff, 0xfe]) =>
            {
                for pair in self.data[8..].as_chunks_mut::<2>().0 {
                    pair.swap(0, 1);
                }
            }
            _ => {}
        }
    }

    fn from_value(tag: Tag, value: &Value) -> Option<Self> {
        macro_rules! numbers {
            ($typ:expr, $v:expr) => {
                ($typ, $v.len(), $v.iter().flat_map(|x| x.to_le_bytes()).collect())
            };
        }
        macro_rules! rationals {
            ($typ:expr, $v:expr) => {
                ($typ, $v.len(), $v.iter().flat_map(|x| {
                    x.num.to_le_bytes().into_iter().chain(x.denom.to_le_bytes())
                }).collect())
            };
        }
        let (typ, count, data) = match value {
            Value::Byte(v) => (1, v.len(), v.clone()),
            Value::Ascii(v) => {
                let data: Vec<u8> = v.iter().flat_map(|s| s.iter().copied().chain([0])).collect();
                (2, data.len(), data)
            }
            Value::Short(v) => numbers!(3, v),
            Value::Long(v) => numbers!(4, v),
            Value::Rational(v) => rationals!(5, v),
            Value::SByte(v) => numbers!(6, v),
            Value::Undefined(v, _) => (7, v.len(), v.clone()),
            Value::SShort(v) => numbers!(8, v),
            Value::SLong(v) => numbers!(9, v),
            Value::SRational(v) => rationals!(10, v),
            Value::Float(v) => numbers!(11, v),
            Value::Double(v) => numbers!(12, v),
            // No safe way to know the width of an unknown type or relocate an IFD offset.
            Value::Unknown(_, _, _) => return None,
        };
        Some(Self { tag, typ, count: u32::try_from(count).ok()?, data })
    }
}
