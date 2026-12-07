//! Camera roll and pitch from maker notes (and DJI XMP), read from the head of a file without decoding.
//!
//! Supported: Canon (LevelInfo, tag 0x4059, JPEG / CR2 / CR3), Panasonic (0x0090 / 0x0091), OM System /
//! Olympus (CameraSettings 0x0903 / 0x0904), Fujifilm (0x144D roll only) and DJI gimbal angles from XMP.
//! Angles are in degrees; the sign follows ExifTool's "clockwise roll, upward pitch" where the maker
//! table says so. Anything unreadable gives `None` (never an error).

use std::io::Read;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Angles {
    pub roll: Option<f32>,
    pub pitch: Option<f32>,
}

/// How much of the file head is looked at.
pub(crate) const HEAD: u64 = 1 << 20;

struct Rd<'a> {
    b: &'a [u8],
    le: bool,
}

#[derive(Clone, Copy)]
struct Ent {
    tag: u16,
    typ: u16,
    count: u32,
    /// Absolute position of the 4-byte value field.
    val: usize,
}

impl<'a> Rd<'a> {
    fn u16(&self, p: usize) -> Option<u16> {
        let a: [u8; 2] = self.b.get(p..p.checked_add(2)?)?.try_into().ok()?;
        Some(if self.le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) })
    }
    fn u32(&self, p: usize) -> Option<u32> {
        let a: [u8; 4] = self.b.get(p..p.checked_add(4)?)?.try_into().ok()?;
        Some(if self.le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) })
    }
    fn entries(&self, ifd: usize) -> Option<Vec<Ent>> {
        let n = self.u16(ifd)? as usize;
        if n > 600 {
            return None;
        }
        (0..n)
            .map(|i| {
                let p = ifd.checked_add(2)?.checked_add(i * 12)?;
                Some(Ent { tag: self.u16(p)?, typ: self.u16(p.checked_add(2)?)?, count: self.u32(p.checked_add(4)?)?, val: p.checked_add(8)? })
            })
            .collect()
    }
    /// Absolute position of the data of `e` (offsets are relative to `base`).
    fn data(&self, e: &Ent, base: usize) -> Option<usize> {
        let size: usize = match e.typ {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 => 4,
            5 | 10 | 12 => 8,
            _ => return None,
        };
        if size.checked_mul(e.count as usize)? <= 4 {
            Some(e.val)
        } else {
            base.checked_add(self.u32(e.val)? as usize)
        }
    }
    fn i16_at(&self, p: usize) -> Option<i16> {
        self.u16(p).map(|v| v as i16)
    }
    fn i32_at(&self, p: usize) -> Option<i32> {
        self.u32(p).map(|v| v as i32)
    }
}

fn find(e: &[Ent], tag: u16) -> Option<Ent> {
    e.iter().find(|x| x.tag == tag).copied()
}

fn plausible(a: Angles) -> Angles {
    let ok = |v: Option<f32>, lim: f32| v.filter(|x| x.is_finite() && x.abs() <= lim);
    Angles { roll: ok(a.roll, 180.0), pitch: ok(a.pitch, 90.0) }
}

/// Angles from the Exif TIFF block (`tiff` starts at the TIFF header).
pub fn from_exif_tiff(tiff: &[u8]) -> Angles {
    parse_tiff(tiff).map(plausible).unwrap_or_default()
}

