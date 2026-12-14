//! TIFF / EXIF IFD walking over a [`Bytes`] source: header, one IFD at a time, typed values.
//! Every offset is checked, every IFD is bounded ([`MAX_ENTRIES`]) and visited at most once.

use super::reader::{Bytes, MAX_LEN};
use super::Fields;

/// More entries than this mark an IFD as broken (real IFD0 / EXIF IFDs carry well under 300).
pub(super) const MAX_ENTRIES: usize = 1000;
/// Longest text value taken (makes, models, lens names and serials are far shorter).
const MAX_TEXT: usize = 1024;

/// TIFF magic numbers: classic TIFF (and every TIFF-based RAW but these), Panasonic RW2, Olympus ORF.
pub(super) const MAGIC_TIFF: u16 = 42;
pub(super) const MAGIC_RW2: u16 = 0x55;
const MAGIC_ORF: [u16; 2] = [0x4F52, 0x5352];

const EXIF_IFD: u16 = 0x8769;
const GPS_IFD: u16 = 0x8825;
/// Panasonic RW2 IFD0: ISO, used when the EXIF block has none.
const PANASONIC_ISO: u16 = 0x0017;

#[derive(Clone, Copy, Debug)]
pub(super) struct Entry {
    pub tag: u16,
    typ: u16,
    count: u32,
    /// The 4-byte value field as stored.
    value: [u8; 4],
}

/// One TIFF structure: byte order, magic, and the absolute position its offsets are relative to.
#[derive(Clone, Copy, Debug)]
pub(super) struct Tiff {
    pub le: bool,
    pub magic: u16,
    base: u64,
    pub ifd0: u64,
}

impl Tiff {
    /// The TIFF header at absolute position `base`; `None` without a valid byte order mark and magic.
    pub(super) fn at(src: &mut dyn Bytes, base: u64) -> Option<Tiff> {
        let h = src.bytes(base, 8)?;
        let le = match h.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let t = Tiff { le, magic: 0, base, ifd0: 0 };
        let magic = t.u16(h.get(2..4)?)?;
        if magic != MAGIC_TIFF && magic != MAGIC_RW2 && !MAGIC_ORF.contains(&magic) {
            return None;
        }
        Some(Tiff { magic, ifd0: u64::from(t.u32(h.get(4..8)?)?), ..t })
    }

    fn u16(&self, b: &[u8]) -> Option<u16> {
        let a: [u8; 2] = b.get(..2)?.try_into().ok()?;
        Some(if self.le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) })
    }

    fn u32(&self, b: &[u8]) -> Option<u32> {
        let a: [u8; 4] = b.get(..4)?.try_into().ok()?;
        Some(if self.le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) })
    }

    /// The entries of the IFD at `off` (relative to the TIFF start), read in one piece.
    pub(super) fn ifd(&self, src: &mut dyn Bytes, off: u64) -> Option<Vec<Entry>> {
        let at = self.base.checked_add(off)?;
        let n = usize::from(self.u16(&src.bytes(at, 2)?)?);
        if n == 0 || n > MAX_ENTRIES {
            return None;
        }
        let raw = src.bytes(at.checked_add(2)?, n.checked_mul(12)?)?;
        raw.as_chunks::<12>().0.iter()
            .map(|e| {
                Some(Entry {
                    tag: self.u16(e.get(0..2)?)?,
                    typ: self.u16(e.get(2..4)?)?,
                    count: self.u32(e.get(4..8)?)?,
                    value: e.get(8..12)?.try_into().ok()?,
                })
            })
            .collect()
    }

    /// The raw bytes of an entry's values (inline or at its offset); `None` for unknown types and
    /// values longer than the reader allows.
    fn data(&self, src: &mut dyn Bytes, e: &Entry) -> Option<Vec<u8>> {
        let unit: usize = match e.typ {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 => 4,
            5 | 10 | 12 => 8,
            _ => return None,
        };
        let len = unit.checked_mul(usize::try_from(e.count).ok()?)?;
        if len > MAX_LEN {
            return None;
        }
        if len <= 4 {
            return e.value.get(..len).map(<[u8]>::to_vec);
        }
        let off = u64::from(self.u32(&e.value)?);
        src.bytes(self.base.checked_add(off)?, len)
    }

    /// First value of a BYTE / SHORT / LONG entry.
    pub(super) fn uint(&self, e: &Entry) -> Option<u32> {
        match e.typ {
            1 => e.value.first().map(|v| u32::from(*v)),
            3 => self.u16(&e.value).map(u32::from),
            4 => self.u32(&e.value),
            _ => None,
        }
    }

    /// The first `max` values of a RATIONAL entry as (numerator, denominator).
    fn rationals(&self, src: &mut dyn Bytes, e: &Entry, max: usize) -> Option<Vec<(u32, u32)>> {
        if e.typ != 5 || e.count == 0 {
            return None;
        }
        let one = Entry { count: e.count.min(u32::try_from(max).ok()?), ..*e };
        let raw = self.data(src, &one)?;
        raw.as_chunks::<8>().0.iter().map(|r| Some((self.u32(r.get(0..4)?)?, self.u32(r.get(4..8)?)?))).collect()
    }

    fn rational(&self, src: &mut dyn Bytes, e: &Entry) -> Option<(u32, u32)> {
        self.rationals(src, e, 1)?.first().copied()
    }

    fn srational(&self, src: &mut dyn Bytes, e: &Entry) -> Option<(i32, i32)> {
        if e.typ != 10 {
            return None;
        }
        let (n, d) = self.rational(src, &Entry { typ: 5, ..*e })?;
        Some((n as i32, d as i32))
    }

    /// An ASCII value: the first non-empty NUL-separated part, trimmed of whitespace.
    pub(super) fn text(&self, src: &mut dyn Bytes, e: &Entry) -> Option<String> {
        if e.typ != 2 || e.count == 0 || e.count as usize > MAX_TEXT {
            return None;
        }
        let raw = self.data(src, e)?;
        raw.split(|b| *b == 0)
            .map(|p| String::from_utf8_lossy(p).trim().to_string())
            .find(|s| !s.is_empty())
    }
}

