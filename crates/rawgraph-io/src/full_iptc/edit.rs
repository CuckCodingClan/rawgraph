use rawgraph_core::{FieldEdit, MetaEdits};

use super::{schema, Dataset, Iptc, CHARSET};

pub(super) const KEYWORDS: (u8, u8) = (2, 25);

impl Iptc {
    pub(crate) fn apply(&mut self, edits: &MetaEdits, resolve: &mut impl FnMut(&str) -> String, warnings: &mut Vec<String>) {
        if edits.strip_all { self.0.clear(); }
        for (key, edit) in edits.fields.iter().filter(|(k, _)| k.group == "IPTC") {
            let Some((record, number)) = schema::id(&key.name).filter(|id| *id != CHARSET) else {
                if matches!(edit, FieldEdit::Set(_)) { warnings.push(format!("IPTC {} cannot be written", key.name)); }
                continue;
            };
            let mut values = Vec::new();
            if let FieldEdit::Set(text) = edit {
                let text = resolve(text);
                values = if (record, number) == KEYWORDS {
                    crate::meta_apply::parse_keywords(&text).into_iter().map(String::into_bytes).collect()
                } else if schema::is_text(record, number) {
                    vec![text.into_bytes()]
                } else if let Some(bytes) = hex(&text) {
                    vec![bytes]
                } else {
                    warnings.push(format!("IPTC {} needs a hexadecimal value (0x…); left unchanged", key.name));
                    continue;
                };
            }
            self.replace(record, number, values);
        }
    }

    pub(crate) fn set_keywords(&mut self, keywords: &[String]) {
        if !keywords.is_empty() {
            self.replace(KEYWORDS.0, KEYWORDS.1, keywords.iter().map(|k| k.as_bytes().to_vec()));
        }
    }

    fn replace(&mut self, record: u8, number: u8, values: impl IntoIterator<Item = Vec<u8>>) {
        let same = |f: &Dataset| (f.record, f.number) == (record, number);
        let pos = self.0.iter().position(same).unwrap_or(self.0.len());
        self.0.retain(|f| !same(f));
        let repeatable = schema::repeatable(record, number);
        self.0.splice(pos..pos, values.into_iter().map(|bytes| Dataset { record, number, bytes, repeatable, utf8: true }));
    }
}

fn hex(text: &str) -> Option<Vec<u8>> {
    let digits = text.trim().strip_prefix("0x")?.as_bytes();
    let (pairs, rest) = digits.as_chunks::<2>();
    if !rest.is_empty() { return None; }
    pairs.iter().map(|&[a, b]| {
        let a = char::from(a).to_digit(16)?;
        let b = char::from(b).to_digit(16)?;
        Some((16 * a + b) as u8)
    }).collect()
}
