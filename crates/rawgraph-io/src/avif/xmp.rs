//! Add an HEIF MIME metadata item to our `avif-serialize` output (which only supports Exif).
use crate::IoError;

#[cfg(test)]
mod tests;

const ITEM: u16 = 4; // encoder: image = 1, alpha = 2 (not used here), Exif = 3
const MIME: &[u8] = b"application/rdf+xml\0";

pub(super) fn embed(file: &[u8], packet: &[u8]) -> Result<Vec<u8>, IoError> {
    add_item(file, packet).ok_or_else(|| IoError::Io("AVIF XMP: unexpected encoder container structure or file too large".into()))
}

fn u16_at(data: &[u8]) -> Option<u16> { Some(u16::from_be_bytes(data.get(..2)?.try_into().ok()?)) }
fn u32_at(data: &[u8]) -> Option<u32> { Some(u32::from_be_bytes(data.get(..4)?.try_into().ok()?)) }

fn boxes(data: &[u8]) -> impl Iterator<Item = Option<(&[u8], &[u8])>> {
    let mut remaining = data;
    std::iter::from_fn(move || {
        if remaining.is_empty() { return None; }
        let parsed = (|| {
            let size = u32_at(remaining)? as usize;
            if size < 8 { return None; }
            let (item, tail) = remaining.split_at_checked(size)?;
            remaining = tail;
            Some((&item[4..8], &item[8..]))
        })();
        if parsed.is_none() { remaining = &[]; }
        Some(parsed)
    })
}

fn push_box(out: &mut Vec<u8>, name: &[u8], data: &[u8]) -> Option<()> {
    out.extend_from_slice(&u32::try_from(data.len().checked_add(8)?).ok()?.to_be_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(data);
    Some(())
}

fn add_item(file: &[u8], packet: &[u8]) -> Option<Vec<u8>> {
    let meta = super::find_box(file, b"meta")?;
    let (mdat_start, mdat_end) = super::find_box(file, b"mdat")?;
    // avif-serialize produces exactly ftyp, meta and mdat (64-bit or reordered boxes not expected).
    if meta.1 + 8 != mdat_start || mdat_end != file.len() || file.get(meta.0..meta.0 + 4)? != [0; 4] { return None; }
    let payload = &file[meta.0 + 4..meta.1];
    let has_iref = boxes(payload).any(|b| b.is_some_and(|(kind, _)| kind == b"iref"));
    let mut infe = vec![2, 0, 0, 0];
    infe.extend_from_slice(&ITEM.to_be_bytes());
    infe.extend_from_slice(b"\0\0mimeXMP\0");
    infe.extend_from_slice(MIME);
    infe.push(0); // empty content_encoding
    let mut item_info = Vec::new();
    push_box(&mut item_info, b"infe", &infe)?;
    let mut reference = Vec::new();
    push_box(&mut reference, b"cdsc", &[0, ITEM as u8, 0, 1, 0, 1])?;
    let growth = item_info.len() + reference.len() + 14 + if has_iref { 0 } else { 12 };
    let shift = u32::try_from(growth).ok()?;
    let offset = u32::try_from(mdat_end).ok()?.checked_add(shift)?;
    let mut new_meta = vec![0; 4];
    let (mut info, mut loc) = (false, false);
    for child in boxes(payload) {
        let (kind, data) = child?;
        let new = match kind {
            b"iinf" if data.starts_with(&[0; 4]) => {
                info = true;
                let mut out = data.to_vec();
                out[4..6].copy_from_slice(&u16_at(data.get(4..)?)?.checked_add(1)?.to_be_bytes());
                out.extend_from_slice(&item_info);
                out
            }
            b"iref" if data.starts_with(&[0; 4]) => [data, &reference].concat(),
            b"iloc" => {
                loc = true;
                locations(data, shift, offset, u32::try_from(packet.len()).ok()?)?
            }
            b"iinf" | b"iref" => return None,
            _ => data.to_vec(),
        };
        push_box(&mut new_meta, kind, &new)?;
    }
    if !has_iref { push_box(&mut new_meta, b"iref", &[&[0; 4][..], &reference].concat())?; }
    if !info || !loc || new_meta.len() != meta.1 - meta.0 + growth { return None; }
    let mut out = file.get(..meta.0.checked_sub(8)?)?.to_vec();
    push_box(&mut out, b"meta", &new_meta)?;
    let mdat_size = 8 + mdat_end - mdat_start + packet.len();
    out.extend_from_slice(&u32::try_from(mdat_size).ok()?.to_be_bytes());
    out.extend_from_slice(b"mdat");
    out.extend_from_slice(&file[mdat_start..mdat_end]);
    out.extend_from_slice(packet);
    Some(out)
}

fn locations(data: &[u8], shift: u32, offset: u32, length: u32) -> Option<Vec<u8>> {
    // iloc v0: absolute u32 offsets, u32 lengths, no base offset or external data reference.
    if !data.starts_with(&[0, 0, 0, 0, 0x44, 0]) { return None; }
    let count = u16_at(data.get(6..)?)?;
    let mut out = data.to_vec();
    out[6..8].copy_from_slice(&count.checked_add(1)?.to_be_bytes());
    let mut pos = 8;
    for _ in 0..count {
        let extents = u16_at(data.get(pos + 4..)?)?;
        pos += 6;
        for _ in 0..extents {
            let off = u32_at(data.get(pos..)?)?.checked_add(shift)?;
            out.get_mut(pos..pos + 4)?.copy_from_slice(&off.to_be_bytes());
            pos += 8;
        }
    }
    if pos != data.len() { return None; }
    out.extend_from_slice(&ITEM.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(&offset.to_be_bytes());
    out.extend_from_slice(&length.to_be_bytes());
    Some(out)
}