fn parse_tiff(tiff: &[u8]) -> Option<Angles> {
    let le = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let rd = Rd { b: tiff, le };
    let ifd0 = rd.entries(rd.u32(4)? as usize)?;
    let text = |e: Ent| -> Option<String> {
        let p = rd.data(&e, 0)?;
        let s = tiff.get(p..p.checked_add(e.count as usize)?)?;
        Some(String::from_utf8_lossy(s).trim_end_matches('\0').to_ascii_lowercase())
    };
    let make = find(&ifd0, 0x010F).and_then(text).unwrap_or_default();
    let exif_ptr = find(&ifd0, 0x8769)?;
    let exif = rd.entries(rd.u32(exif_ptr.val)? as usize)?;
    let mn = find(&exif, 0x927C)?;
    let start = rd.data(&mn, 0)?;
    let end = start.checked_add(mn.count as usize)?.min(tiff.len());
    let note = tiff.get(start..end)?;
    if make.contains("canon") {
        canon(&rd, start)
    } else if make.contains("panasonic") || make.contains("leica") && note.starts_with(b"Panasonic") {
        panasonic(&rd, note, start)
    } else if make.contains("olympus") || make.contains("om digital") || make.contains("om system") {
        olympus(note, start, tiff)
    } else if make.contains("fuji") {
        fuji(note)
    } else {
        None
    }
}

fn canon(rd: &Rd, start: usize) -> Option<Angles> {
    let ents = rd.entries(start)?;
    let e = find(&ents, 0x4059)?;
    // int32s (SLONG, 9) or int32u (LONG, 4) array: index 4 roll, index 5 pitch, in tenths of a degree, 0..360 wrapped.
    if !matches!(e.typ, 4 | 9) {
        return None;
    }
    let p = rd.data(&e, 0)?;
    let conv = |i: usize| -> Option<f32> {
        let mut v = rd.i32_at(p.checked_add(i * 4)?)? as f32;
        if v > 1800.0 {
            v -= 3600.0;
        }
        Some(v / 10.0)
    };
    if e.count < 6 {
        return None;
    }
    Some(Angles { roll: conv(4).map(|v| -v), pitch: conv(5) })
}

fn panasonic(rd: &Rd, note: &[u8], start: usize) -> Option<Angles> {
    if !note.starts_with(b"Panasonic") {
        return None;
    }
    let ents = rd.entries(start.checked_add(12)?)?;
    let get = |tag| find(&ents, tag).and_then(|e| rd.i16_at(rd.data(&e, 0)?));
    Some(Angles { roll: get(0x90).map(|v| v as f32 / 10.0), pitch: get(0x91).map(|v| -(v as f32) / 10.0) })
}

