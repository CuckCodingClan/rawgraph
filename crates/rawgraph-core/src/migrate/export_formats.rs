//! Graph 11 / sub-graph 10: the Export node has one format entry per file format, a Bit depth
//! choice per format and "Raw values (no colour conversion)". The stored `format` choice index of
//! older files is rewritten (All and per-image values):
//!
//! | old index | old entry            | new `format` | extra values                    |
//! |-----------|----------------------|--------------|---------------------------------|
//! | 0         | JPEG                 | 0 JPEG       |                                 |
//! | 1         | PNG                  | 1 PNG        | `png_depth` 0 (8-bit)           |
//! | 2         | PNG 16-bit           | 1 PNG        | `png_depth` 1 (16-bit)          |
//! | 3         | TIFF                 | 2 TIFF       | `tiff_depth` 0 (8-bit)          |
//! | 4         | TIFF 16-bit          | 2 TIFF       | `tiff_depth` 1 (16-bit)         |
//! | 5         | EXR                  | 3 EXR        | (`exr_depth` default: 32-bit float, as the old writer) |
//! | 6         | AVIF                 | 4 AVIF       | (`avif_depth` default: 8-bit)   |
//! | 7         | Adobe XMP sidecar    | 7 XMP        |                                 |
//! | 8         | PNG 16-bit data map  | 1 PNG        | `png_depth` 1, `raw_values` on  |
//! | 9         | WebP                 | 5 WebP       |                                 |
//! | 10        | HEIC                 | 6 HEIC       |                                 |
//! | other     | (read as JPEG)       | 0 JPEG       |                                 |
//!
//! Every conversion is exact. Per-image entries that set a format get all three extra values
//! written, so they never inherit a depth from the node-wide value of another format. A group
//! control that publishes `format` 1:1 keeps working (the stored values are already converted); one
//! with its own value map, range or extra targets cannot be translated and is removed (with a note).

use serde_json::{json, Value};

use super::{kind_of, Obj};

/// New `format`, `png_depth`, `tiff_depth`, `raw_values` of an old `format` value.
pub(super) fn convert(old: f64) -> (u64, u64, u64, bool) {
    let old = if old.is_finite() && old > 0.0 { old.round() as u64 } else { 0 };
    match old {
        1 => (1, 0, 0, false),
        2 => (1, 1, 0, false),
        3 => (2, 0, 0, false),
        4 => (2, 0, 1, false),
        5 => (3, 0, 0, false),
        6 => (4, 0, 0, false),
        7 => (7, 0, 0, false),
        8 => (1, 1, 0, true),
        9 => (5, 0, 0, false),
        10 => (6, 0, 0, false),
        _ => (0, 0, 0, false),
    }
}

/// Rewrites the format of one value map; `explicit`: also write the zero (default) values.
fn convert_scope(m: &mut Obj, explicit: bool) {
    let Some(old) = m.get("format").and_then(Value::as_f64) else { return };
    let (format, png, tiff, raw) = convert(old);
    m.insert("format".into(), json!(format as f64));
    for (name, v) in [("png_depth", png), ("tiff_depth", tiff), ("raw_values", u64::from(raw))] {
        if explicit || v != 0 {
            m.insert(name.into(), json!(v as f64));
        }
    }
}

/// Converts every Export node of a graph (nodes by id) or sub-graph (nodes by index) document.
pub(super) fn catalog_export_formats(obj: &mut Obj) -> Vec<String> {
    let mut exports = Vec::new();
    let mut each = |key: u64, node: &mut Value| {
        let Some(n) = node.as_object_mut() else { return };
        if kind_of(n) != Some("Export") {
            return;
        }
        exports.push(n.get("id").and_then(Value::as_u64).unwrap_or(key));
        if let Some(Value::Object(all)) = n.get_mut("all") {
            convert_scope(all, false);
        }
        if let Some(Value::Object(ind)) = n.get_mut("individual") {
            for v in ind.values_mut() {
                if let Value::Object(p) = v {
                    convert_scope(p, true);
                }
            }
        }
    };
    match obj.get_mut("nodes") {
        Some(Value::Object(nodes)) => {
            for (k, v) in nodes.iter_mut() {
                each(k.parse().unwrap_or(0), v);
            }
        }
        Some(Value::Array(nodes)) => {
            for (i, v) in nodes.iter_mut().enumerate() {
                each(i as u64, v);
            }
        }
        _ => {}
    }
    let mut notes = Vec::new();
    if exports.is_empty() {
        return notes;
    }
    let mut groups = |node: &mut Value| {
        let Some(Value::Array(published)) = node.get_mut("group").and_then(|g| g.get_mut("published")) else { return };
        published.retain(|p| {
            let on_export = p.get("node").and_then(Value::as_u64).is_some_and(|id| exports.contains(&id));
            let format = p.get("param").and_then(Value::as_str) == Some("format");
            let plain = ["map", "range", "fan"].iter().all(|k| p.get(*k).is_none_or(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty)));
            if on_export && format && !plain {
                let label = p.get("label").and_then(Value::as_str).unwrap_or("Format");
                notes.push(format!("Group control \"{label}\" was removed: it mapped the old Export format list, which has changed (one entry per format plus Bit depth)"));
                return false;
            }
            true
        });
    };
    match obj.get_mut("nodes") {
        Some(Value::Object(nodes)) => nodes.values_mut().for_each(&mut groups),
        Some(Value::Array(nodes)) => nodes.iter_mut().for_each(&mut groups),
        _ => {}
    }
    notes
}
