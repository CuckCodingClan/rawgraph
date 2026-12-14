//! Canon CR3 (ISO base media file): `moov` / Canon `uuid` box / CMT1 (TIFF IFD0), CMT2 (EXIF IFD),
//! CMT4 (GPS IFD). CMT3 (maker notes) is not read. The boxes sit right behind `ftyp`, inside the
//! first buffered chunk of a camera file.

use super::reader::Bytes;
use super::{tiff, Fields};

/// The Canon metadata box of `moov`: uuid 85c0b687-820f-11e0-8111-f4ce462b6a48.
pub(super) const CANON_UUID: [u8; 16] = [0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48];
/// More boxes than this on one level mark the file as broken (a CR3 has a handful).
const MAX_BOXES: usize = 64;

/// Header of the box at `pos` inside a parent ending at `end`: (type, payload start, box end).
fn header(src: &mut dyn Bytes, pos: u64, end: u64) -> Option<([u8; 4], u64, u64)> {
    let h = src.bytes(pos, 8)?;
    let size32 = u32::from_be_bytes(h.get(0..4)?.try_into().ok()?);
    let kind: [u8; 4] = h.get(4..8)?.try_into().ok()?;
    let (size, len) = match size32 {
        0 => (end.checked_sub(pos)?, 8),
        1 => (u64::from_be_bytes(src.bytes(pos.checked_add(8)?, 8)?.as_slice().try_into().ok()?), 16),
        n => (u64::from(n), 8),
    };
    let box_end = pos.checked_add(size)?;
    if size < len || box_end > end {
        return None;
    }
    Some((kind, pos + len, box_end))
}

/// Payload range of the first `kind` box (with the given uuid for `uuid` boxes) among the boxes
/// from `from` to `to`.
fn find_box(src: &mut dyn Bytes, from: u64, to: u64, kind: &[u8; 4], uuid: Option<&[u8; 16]>) -> Option<(u64, u64)> {
    let mut pos = from;
    for _ in 0..MAX_BOXES {
        if pos.checked_add(8)? > to {
            return None;
        }
        let (k, start, end) = header(src, pos, to)?;
        if &k == kind {
            match uuid {
                None => return Some((start, end)),
                Some(id) if src.bytes(start, 16).as_deref() == Some(&id[..]) => return Some((start.checked_add(16)?, end)),
                Some(_) => {}
            }
        }
        pos = end;
    }
    None
}

/// The capture fields of a CR3 of `len` bytes; `None` without the Canon box or a readable CMT1.
pub(super) fn read(src: &mut dyn Bytes, len: u64) -> Option<Fields> {
    let (moov, moov_end) = find_box(src, 0, len, b"moov", None)?;
    let (canon, canon_end) = find_box(src, moov, moov_end, b"uuid", Some(&CANON_UUID))?;
    let mut f = Fields::default();
    let (cmt1, _) = find_box(src, canon, canon_end, b"CMT1", None)?;
    let (t1, ifd0) = tiff::first_ifd(src, cmt1)?;
    tiff::apply(&t1, src, &ifd0, &mut f);
    if let Some((t2, exif)) = find_box(src, canon, canon_end, b"CMT2", None).and_then(|(cmt2, _)| tiff::first_ifd(&mut *src, cmt2)) {
        tiff::apply(&t2, src, &exif, &mut f);
    }
    let gps = find_box(src, canon, canon_end, b"CMT4", None).and_then(|(cmt4, _)| tiff::first_ifd(&mut *src, cmt4));
    f.gps = Some(gps.is_some_and(|(t4, g)| tiff::gps_position(&t4, src, &g)));
    Some(f)
}