fn find(entries: &[Entry], tag: u16) -> Option<&Entry> {
    entries.iter().find(|e| e.tag == tag)
}

/// Takes the EXIF fields the capture record uses from one IFD (IFD0 and EXIF IFD tags never collide).
pub(super) fn apply(t: &Tiff, src: &mut dyn Bytes, entries: &[Entry], f: &mut Fields) {
    for e in entries {
        match e.tag {
            0x010F => f.make = t.text(src, e).or(f.make.take()),
            0x0110 => f.model = t.text(src, e).or(f.model.take()),
            0x0112 => f.orientation = t.uint(e).or(f.orientation),
            0x0131 => f.software = t.text(src, e).or(f.software.take()),
            0xC612 => f.dng = true,
            0x829A => f.exposure_time = t.rational(src, e).or(f.exposure_time),
            0x829D => f.fnumber = t.rational(src, e).or(f.fnumber),
            0x8822 => f.program = t.uint(e).or(f.program),
            0x8827 => f.iso_ratings = t.uint(e).or(f.iso_ratings),
            0x8832 => f.rei = t.uint(e).or(f.rei),
            0x8833 => f.iso_speed = t.uint(e).or(f.iso_speed),
            0x9003 => f.date_original = t.text(src, e).or(f.date_original.take()),
            0x9204 => f.bias = t.srational(src, e).or(f.bias),
            0x9207 => f.metering = t.uint(e).or(f.metering),
            0x9208 => f.light = t.uint(e).or(f.light),
            0x9209 => f.flash = t.uint(e).or(f.flash),
            0x920A => f.focal = t.rational(src, e).or(f.focal),
            0xA402 => f.exposure_mode = t.uint(e).or(f.exposure_mode),
            0xA403 => f.wb = t.uint(e).or(f.wb),
            0xA405 => f.focal_35 = t.uint(e).or(f.focal_35),
            0xA431 => f.body_serial = t.text(src, e).or(f.body_serial.take()),
            0xA434 => f.lens = t.text(src, e).or(f.lens.take()),
            0xA435 => f.lens_serial = t.text(src, e).or(f.lens_serial.take()),
            _ => {}
        }
    }
}

/// Whether a GPS IFD holds a usable position (the same test as the full read: valid references,
/// in range, not the 0/0 of a camera without a fix).
pub(super) fn gps_position(t: &Tiff, src: &mut dyn Bytes, gps: &[Entry]) -> bool {
    let mut letter = |tag| find(gps, tag).and_then(|e| t.text(&mut *src, e)).and_then(|s| s.chars().next());
    let (lat_ref, lon_ref) = (letter(1), letter(3));
    let mut dms = |tag| -> Vec<f64> {
        let v = find(gps, tag).and_then(|e| t.rationals(&mut *src, e, 3)).unwrap_or_default();
        v.iter().map(|&(n, d)| if d == 0 { f64::NAN } else { f64::from(n) / f64::from(d) }).collect()
    };
    let (lat, lon) = (dms(2), dms(4));
    crate::meta::gps_from_parts(&lat, lat_ref, &lon, lon_ref, None, false).is_some()
}

/// The TIFF header at `base` and its first IFD (CR3 metadata boxes are one IFD each).
pub(super) fn first_ifd(src: &mut dyn Bytes, base: u64) -> Option<(Tiff, Vec<Entry>)> {
    let t = Tiff::at(src, base)?;
    let entries = t.ifd(src, t.ifd0)?;
    Some((t, entries))
}

/// A whole TIFF-based file (or EXIF block) at `base`: IFD0, the EXIF IFD and the GPS position.
pub(super) fn read(src: &mut dyn Bytes, base: u64) -> Option<(Tiff, Fields)> {
    let (t, ifd0) = first_ifd(src, base)?;
    let mut f = Fields::default();
    apply(&t, src, &ifd0, &mut f);
    if t.magic == MAGIC_RW2 {
        f.panasonic_iso = find(&ifd0, PANASONIC_ISO).and_then(|e| t.uint(e));
    }
    // Only the two fixed pointers of IFD0 are followed, each at most once.
    let mut visited = vec![t.ifd0];
    if let Some(off) = find(&ifd0, EXIF_IFD).and_then(|e| t.uint(e)).map(u64::from).filter(|o| !visited.contains(o)) {
        visited.push(off);
        if let Some(exif) = t.ifd(src, off) {
            apply(&t, src, &exif, &mut f);
        }
    }
    let gps = find(&ifd0, GPS_IFD).and_then(|e| t.uint(e)).map(u64::from).filter(|o| !visited.contains(o));
    let gps_ifd = gps.and_then(|off| t.ifd(&mut *src, off));
    f.gps = Some(gps_ifd.is_some_and(|g| gps_position(&t, src, &g)));
    Some((t, f))
}