fn olympus(note: &[u8], start: usize, tiff: &[u8]) -> Option<Angles> {
    // "OLYMPUS\0" + "II" + version (12 bytes) or "OM SYSTEM\0\0\0" + "II" + version (16 bytes); offsets are
    // relative to the start of the maker note.
    let ifd_at = if note.starts_with(b"OLYMPUS\0") { 12 } else if note.starts_with(b"OM SYSTEM\0") { 16 } else { return None };
    let le = match note.get(ifd_at - 4..ifd_at - 2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let rd = Rd { b: tiff, le };
    let ents = rd.entries(start.checked_add(ifd_at)?)?;
    let cam = find(&ents, 0x2020)?;
    // CameraSettings is an IFD: the value is an offset from the maker note start.
    let sub = rd.entries(start.checked_add(rd.u32(cam.val)? as usize)?)?;
    let pair = |tag: u16| -> Option<(i16, i16)> {
        let e = find(&sub, tag)?;
        let p = rd.data(&e, start)?;
        Some((rd.i16_at(p)?, rd.i16_at(p.checked_add(2)?)?))
    };
    // The second value is 1 when the level gauge was on.
    let roll = pair(0x903).filter(|p| p.1 == 1).map(|p| -(p.0 as f32) / 10.0);
    let pitch = pair(0x904).filter(|p| p.1 == 1).map(|p| p.0 as f32 / 10.0);
    Some(Angles { roll, pitch })
}

fn fuji(note: &[u8]) -> Option<Angles> {
    // "FUJIFILM" + little-endian offset of the IFD from the start of the note; always little endian.
    if !note.starts_with(b"FUJIFILM") {
        return None;
    }
    let rd = Rd { b: note, le: true };
    let ents = rd.entries(rd.u32(8)? as usize)?;
    let e = find(&ents, 0x144D)?;
    let p = rd.data(&e, 0)?;
    let (n, d) = (rd.i32_at(p)?, rd.i32_at(p.checked_add(4)?)?);
    (d != 0).then(|| Angles { roll: Some(n as f32 / d as f32), pitch: None })
}

/// DJI drones record the gimbal angles as XMP attributes.
pub fn dji_xmp(buf: &[u8]) -> Angles {
    let num = |key: &[u8]| -> Option<f32> {
        let pos = buf.windows(key.len()).position(|w| w == key)?.checked_add(key.len())?;
        let rest = buf.get(pos..pos.checked_add(24)?.min(buf.len()))?;
        let rest = rest.strip_prefix(b"=\"").or_else(|| rest.strip_prefix(b">"))?;
        let end = rest.iter().position(|c| !(c.is_ascii_digit() || *c == b'-' || *c == b'+' || *c == b'.'))?;
        std::str::from_utf8(&rest[..end]).ok()?.trim_start_matches('+').parse().ok()
    };
    plausible(Angles { roll: num(b"drone-dji:GimbalRollDegree"), pitch: num(b"drone-dji:GimbalPitchDegree") })
}

/// Angles from the head of a file handle that is open already (read from its current position).
pub fn from_reader(r: impl Read) -> Angles {
    let mut head = Vec::new();
    if r.take(HEAD).read_to_end(&mut head).is_err() {
        return Angles::default();
    }
    from_head(&head)
}

/// The Exif TIFF blocks of the APP1 segments of a JPEG that starts at `jpeg[0]`.
fn jpeg_exif_blocks(jpeg: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut p = 2;
    while p + 4 <= jpeg.len() && jpeg[p] == 0xFF {
        let marker = jpeg[p + 1];
        let len = u16::from_be_bytes([jpeg[p + 2], jpeg[p + 3]]) as usize;
        if marker == 0xE1 && jpeg.get(p + 4..p + 10) == Some(b"Exif\0\0") {
            if let Some(t) = jpeg.get(p + 10..p + 2 + len) {
                out.push(t);
            }
        }
        if marker == 0xDA || len < 2 {
            break;
        }
        p += 2 + len;
    }
    out
}

/// Angles from the first `HEAD` bytes of a file.
pub fn from_head(head: &[u8]) -> Angles {
    let found = |a: Angles| a.roll.is_some() || a.pitch.is_some();
    let mut tiffs: Vec<&[u8]> = Vec::new();
    if head.starts_with(&[0xFF, 0xD8]) {
        tiffs = jpeg_exif_blocks(head);
    } else if head.starts_with(b"FUJIFILMCCD-RAW") {
        // Fujifilm RAF: the Exif (and with it the maker note) sits in the embedded JPEG whose offset is
        // stored big endian at byte 84.
        let at = head.get(84..88).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
        if let Some(jpeg) = at.and_then(|o| head.get(o..)).filter(|j| j.starts_with(&[0xFF, 0xD8])) {
            tiffs = jpeg_exif_blocks(jpeg);
        }
    } else if head.get(4..8) == Some(b"ftyp") {
        // CR3 (ISO base media): the Canon maker note sits in a 'CMT3' box as a bare TIFF whose IFD0 is the
        // note itself (there is no single TIFF with Make and note together).
        if let Some(pos) = head.windows(4).position(|w| w == b"CMT3") {
            if let Some(a) = canon_note_only(&head[pos + 4..]).filter(|a| found(*a)) {
                return plausible(a);
            }
        }
    } else {
        // TIFF-like RAW containers (the magic of RW2 / ORF differs from 42, the layout is the same).
        tiffs.push(head);
    }
    for t in tiffs {
        let a = from_exif_tiff(t);
        if found(a) {
            return a;
        }
    }
    dji_xmp(head)
}

/// The CMT3 box is a bare TIFF whose IFD0 is the Canon maker note itself.
fn canon_note_only(tiff: &[u8]) -> Option<Angles> {
    let le = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let rd = Rd { b: tiff, le };
    canon(&rd, rd.u32(4)? as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds an Exif TIFF (little endian) with Make, an Exif IFD and a MakerNote whose bytes are given
    /// by `note(base)`, where `base` is the absolute position the note will have.
    fn tiff_with_note(make: &str, note: impl FnOnce(usize) -> Vec<u8>) -> Vec<u8> {
        let mut t = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
        // IFD0 at 8: 2 entries (Make, ExifIFD).
        let make_bytes = format!("{make}\0");
        let ifd0_len = 2 + 2 * 12 + 4;
        let make_at = 8 + ifd0_len;
        let exif_at = make_at + make_bytes.len();
        t.extend_from_slice(&2u16.to_le_bytes());
        for (tag, typ, count, val) in [(0x010Fu16, 2u16, make_bytes.len() as u32, make_at as u32), (0x8769, 4, 1, exif_at as u32)] {
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&typ.to_le_bytes());
            t.extend_from_slice(&count.to_le_bytes());
            t.extend_from_slice(&val.to_le_bytes());
        }
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend_from_slice(make_bytes.as_bytes());
        assert_eq!(t.len(), exif_at);
        let note_at = exif_at + 2 + 12 + 4;
        let n = note(note_at);
        t.extend_from_slice(&1u16.to_le_bytes());
        for v in [0x927Cu16.to_le_bytes().to_vec(), 7u16.to_le_bytes().to_vec(), (n.len() as u32).to_le_bytes().to_vec(), (note_at as u32).to_le_bytes().to_vec()] {
            t.extend_from_slice(&v);
        }
        t.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(t.len(), note_at);
        t.extend_from_slice(&n);
        t
    }

    fn ifd(entries: &[(u16, u16, u32, [u8; 4])], tail: &[u8]) -> Vec<u8> {
        let mut v = (entries.len() as u16).to_le_bytes().to_vec();
        for (tag, typ, count, val) in entries {
            v.extend_from_slice(&tag.to_le_bytes());
            v.extend_from_slice(&typ.to_le_bytes());
            v.extend_from_slice(&count.to_le_bytes());
            v.extend_from_slice(val);
        }
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(tail);
        v
    }

    #[test]
    fn panasonic_roll_and_pitch() {
        let t = tiff_with_note("Panasonic", |_| {
            let mut n = b"Panasonic\0\0\0".to_vec();
            n.extend(ifd(&[(0x90, 3, 1, [(-23i16).to_le_bytes()[0], (-23i16).to_le_bytes()[1], 0, 0]), (0x91, 3, 1, [(55i16).to_le_bytes()[0], 0, 0, 0])], &[]));
            n
        });
        let a = from_exif_tiff(&t);
        assert_eq!((a.roll, a.pitch), (Some(-2.3), Some(-5.5)));
    }

    #[test]
    fn canon_level_info_wraps_and_negates() {
        let t = tiff_with_note("Canon", |note_at| {
            // Maker note IFD at note start: one entry 0x4059 -> int32s[6] stored after the IFD.
            let data_at = note_at + 2 + 12 + 4;
            let mut n = ifd(&[(0x4059, 9, 6, (data_at as u32).to_le_bytes())], &[]);
            for v in [0i32, 0, 0, 0, 3590, 25] {
                n.extend_from_slice(&v.to_le_bytes());
            }
            n
        });
        let a = from_exif_tiff(&t);
        // 3590 -> -1.0 degrees, negated for clockwise = +1.0; pitch 2.5.
        assert_eq!((a.roll, a.pitch), (Some(1.0), Some(2.5)));
    }

    #[test]
    fn olympus_needs_the_level_gauge() {
        let build = |gauge: i16| {
            tiff_with_note("OLYMPUS CORPORATION", move |_| {
                // Layout (offsets from the note start): header 12, IFD (1 entry) 18 bytes -> sub IFD at 30.
                let mut n = b"OLYMPUS\0II\x03\0".to_vec();
                n.extend(ifd(&[(0x2020, 4, 1, 30u32.to_le_bytes())], &[]));
                assert_eq!(n.len(), 30);
                let enc = |a: i16, b: i16| {
                    let mut v = a.to_le_bytes().to_vec();
                    v.extend_from_slice(&b.to_le_bytes());
                    v
                };
                let (r, p) = (enc(35, gauge), enc(-120, gauge));
                // Two int16 values fit the 4-byte value field.
                n.extend(ifd(&[(0x903, 8, 2, [r[0], r[1], r[2], r[3]]), (0x904, 8, 2, [p[0], p[1], p[2], p[3]])], &[]));
                n
            })
        };
        let a = from_exif_tiff(&build(1));
        assert_eq!((a.roll, a.pitch), (Some(-3.5), Some(-12.0)));
        assert_eq!(from_exif_tiff(&build(0)), Angles::default());
    }

    #[test]
    fn fuji_roll_is_a_rational() {
        let t = tiff_with_note("FUJIFILM", |_| {
            let mut n = b"FUJIFILM".to_vec();
            n.extend_from_slice(&12u32.to_le_bytes());
            let data_at = 12 + 2 + 12 + 4;
            n.extend(ifd(&[(0x144D, 10, 1, (data_at as u32).to_le_bytes())], &[]));
            n.extend_from_slice(&(-25i32).to_le_bytes());
            n.extend_from_slice(&10i32.to_le_bytes());
            n
        });
        assert_eq!(from_exif_tiff(&t).roll, Some(-2.5));
    }

    #[test]
    fn jpeg_wrapper_dji_and_garbage() {
        let t = tiff_with_note("Panasonic", |_| {
            let mut n = b"Panasonic\0\0\0".to_vec();
            n.extend(ifd(&[(0x90, 3, 1, [10, 0, 0, 0])], &[]));
            n
        });
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(&((t.len() + 8) as u16).to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&t);
        assert_eq!(from_head(&jpeg).roll, Some(1.0));
        let xmp = b"<x drone-dji:GimbalRollDegree=\"+1.40\" drone-dji:GimbalPitchDegree=\"-90.00\" />";
        let a = from_head(xmp);
        assert_eq!((a.roll, a.pitch), (Some(1.4), Some(-90.0)));
        assert_eq!(from_head(b"nothing here"), Angles::default());
        assert_eq!(from_head(&[]), Angles::default());
        // Out-of-range values are dropped.
        assert_eq!(dji_xmp(b"drone-dji:GimbalRollDegree=\"400\"").roll, None);
    }

    #[test]
    fn fuji_raf_reads_the_embedded_jpeg_and_canon_checks_the_type() {
        let t = tiff_with_note("FUJIFILM", |_| {
            let mut n = b"FUJIFILM".to_vec();
            n.extend_from_slice(&12u32.to_le_bytes());
            let data_at = 12 + 2 + 12 + 4;
            n.extend(ifd(&[(0x144D, 10, 1, (data_at as u32).to_le_bytes())], &[]));
            n.extend_from_slice(&(35i32).to_le_bytes());
            n.extend_from_slice(&10i32.to_le_bytes());
            n
        });
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(&((t.len() + 8) as u16).to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&t);
        let mut raf = b"FUJIFILMCCD-RAW 0201".to_vec();
        raf.resize(84, 0);
        raf.extend_from_slice(&160u32.to_be_bytes());
        raf.resize(160, 0);
        raf.extend_from_slice(&jpeg);
        assert_eq!(from_head(&raf).roll, Some(3.5));
        // A Canon LevelInfo of the wrong type is ignored.
        let bad = tiff_with_note("Canon", |note_at| {
            let data_at = note_at + 2 + 12 + 4;
            let mut n = ifd(&[(0x4059, 3, 6, (data_at as u32).to_le_bytes())], &[]);
            n.extend_from_slice(&[0; 24]);
            n
        });
        assert_eq!(from_exif_tiff(&bad), Angles::default());
    }
}
