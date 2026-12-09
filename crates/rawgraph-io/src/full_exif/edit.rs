use std::path::Path;

use exif::{Context, Tag};
use rawgraph_core::{resolve_tokens_with, FieldEdit, MetaEdits, MetaKey};

use super::{copyable, edit_value, tag_types, FullExif};

pub(crate) fn is_exif_key(key: &MetaKey) -> bool {
    // The Metadata panel uses EXIF, but accept the old grouped EXIF names too.
    let (group, _) = key.group.split_once(':').unwrap_or((&key.group, ""));
    group.eq_ignore_ascii_case("EXIF")
}

fn aliases(name: &str) -> &str {
    if name.eq_ignore_ascii_case("ISO") || name.eq_ignore_ascii_case("ISOSpeedRatings") {
        "PhotographicSensitivity"
    } else {
        name
    }
}

impl FullExif {
    /// Apply Metadata nodes in source-to-export order. A bad Set leaves the previous value intact.
    pub fn apply_edits(&mut self, edits: &[MetaEdits], source: &Path) -> Vec<String> {
        let mut warnings = Vec::new();
        let mut originals = None;
        let extra = [
            ("filename".to_owned(), source.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            ("name".to_owned(), source.file_stem().unwrap_or_default().to_string_lossy().into_owned()),
        ];
        for edit in edits {
            if edit.strip_all {
                self.fields.retain(|f| {
                    let name = f.tag.to_string();
                    edit.fields.iter().any(|(key, value)| {
                        is_exif_key(key) && aliases(&key.name).eq_ignore_ascii_case(&name) && matches!(value, FieldEdit::Set(_))
                    })
                });
            }
            // Legacy GPS-off migration records these six explicit exclusions. Treat that group
            // exclusion as GPS-off even if the source also has direction, time or other GPS tags.
            if [Tag::GPSLatitude, Tag::GPSLatitudeRef, Tag::GPSLongitude, Tag::GPSLongitudeRef,
                Tag::GPSAltitude, Tag::GPSAltitudeRef].iter().all(|tag| {
                edit.get(&MetaKey::exif(&tag.to_string())) == Some(&FieldEdit::Exclude)
            }) {
                self.fields.retain(|f| f.tag.context() != Context::Gps);
            }
            for (key, action) in edit.fields.iter().filter(|(key, _)| is_exif_key(key)) {
                let name = aliases(&key.name);
                let matches = |tag: Tag| tag.to_string().eq_ignore_ascii_case(name);
                let FieldEdit::Set(text) = action else {
                    self.fields.retain(|f| !matches(f.tag));
                    continue;
                };
                let schema = self.fields.iter().find(|f| matches(f.tag)).map(|f| (f.tag, f.typ))
                    .or_else(|| tag_types::known_tag(name));
                let Some((tag, typ)) = schema.filter(|(tag, _)| copyable(*tag)) else {
                    warnings.push(format!("EXIF {} cannot be written (unknown or output-owned tag)", key.name));
                    continue;
                };
                let resolved;
                let text = if text.contains('{') {
                    let fields = originals.get_or_insert_with(|| crate::read_all_metadata(source));
                    resolved = resolve_tokens_with(text, fields, &extra);
                    &resolved
                } else {
                    text
                };
                if let Some(field) = edit_value::parse(tag, typ, text) {
                    self.fields.retain(|f| !matches(f.tag));
                    self.fields.push(field);
                } else {
                    warnings.push(format!("EXIF {} has an invalid value; left unchanged", key.name));
                }
            }
        }
        warnings
    }
}
