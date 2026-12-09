//! IPTC Information Interchange Model datasets shared by the inspector and export writer.
use std::path::Path;

mod container;
mod edit;
mod schema;
mod write;
#[cfg(test)]
mod tests;
pub(crate) use write::embed_jpeg;

pub(crate) fn is_keywords(key: &rawgraph_core::MetaKey) -> bool {
    key.group == "IPTC" && schema::id(&key.name) == Some(edit::KEYWORDS)
}

const UTF8: &[u8] = b"\x1b%G";
const CHARSET: (u8, u8) = (1, 90);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Iptc(pub(crate) Vec<Dataset>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Dataset {
    pub(crate) record: u8,
    pub(crate) number: u8,
    pub(crate) bytes: Vec<u8>,
    pub(crate) repeatable: bool,
    utf8: bool,
}

impl Dataset {
    pub(crate) fn name(&self) -> String {
        schema::name(self.record, self.number).map_or_else(
            || format!("{}:{}", self.record, self.number), str::to_owned,
        )
    }

    pub(crate) fn text(&self) -> String {
        if self.utf8 {
            String::from_utf8_lossy(&self.bytes).into_owned()
        } else {
            self.bytes.iter().copied().map(char::from).collect()
        }
    }

    pub(crate) fn xmp_value(&self) -> String {
        let value = if schema::is_text(self.record, self.number) { self.text() } else { self.hex(None) };
        format!("{}:{}={value}", self.record, self.number)
    }

    fn hex(&self, limit: Option<usize>) -> String {
        use std::fmt::Write;
        let mut out = String::from("0x");
        let limit = limit.unwrap_or(self.bytes.len());
        for b in self.bytes.iter().take(limit) { let _ = write!(out, "{b:02x}"); }
        if self.bytes.len() > limit { out.push_str(" … [truncated]"); }
        out
    }

    pub(crate) fn display(&self) -> String {
        if schema::is_text(self.record, self.number) { self.text() } else { self.hex(Some(1024)) }
    }
}

impl Iptc {
    pub(crate) fn read(path: &Path) -> Self {
        container::read(path).unwrap_or_default()
    }

    pub(crate) fn parse(mut input: &[u8]) -> Self {
        let mut fields = Vec::new();
        let mut utf8 = false;
        while let [0x1c, record, number, a, b, rest @ ..] = input {
            let (record, number) = (*record, *number);
            let size = u16::from_be_bytes([*a, *b]);
            let (len, rest) = if size & 0x8000 == 0 {
                (usize::from(size), rest)
            } else {
                let n = usize::from(size & 0x7fff);
                if !(1..=4).contains(&n) || rest.len() < n { break; }
                let len = rest[..n].iter().fold(0usize, |len, &b| (len << 8) | usize::from(b));
                (len, &rest[n..])
            };
            let Some((bytes, remaining)) = rest.split_at_checked(len) else { break };
            if (record, number) == CHARSET {
                utf8 = bytes == UTF8;
            }
            fields.push(Dataset {
                record, number, bytes: bytes.to_vec(), repeatable: schema::repeatable(record, number), utf8: false,
            });
            input = remaining;
        }
        // The character set designator applies to the whole block, not just later datasets.
        for field in &mut fields { field.utf8 = utf8; }
        Self(fields)
    }

    pub(crate) fn parse_app13(mut input: &[u8]) -> Self {
        let Some(rest) = input.strip_prefix(b"Photoshop 3.0\0") else { return Self::default() };
        input = rest;
        let mut fields = Vec::new();
        while let [b'8', b'B', b'I', b'M', a, b, name_len, ..] = input {
            let size_pos = 6 + (usize::from(*name_len) + 1).next_multiple_of(2);
            let Some(size) = input.get(size_pos..size_pos + 4).and_then(|b| b.try_into().ok()) else { break };
            let size = u32::from_be_bytes(size) as usize;
            let Some((data, rest)) = input[size_pos + 4..].split_at_checked(size) else { break };
            if [*a, *b] == [4, 4] { fields.extend(Self::parse(data).0); }
            let Some(rest) = rest.get((size & 1)..) else { break };
            input = rest;
        }
        Self(fields)
    }
}
