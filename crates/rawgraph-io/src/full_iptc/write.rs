use crate::IoError;

use super::{schema, Iptc, CHARSET, UTF8};

impl Iptc {
    pub(crate) fn encode(&self) -> Result<Option<Vec<u8>>, IoError> {
        let mut fields: Vec<_> = self.0.iter().filter(|f| (f.record, f.number) != CHARSET).collect();
        if fields.is_empty() { return Ok(None); }
        // Group records in IIM order, preserving the order of repeatable datasets.
        fields.sort_by_key(|field| (field.record, field.number));
        let mut bytes = Vec::new();
        let charset_at = fields.partition_point(|f| (f.record, f.number) < CHARSET);
        for (i, field) in fields.into_iter().enumerate() {
            if i == charset_at { dataset(&mut bytes, CHARSET, UTF8)?; }
            let converted;
            let value = if schema::is_text(field.record, field.number) && !field.bytes.is_ascii() {
                converted = field.text();
                converted.as_bytes()
            } else {
                &field.bytes
            };
            dataset(&mut bytes, (field.record, field.number), value)?;
        }
        if !self.0.iter().any(|f| (f.record, f.number) > CHARSET) {
            dataset(&mut bytes, CHARSET, UTF8)?;
        }
        Ok(Some(bytes))
    }
}

fn dataset(out: &mut Vec<u8>, (record, number): (u8, u8), value: &[u8]) -> Result<(), IoError> {
    out.extend_from_slice(&[0x1c, record, number]);
    if value.len() < 0x8000 {
        out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    } else {
        out.extend_from_slice(&0x8004u16.to_be_bytes());
        let len = u32::try_from(value.len()).map_err(|_| IoError::Io("IPTC dataset too large".into()))?;
        out.extend_from_slice(&len.to_be_bytes());
    }
    out.extend_from_slice(value);
    Ok(())
}

pub(crate) fn embed_jpeg(mut jpeg: Vec<u8>, data: &[u8]) -> Result<Vec<u8>, IoError> {
    const HEADER: &[u8] = b"Photoshop 3.0\0";
    if !jpeg.starts_with(&[0xff, 0xd8]) {
        return Err(IoError::Io("cannot add IPTC to a non-JPEG stream".into()));
    }
    let padded = data.len() + (data.len() & 1);
    let size = u16::try_from(2 + HEADER.len() + 12 + padded).map_err(|_| {
        IoError::Io("IPTC exceeds the JPEG APP13 limit; exclude large fields or choose another format".into())
    })?;
    let mut pos = 2;
    while let Some([0xff, 0xe0..=0xef, a, b]) = jpeg.get(pos..pos + 4) {
        let len = usize::from(u16::from_be_bytes([*a, *b]));
        if len < 2 || pos + len + 2 > jpeg.len() {
            return Err(IoError::Io("damaged JPEG segment while adding IPTC".into()));
        }
        pos += len + 2;
    }
    let mut segment = Vec::with_capacity(2 + usize::from(size));
    segment.extend_from_slice(&[0xff, 0xed]);
    segment.extend_from_slice(&size.to_be_bytes());
    segment.extend_from_slice(HEADER);
    segment.extend_from_slice(b"8BIM\x04\x04\0\0");
    segment.extend_from_slice(&(data.len() as u32).to_be_bytes());
    segment.extend_from_slice(data);
    if data.len() != padded { segment.push(0); }
    jpeg.splice(pos..pos, segment);
    Ok(jpeg)
}
