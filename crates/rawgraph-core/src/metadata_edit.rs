//! Metadata edits of a Metadata node: per field "pass the original through" (absent), exclude or set.
//!
//! The field list of an image comes from the source file (`rawgraph_io::read_all_metadata`); this module is
//! pure data and has no I/O. An untouched field always passes the original through, so the default of a
//! Metadata node copies everything (GPS and serial numbers included).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub mod time_fix;
pub use time_fix::{CameraId, CameraSync, TimeFix};

/// Groups of [`MetaKey::group`].
pub const GROUP_EXIF: &str = "EXIF";
pub const GROUP_IPTC: &str = "IPTC";
pub const GROUP_XMP: &str = "XMP";
pub const GROUP_CUSTOM: &str = "Custom";
/// Limits of one edited field (characters) and of the number of edited fields of one node.
pub const MAX_META_VALUE_CHARS: usize = 4096;
pub const MAX_META_FIELDS: usize = 2000;

/// One metadata field: the group it lives in and its tag name (as `rawgraph_io::inspect_metadata` names it,
/// e.g. `Artist`, `GPSLatitude`, `Iptc.Keywords`, `dc:creator`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MetaKey {
    pub group: String,
    pub name: String,
}

impl MetaKey {
    pub fn new(group: &str, name: &str) -> MetaKey {
        MetaKey { group: group.to_owned(), name: name.to_owned() }
    }
    pub fn exif(name: &str) -> MetaKey {
        MetaKey::new(GROUP_EXIF, name)
    }
    pub fn iptc(name: &str) -> MetaKey {
        MetaKey::new(GROUP_IPTC, name)
    }
    pub fn xmp(name: &str) -> MetaKey {
        MetaKey::new(GROUP_XMP, name)
    }
    pub fn custom(name: &str) -> MetaKey {
        MetaKey::new(GROUP_CUSTOM, name)
    }
}

/// What one edited field does. A field without an entry passes the original through.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldEdit {
    /// Leave the field out of the export.
    Exclude,
    /// Write this text instead of the original (adds the field if the file has none). May contain
    /// `{Model}`-style tokens, see [`resolve_tokens`].
    Set(String),
}

/// The metadata edits of one Metadata node scope (All, or one image in Individual mode).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MetaEdits {
    /// Edited fields. Serialised as a list of entries (JSON object keys must be strings).
    #[serde(with = "fields_as_list")]
    pub fields: BTreeMap<MetaKey, FieldEdit>,
    /// Drop every original field that has no `Set` entry (strip everything, then add back what is set).
    pub strip_all: bool,
    /// Capture-time correction applied to everything behind the node.
    #[serde(skip_serializing_if = "TimeFix::is_noop")]
    pub time: TimeFix,
}

mod fields_as_list {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{FieldEdit, MetaKey};

    #[derive(Serialize, Deserialize)]
    struct Entry {
        key: MetaKey,
        edit: FieldEdit,
    }

    pub fn serialize<S: Serializer>(fields: &BTreeMap<MetaKey, FieldEdit>, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(fields.iter().map(|(key, edit)| Entry { key: key.clone(), edit: edit.clone() }))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<MetaKey, FieldEdit>, D::Error> {
        let list = Vec::<Entry>::deserialize(d)?;
        Ok(list.into_iter().map(|e| (e.key, e.edit)).collect())
    }
}

impl MetaEdits {
    /// True if the edits change nothing (the default: copy everything).
    pub fn is_noop(&self) -> bool {
        !self.strip_all && self.fields.is_empty() && self.time.is_noop()
    }

    /// The edit of `key`, if any.
    pub fn get(&self, key: &MetaKey) -> Option<&FieldEdit> {
        self.fields.get(key)
    }

    pub fn exclude(&mut self, key: MetaKey) {
        self.fields.insert(key, FieldEdit::Exclude);
    }

    pub fn set(&mut self, key: MetaKey, value: impl Into<String>) {
        self.fields.insert(key, FieldEdit::Set(value.into()));
    }

    /// Back to the original for one field.
    pub fn reset_field(&mut self, key: &MetaKey) {
        self.fields.remove(key);
    }

    /// Back to the original for every field.
    pub fn reset_all(&mut self) {
        self.fields.clear();
        self.strip_all = false;
    }

    /// Checks the limits (value length, no NUL, field count, group and name not empty).
    pub fn validate(&self) -> Result<(), String> {
        self.time.validate()?;
        if self.fields.len() > MAX_META_FIELDS {
            return Err(format!("{} edited metadata fields exceed the limit of {MAX_META_FIELDS}", self.fields.len()));
        }
        for (k, e) in &self.fields {
            if k.group.is_empty() || k.name.is_empty() || k.name.contains('\0') || k.group.contains('\0') {
                return Err("a metadata field needs a group and a name without NUL".to_owned());
            }
            if let FieldEdit::Set(v) = e {
                if v.chars().count() > MAX_META_VALUE_CHARS {
                    return Err(format!("the value of {} is longer than {MAX_META_VALUE_CHARS} characters", k.name));
                }
                if v.contains('\0') {
                    return Err(format!("the value of {} contains a NUL character", k.name));
                }
            }
        }
        Ok(())
    }

    /// The fields to write: `original` with the edits applied, in the original order, added fields last (sorted).
    /// Untouched fields pass through; `Exclude` drops; `Set` replaces (once, later duplicates of the key are
    /// dropped) or adds a missing field; `strip_all` drops every field that has no `Set`.
    pub fn apply(&self, original: &[(MetaKey, String)]) -> Vec<(MetaKey, String)> {
        self.apply_with(original, &[])
    }

    /// [`MetaEdits::apply`] with extra token values (`("filename", "IMG_1.CR3")`) for `Set` texts.
    pub fn apply_with(&self, original: &[(MetaKey, String)], extra: &[(String, String)]) -> Vec<(MetaKey, String)> {
        let mut out = Vec::with_capacity(original.len());
        let mut set_done: BTreeSet<&MetaKey> = BTreeSet::new();
        for (key, value) in original {
            match self.fields.get(key) {
                Some(FieldEdit::Exclude) => {}
                Some(FieldEdit::Set(text)) => {
                    if set_done.insert(key) {
                        out.push((key.clone(), resolve_tokens_with(text, original, extra)));
                    }
                }
                None if self.strip_all => {}
                None => out.push((key.clone(), value.clone())),
            }
        }
        for (key, edit) in &self.fields {
            if let FieldEdit::Set(text) = edit {
                if !set_done.contains(key) {
                    out.push((key.clone(), resolve_tokens_with(text, original, extra)));
                }
            }
        }
        out
    }
}

/// Replaces `{Name}` tokens in `text` by the value of the field with that tag name in `original`
/// (the first one, ignoring case and a `Iptc.` / `dc:`-style prefix only when written in full).
/// Unknown tokens stay as written. `{filename}` and `{name}` need [`resolve_tokens_with`].
pub fn resolve_tokens(text: &str, original: &[(MetaKey, String)]) -> String {
    resolve_tokens_with(text, original, &[])
}

/// [`resolve_tokens`] with extra values that win over the fields (matched ignoring case).
pub fn resolve_tokens_with(text: &str, original: &[(MetaKey, String)], extra: &[(String, String)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let token = &after[..close];
        let found = extra
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(token))
            .map(|(_, v)| v.as_str())
            .or_else(|| original.iter().find(|(k, _)| k.name == token).map(|(_, v)| v.as_str()))
            .or_else(|| original.iter().find(|(k, _)| k.name.eq_ignore_ascii_case(token)).map(|(_, v)| v.as_str()));
        match found {
            Some(v) if !token.is_empty() => out.push_str(v),
            _ => {
                out.push('{');
                out.push_str(token);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn original() -> Vec<(MetaKey, String)> {
        vec![
            (MetaKey::exif("Make"), "Canon".into()),
            (MetaKey::exif("Model"), "EOS R5".into()),
            (MetaKey::exif("BodySerialNumber"), "123456".into()),
            (MetaKey::exif("GPSLatitude"), "48.2".into()),
            (MetaKey::exif("DateTimeOriginal"), "2024:05:01 10:00:00".into()),
            (MetaKey::iptc("Iptc.Keywords"), "tree".into()),
        ]
    }

    #[test]
    fn untouched_fields_pass_through() {
        let o = original();
        assert_eq!(MetaEdits::default().apply(&o), o);
        assert!(MetaEdits::default().is_noop());
    }

    #[test]
    fn exclude_drops_only_that_field() {
        let mut e = MetaEdits::default();
        e.exclude(MetaKey::exif("GPSLatitude"));
        e.exclude(MetaKey::exif("BodySerialNumber"));
        let out = e.apply(&original());
        assert_eq!(out.len(), 4);
        assert!(out.iter().all(|(k, _)| k.name != "GPSLatitude" && k.name != "BodySerialNumber"));
        assert_eq!(out[0].0.name, "Make");
    }

    #[test]
    fn set_replaces_in_place_and_adds_missing() {
        let mut e = MetaEdits::default();
        e.set(MetaKey::exif("Model"), "Mine");
        e.set(MetaKey::exif("Artist"), "Me");
        e.set(MetaKey::custom("Project"), "Alps");
        let out = e.apply(&original());
        assert_eq!(out[1], (MetaKey::exif("Model"), "Mine".to_owned()));
        assert_eq!(out.len(), 8);
        assert!(out.contains(&(MetaKey::exif("Artist"), "Me".to_owned())));
        assert!(out.contains(&(MetaKey::custom("Project"), "Alps".to_owned())));
    }

    #[test]
    fn set_replaces_duplicates_once() {
        let o = vec![(MetaKey::iptc("Iptc.Keywords"), "a".into()), (MetaKey::iptc("Iptc.Keywords"), "b".into())];
        let mut e = MetaEdits::default();
        e.set(MetaKey::iptc("Iptc.Keywords"), "c");
        assert_eq!(e.apply(&o), vec![(MetaKey::iptc("Iptc.Keywords"), "c".to_owned())]);
    }

    #[test]
    fn strip_all_keeps_only_set_fields() {
        let mut e = MetaEdits { strip_all: true, ..Default::default() };
        assert!(e.apply(&original()).is_empty());
        e.set(MetaKey::exif("Model"), "Mine");
        e.set(MetaKey::exif("Copyright"), "(c) me");
        let out = e.apply(&original());
        assert_eq!(out, vec![(MetaKey::exif("Model"), "Mine".to_owned()), (MetaKey::exif("Copyright"), "(c) me".to_owned())]);
    }

    #[test]
    fn an_exclude_wins_over_nothing_and_reset_returns_to_the_original() {
        let mut e = MetaEdits::default();
        e.exclude(MetaKey::exif("Make"));
        e.reset_field(&MetaKey::exif("Make"));
        assert_eq!(e.apply(&original()), original());
        e.strip_all = true;
        e.set(MetaKey::exif("Make"), "x");
        e.reset_all();
        assert!(e.is_noop());
    }

    #[test]
    fn tokens_resolve_against_the_original_and_extras() {
        let o = original();
        assert_eq!(resolve_tokens("{Make} {Model}", &o), "Canon EOS R5");
        assert_eq!(resolve_tokens("shot {DateTimeOriginal}", &o), "shot 2024:05:01 10:00:00");
        assert_eq!(resolve_tokens("{model}!", &o), "EOS R5!");
        assert_eq!(resolve_tokens("{Nope} {", &o), "{Nope} {");
        assert_eq!(resolve_tokens("{}", &o), "{}");
        let extra = vec![("filename".to_owned(), "IMG_1.CR3".to_owned())];
        assert_eq!(resolve_tokens_with("{filename} / {Make}", &o, &extra), "IMG_1.CR3 / Canon");
        let mut e = MetaEdits::default();
        e.set(MetaKey::exif("ImageDescription"), "{Model} at {filename}");
        let out = e.apply_with(&o, &extra);
        assert_eq!(out.last().unwrap().1, "EOS R5 at IMG_1.CR3");
    }

    #[test]
    fn serde_round_trip_keeps_struct_keys() {
        let mut e = MetaEdits::default();
        e.exclude(MetaKey::exif("GPSLatitude"));
        e.set(MetaKey::xmp("dc:creator"), "Me");
        e.strip_all = true;
        let json = serde_json::to_string(&e).unwrap();
        let back: MetaEdits = serde_json::from_str(&json).unwrap();
        assert_eq!(back, e);
        let empty: MetaEdits = serde_json::from_str("{}").unwrap();
        assert!(empty.is_noop());
    }

    #[test]
    fn metadata_edits_for_lists_upstream_metadata_nodes_nearest_last() {
        use crate::graph::{Catalog, Graph, ImageId, NodeData, NodeKind};
        let img = ImageId(1);
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let far = g.add_node(NodeKind::Metadata, [100.0, 0.0]);
        let mid = g.add_node(NodeKind::Exposure, [200.0, 0.0]);
        let near = g.add_node(NodeKind::Metadata, [300.0, 0.0]);
        let export = g.add_node(NodeKind::Export, [400.0, 0.0]);
        for (a, b) in [(src, far), (far, mid), (mid, near), (near, export)] {
            g.connect(a, b, 0).unwrap();
        }
        let mut one = MetaEdits::default();
        one.exclude(MetaKey::exif("GPSLatitude"));
        let mut two = MetaEdits::default();
        two.set(MetaKey::exif("Artist"), "Me");
        assert!(g.node_mut(far).unwrap().set_data(img, Some(NodeData::MetaEdits(one.clone()))));
        assert!(g.node_mut(near).unwrap().set_data(img, Some(NodeData::MetaEdits(two.clone()))));
        let capture = |_: ImageId| -> Option<crate::CaptureInfo> { None };
        let catalog = Catalog { images: &[], capture: &capture, memo: None };
        assert_eq!(g.metadata_edits_for(&catalog, export, img), vec![one, two]);
        assert!(g.metadata_edits_for(&catalog, near, img).is_empty(), "not an Export");
        // A bypassed Metadata node is skipped.
        g.node_mut(near).unwrap().bypassed = true;
        assert_eq!(g.metadata_edits_for(&catalog, export, img).len(), 1);
        // Metadata passes images through and takes MetaEdits data only.
        assert_eq!(NodeKind::Metadata.inputs().len(), 1);
        assert_eq!(NodeKind::Metadata.outputs().len(), 1);
        assert!(!g.node_mut(near).unwrap().set_data(img, Some(NodeData::Keyword("x".into()))));
    }

    #[test]
    fn validate_rejects_nul_and_long_values() {
        let mut e = MetaEdits::default();
        e.set(MetaKey::exif("Artist"), "a\0b");
        assert!(e.validate().is_err());
        e.set(MetaKey::exif("Artist"), "x".repeat(MAX_META_VALUE_CHARS + 1));
        assert!(e.validate().is_err());
        e.set(MetaKey::exif("Artist"), "ok");
        assert!(e.validate().is_ok());
    }
}
