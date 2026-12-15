//! Migration of graphs and sub-graphs saved before graph format 3.
//!
//! Format 3 removed the Mask category and every fixed mask port. This module
//! rewrites the stored JSON of an older graph, before it is deserialised, so
//! that it opens and renders as close to before as the format-3 nodes allow:
//!
//! | Old                              | Format 3                                              |
//! |----------------------------------|-------------------------------------------------------|
//! | Gradient Mask                    | Generator (Linear gradient, Output Data)              |
//! | Radial Mask                      | Generator (Radial gradient with a smoothstep ramp)    |
//! | Brush Mask                       | Draw (+ Curves when inverted)                         |
//! | Luminance Mask                   | Black & White (AP1 luma) + Curves                     |
//! | Mask Adjust                      | Curves on Red, Green and Blue                         |
//! | Mask Combine                     | Layer (blend mode, layer 2 stretched)                 |
//! | Hue Mask                         | no equivalent: removed, the consumer's slider rules   |
//! | Depth Estimate / Normals         | Depth Map / Normal Map                                |
//! | fixed mask ports (Exposure ...)  | the same parameter exposed as a control input         |
//!
//! Every deviation is reported as a human-readable note.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{json, Map, Value};

use crate::color::AP1_LUMA;
use crate::graph::{grain_preset, vignette_preset, GraphError, NodeKind, ValueMap, GRAPH_FORMAT_VERSION, SUBGRAPH_FORMAT_VERSION};

/// First graph / sub-graph format without the old mask nodes and ports.
const MASK_FREE_GRAPH_FORMAT: u64 = 3;
const MASK_FREE_SUBGRAPH_FORMAT: u64 = 2;
/// First graph / sub-graph format whose absent Develop tone toggle means "local" (older ones assume Legacy).
/// First graph / sub-graph format with the Export "Keywords" toggle (`meta_keywords`).
const KEYWORD_GRAPH_FORMAT: u64 = 5;
const KEYWORD_SUBGRAPH_FORMAT: u64 = 4;
/// First graph / sub-graph format with node groups. Older files contain none and need no rewrite, just the new number.
const GROUPS_GRAPH_FORMAT: u64 = 6;
const GROUPS_SUBGRAPH_FORMAT: u64 = 5;

// ===== Groups format step =====================================================================
// The only place of the node-group format change (graph 6 / sub-graph 5, constants in `graph.rs`:
// GRAPH_FORMAT_VERSION and SUBGRAPH_FORMAT_VERSION). To renumber after a rebase change those two
// constants and the GROUPS_* ones; this step and its tests (`groups_step_*` in migrate_tests.rs) follow them.

/// Older files contain no groups, so the step only re-labels the document.
/// Runs after `keyword_step`, before the catalog step.
fn groups_step(obj: &mut Obj, version: u64, first_groups: u64, current: u32) {
    if version < first_groups {
        obj.insert("format_version".into(), json!(current));
    }
}
// ===========================================================================================

/// The catalog step runs on both graph and subgraph nodes before deserialization.
/// Group members live in the same node table; their references are kept there.
fn kind_of(node: &Obj) -> Option<&str> { node.get("kind")?.as_str() }

fn set_kind(node: &mut Obj, kind: &str) { node.insert("kind".into(), json!(kind)); }

/// Graph / sub-graph formats that first had the Lightroom Sharpen scales and the merged Metadata Filter: the two
/// steps are not idempotent (they rescale values and move ports), so they run only for files older than that.
const SHARPEN_GRAPH_FORMAT: u64 = 9;
const SHARPEN_SUBGRAPH_FORMAT: u64 = 8;
const FILTER_GRAPH_FORMAT: u64 = 10;
const FILTER_SUBGRAPH_FORMAT: u64 = 9;
/// First formats with the Metadata node taking over the Export's metadata texts (graph 8 / sub-graph 7). Files
/// of that format and newer still stored the Export switches next to a Metadata node: they are handled by the
/// graph-11 step, which does not insert a node where one already exists.
const META_NODE_GRAPH_FORMAT: u64 = 8;
const META_NODE_SUBGRAPH_FORMAT: u64 = 7;
/// First formats with one Export format entry per file format, Bit depth and Raw values, and without the
/// Export metadata switches (graph 11 / sub-graph 10). The format step rewrites choice indices: not idempotent.
const EXPORT_FORMATS_GRAPH_FORMAT: u64 = 11;
const EXPORT_FORMATS_SUBGRAPH_FORMAT: u64 = 10;

mod export_formats;
mod export_meta;

/// `from`: the format the document had when loading started; `sub`: a sub-graph document.
fn catalog_step(obj: &mut Obj, current: u32, from: u64, sub: bool) -> Vec<String> {
    fn convert(value: &mut Value, fallback_id: &str, notes: &mut Vec<String>) {
        let Some(node) = value.as_object_mut() else { return };
        if kind_of(node) != Some("ToneCurve") { return; }
        let id = node.get("id").map(Value::to_string).unwrap_or_else(|| fallback_id.to_owned());
        set_kind(node, "PointCurve");
        let all = node.entry("all").or_insert_with(|| json!({}));
        if let Some(all) = all.as_object_mut() { all.insert("curve_mode".into(), json!(1.0)); }
        notes.push(format!("Node {id} \"Parametric Curve\" became \"Curves\" (Parametric tab)"));
    }
    let mut notes = Vec::new();
    match obj.get_mut("nodes") {
        Some(Value::Object(nodes)) => for (id, node) in nodes { convert(node, id, &mut notes); },
        Some(Value::Array(nodes)) => for (index, node) in nodes.iter_mut().enumerate() { convert(node, &index.to_string(), &mut notes); },
        _ => {}
    }
    notes.extend(catalog_exposure(obj));
    notes.extend(catalog_colour(obj));
    notes.extend(catalog_white_balance(obj));
    if from < if sub { SHARPEN_SUBGRAPH_FORMAT } else { SHARPEN_GRAPH_FORMAT } {
        notes.extend(catalog_sharpen(obj));
    }
    notes.extend(catalog_source(obj));
    notes.extend(catalog_vignette_grain(obj));
    if from < if sub { META_NODE_SUBGRAPH_FORMAT } else { META_NODE_GRAPH_FORMAT } {
        notes.extend(catalog_metadata(obj));
    }
    if from < if sub { FILTER_SUBGRAPH_FORMAT } else { FILTER_GRAPH_FORMAT } {
        notes.extend(catalog_metadata_filter(obj));
    }
    if from < if sub { EXPORT_FORMATS_SUBGRAPH_FORMAT } else { EXPORT_FORMATS_GRAPH_FORMAT } {
        notes.extend(export_formats::catalog_export_formats(obj));
        notes.extend(export_meta::catalog_export_meta(obj));
    }
    obj.insert("format_version".into(), json!(current));
    notes
}

// ===== Vignette and Grain become preset groups ================================================
// `NodeKind::Vignette` and `NodeKind::Grain` no longer exist. Each old node becomes the built-in
// preset group (`vignette_preset` / `grain_preset`) with the same id and position, so the wires
// of the old node keep their ends: a wire into port 0 now ends at the inner entry node, a wire out
// of port 0 starts at the inner exit node. The old parameter values (All and per image) are written
// into the inner nodes through the maps of the preset's published controls, so the controls of the
// new group show exactly the old values.

const GRAIN_DEFAULTS: [(&str, f32); 5] = [("amount", 25.0), ("size", 1.0), ("roughness", 50.0), ("colour", 0.0), ("seed", 0.0)];
const VIGNETTE_DEFAULTS: [(&str, f32); 3] = [("amount", 0.0), ("midpoint", 0.5), ("feather", 0.5)];

fn retired_effect(node: &Value) -> Option<&'static str> {
    match node.get("kind")?.as_str()? {
        "Vignette" => Some("Vignette"),
        "Grain" => Some("Grain"),
        _ => None,
    }
}

fn node_ref(obj: &Obj, id: u64) -> Option<&Value> {
    match obj.get("nodes")? {
        Value::Object(nodes) => nodes.get(&id.to_string()),
        Value::Array(nodes) => nodes.get(usize::try_from(id).ok()?),
        _ => None,
    }
}

/// Works on graph documents (nodes keyed by id) and sub-graph documents (nodes by index).
fn catalog_vignette_grain(obj: &mut Obj) -> Vec<String> {
    let found: Vec<(u64, &'static str)> = match obj.get("nodes") {
        Some(Value::Object(nodes)) => nodes
            .iter()
            .filter_map(|(key, node)| {
                let kind = retired_effect(node)?;
                let id = node.get("id").and_then(Value::as_u64).or_else(|| key.parse().ok())?;
                Some((id, kind))
            })
            .collect(),
        Some(Value::Array(nodes)) => nodes.iter().enumerate().filter_map(|(i, node)| Some((i as u64, retired_effect(node)?))).collect(),
        _ => Vec::new(),
    };
    let mut notes = Vec::new();
    for (id, kind) in found {
        notes.extend(replace_effect(obj, id, kind));
    }
    notes
}

/// Index of a sub-graph node to its new id.
fn remap_group_indices(group: &mut Value, ids: &[u64]) {
    fn to_id(v: &mut Value, ids: &[u64]) {
        if let Some(id) = v.as_u64().and_then(|i| ids.get(usize::try_from(i).ok()?)) {
            *v = json!(id);
        }
    }
    if let Some(list) = group.get_mut("members").and_then(Value::as_array_mut) {
        for m in list {
            to_id(m, ids);
        }
    }
    for key in ["inputs", "outputs"] {
        if let Some(list) = group.get_mut(key).and_then(Value::as_array_mut) {
            for p in list {
                if let Some(n) = p.get_mut("node") {
                    to_id(n, ids);
                }
            }
        }
    }
    if let Some(list) = group.get_mut("published").and_then(Value::as_array_mut) {
        for e in list {
            if let Some(n) = e.get_mut("node") {
                to_id(n, ids);
            }
            if let Some(fan) = e.get_mut("fan").and_then(Value::as_array_mut) {
                for t in fan {
                    if let Some(n) = t.get_mut("node") {
                        to_id(n, ids);
                    }
                }
            }
        }
    }
}

/// Every (node, parameter, map) a published entry drives, the primary target first.
fn json_targets(entry: &Value) -> Vec<(u64, String, ValueMap)> {
    let map = |v: Option<&Value>| v.and_then(|m| serde_json::from_value::<ValueMap>(m.clone()).ok()).unwrap_or_default();
    let mut out = Vec::new();
    if let (Some(node), Some(param)) = (entry.get("node").and_then(Value::as_u64), entry.get("param").and_then(Value::as_str)) {
        out.push((node, param.to_owned(), map(entry.get("map"))));
    }
    for t in entry.get("fan").and_then(Value::as_array).into_iter().flatten() {
        if let (Some(node), Some(param)) = (t.get("node").and_then(Value::as_u64), t.get("param").and_then(Value::as_str)) {
            out.push((node, param.to_owned(), map(t.get("map"))));
        }
    }
    out
}

/// Writes the old parameter values through the controls' maps into the inner nodes: `image` `None`
/// is the All values (missing ones take the old default), `Some(key)` the values of one image
/// (only those the image had).
fn write_controls(built: &mut [Value], ids: &[u64], published: &[Value], defaults: &[(&str, f32)], params: &Obj, image: Option<&str>) {
    for entry in published {
        let name = entry.get("label").and_then(Value::as_str).map(str::to_lowercase).unwrap_or_default();
        let value = match (params.get(&name).and_then(Value::as_f64), image) {
            (Some(v), _) => v as f32,
            (None, None) => match defaults.iter().find(|(n, _)| *n == name) {
                Some((_, d)) => *d,
                None => continue,
            },
            (None, Some(_)) => continue,
        };
        for (node, param, map) in json_targets(entry) {
            let Some(i) = ids.iter().position(|x| *x == node) else { continue };
            let kind: Option<NodeKind> = serde_json::from_value(built[i]["kind"].clone()).ok();
            let Some(spec) = kind.and_then(|k| k.param_spec(&param)) else { continue };
            let v = map.apply(value);
            if !v.is_finite() {
                continue;
            }
            let v = json!(f64::from(v.clamp(spec.min, spec.max)));
            let Some(o) = built[i].as_object_mut() else { continue };
            let slot = match image {
                None => o.entry("all").or_insert_with(|| json!({})),
                Some(key) => {
                    let individual = o.entry("individual").or_insert_with(|| json!({}));
                    let Some(map) = individual.as_object_mut() else { continue };
                    map.entry(key.to_owned()).or_insert_with(|| json!({}))
                }
            };
            if let Some(m) = slot.as_object_mut() {
                m.insert(param, v);
            }
        }
    }
}

/// A group of the document that contained the old node: its ports and published entries that
/// named the old node now name the inner node (ports) or the preset's mapped control (entries).
fn remap_enclosing(node: &mut Value, old: u64, entry: (u64, u64), exit: (u64, u64), by_name: &HashMap<String, Value>) {
    let Some(group) = node.get_mut("group") else { return };
    for (list, to) in [("inputs", entry), ("outputs", exit)] {
        for p in group.get_mut(list).and_then(Value::as_array_mut).into_iter().flatten() {
            if p.get("node").and_then(Value::as_u64) == Some(old) && p.get("port").and_then(Value::as_u64) == Some(0) {
                p["node"] = json!(to.0);
                p["port"] = json!(to.1);
            }
        }
    }
    if let Some(list) = group.get_mut("published").and_then(Value::as_array_mut) {
        let mut out = Vec::with_capacity(list.len());
        for e in list.drain(..) {
            if e.get("node").and_then(Value::as_u64) != Some(old) {
                out.push(e);
                continue;
            }
            let param = e.get("param").and_then(Value::as_str).map(str::to_lowercase);
            match param {
                // The whole node: the group box of the same id is published instead.
                None => out.push(e),
                Some(name) => {
                    if let Some(mut mapped) = by_name.get(&name).cloned() {
                        if let Some(label) = e.get("label") {
                            mapped["label"] = label.clone();
                        }
                        out.push(mapped);
                    }
                }
            }
        }
        *list = out;
    }
}

fn replace_effect(obj: &mut Obj, id: u64, kind: &'static str) -> Vec<String> {
    let failed = || vec![format!("Node {id} \"{kind}\" could not be converted to a group")];
    let graph_mode = matches!(obj.get("nodes"), Some(Value::Object(_)));
    let Ok(preset) = (if kind == "Grain" { grain_preset() } else { vignette_preset() }) else { return failed() };
    let sub = preset.subgraph_value();
    let (Some(sub_nodes), Some(sub_edges)) = (sub.get("nodes").and_then(Value::as_array), sub.get("edges").and_then(Value::as_array)) else { return failed() };
    let Some(old) = node_ref(obj, id).cloned() else { return failed() };
    let first_new = match obj.get("nodes") {
        Some(Value::Object(nodes)) => {
            let top = nodes.keys().filter_map(|k| k.parse::<u64>().ok()).max().map_or(1, |m| m + 1);
            obj.get("next_id").and_then(Value::as_u64).unwrap_or(1).max(top)
        }
        Some(Value::Array(nodes)) => nodes.len() as u64,
        _ => return failed(),
    };
    let ids: Vec<u64> = (0..sub_nodes.len() as u64).map(|i| if i == 0 { id } else { first_new + i - 1 }).collect();

    let mode = old.get("mode").cloned().unwrap_or_else(|| json!("All"));
    let bypassed = old.get("bypassed").and_then(Value::as_bool).unwrap_or(false);
    let at = |v: Option<&Value>| -> [f64; 2] {
        let list = v.and_then(Value::as_array);
        [list.and_then(|l| l.first()).and_then(Value::as_f64).unwrap_or(0.0), list.and_then(|l| l.get(1)).and_then(Value::as_f64).unwrap_or(0.0)]
    };
    let pos = at(old.get("pos"));
    let all = old.get("all").and_then(Value::as_object).cloned().unwrap_or_default();
    let individual = old.get("individual").and_then(Value::as_object).cloned().unwrap_or_default();
    let defaults: &[(&str, f32)] = if kind == "Grain" { &GRAIN_DEFAULTS } else { &VIGNETTE_DEFAULTS };

    let mut built: Vec<Value> = Vec::with_capacity(sub_nodes.len());
    for (i, template) in sub_nodes.iter().enumerate() {
        let mut node = template.clone();
        let Some(o) = node.as_object_mut() else { return failed() };
        let inner = at(o.get("pos"));
        o.insert("pos".into(), json!([inner[0] + pos[0], inner[1] + pos[1]]));
        if graph_mode {
            o.insert("id".into(), json!(ids[i]));
            o.insert("individual".into(), json!({}));
        }
        if i == 0 {
            if let Some(group) = o.get_mut("group") {
                remap_group_indices(group, &ids);
                if let Some(name) = old.get("name").and_then(Value::as_str).filter(|n| !n.trim().is_empty()) {
                    group["label"] = json!(name);
                }
            }
        } else {
            o.insert("mode".into(), mode.clone());
            // A bypassed effect passes the picture: bypass every Layer, the nodes that blend it.
            if bypassed && o.get("kind").and_then(Value::as_str) == Some("Layer") {
                o.insert("bypassed".into(), json!(true));
            }
        }
        built.push(node);
    }
    let published: Vec<Value> = built[0].pointer("/group/published").and_then(Value::as_array).cloned().unwrap_or_default();
    let port_of = |list: &str| -> Option<(u64, u64)> {
        let p = built[0].pointer(&format!("/group/{list}/0"))?;
        Some((p.get("node").and_then(Value::as_u64)?, p.get("port").and_then(Value::as_u64).unwrap_or(0)))
    };
    let (Some(entry), Some(exit)) = (port_of("inputs"), port_of("outputs")) else { return failed() };

    write_controls(&mut built, &ids, &published, defaults, &all, None);
    if graph_mode {
        for (key, params) in &individual {
            if let Some(params) = params.as_object() {
                write_controls(&mut built, &ids, &published, defaults, params, Some(key.as_str()));
            }
        }
    }

    // Groups that contained the old node point at the inner nodes now.
    let by_name: HashMap<String, Value> = published.iter().filter_map(|e| Some((e.get("label")?.as_str()?.to_lowercase(), e.clone()))).collect();
    match obj.get_mut("nodes") {
        Some(Value::Object(nodes)) => {
            for (key, node) in nodes.iter_mut() {
                if key.parse::<u64>().ok() != Some(id) {
                    remap_enclosing(node, id, entry, exit, &by_name);
                }
            }
        }
        Some(Value::Array(nodes)) => {
            for (i, node) in nodes.iter_mut().enumerate() {
                if i as u64 != id {
                    remap_enclosing(node, id, entry, exit, &by_name);
                }
            }
        }
        _ => {}
    }

    // Wires: into port 0 -> entry, out of port 0 -> exit; wires on exposed control ports are dropped.
    let mut dropped = false;
    if let Some(edges) = obj.get_mut("edges").and_then(Value::as_array_mut) {
        edges.retain_mut(|e| {
            let from = e.get("from").and_then(Value::as_u64);
            let to = e.get("to").and_then(Value::as_u64);
            let from_port = e.get("from_port").and_then(Value::as_u64).unwrap_or(0);
            let to_port = e.get("to_port").and_then(Value::as_u64).unwrap_or(0);
            if to == Some(id) {
                if to_port != 0 {
                    dropped = true;
                    return false;
                }
                e["to"] = json!(entry.0);
                e["to_port"] = json!(entry.1);
            }
            if from == Some(id) {
                if from_port != 0 {
                    dropped = true;
                    return false;
                }
                e["from"] = json!(exit.0);
                if let Some(o) = e.as_object_mut() {
                    if exit.1 == 0 {
                        o.remove("from_port");
                    } else {
                        o.insert("from_port".into(), json!(exit.1));
                    }
                }
            }
            true
        });
        for se in sub_edges {
            let index = |k: &str| se.get(k).and_then(Value::as_u64).and_then(|i| ids.get(usize::try_from(i).ok()?).copied());
            let (Some(from), Some(to)) = (index("from"), index("to")) else { continue };
            let mut e = json!({"from": from, "to": to, "to_port": se.get("to_port").cloned().unwrap_or_else(|| json!(0))});
            if let Some(fp) = se.get("from_port").filter(|v| v.as_u64() != Some(0)) {
                e["from_port"] = fp.clone();
            }
            edges.push(e);
        }
    }

    let count = built.len() as u64;
    let mut built = built.into_iter();
    let top = built.next().unwrap_or(Value::Null);
    match obj.get_mut("nodes") {
        Some(Value::Object(nodes)) => {
            nodes.insert(id.to_string(), top);
            for (node, new_id) in built.zip(ids.iter().skip(1)) {
                nodes.insert(new_id.to_string(), node);
            }
        }
        Some(Value::Array(nodes)) => {
            if let Some(slot) = usize::try_from(id).ok().and_then(|i| nodes.get_mut(i)) {
                *slot = top;
            }
            nodes.extend(built);
        }
        _ => {}
    }
    if graph_mode {
        obj.insert("next_id".into(), json!(first_new + count - 1));
    }

    let how = if kind == "Grain" {
        "the same noise field, now made by a Generator and laid over the picture with the Grain Merge blend; within about 0.3 % of full scale"
    } else {
        "the falloff is a linear gain ramp that follows the frame shape (an ellipse on a non-square picture); Midpoint and Feather move the two ends of the ramp, so they match exactly only at the defaults"
    };
    let mut notes = vec![format!("Node {id} \"{kind}\" became a {kind} group (looks slightly different: {how})")];
    if dropped {
        notes.push(format!("Node {id} \"{kind}\": wires into its exposed control inputs were dropped"));
    }
    notes
}
// ===========================================================================================

fn catalog_exposure(obj: &mut Obj) -> Vec<String> {
    fn convert(value: &mut Value, fallback_id: &str, notes: &mut Vec<String>) {
        let Some(node) = value.as_object_mut() else { return };
        if kind_of(node) != Some("CaptureEv") { return; }
        let id = node.get("id").map(Value::to_string).unwrap_or_else(|| fallback_id.to_owned());
        set_kind(node, "Exposure");
        let all = node.entry("all").or_insert_with(|| json!({}));
        if let Some(all) = all.as_object_mut() {
            if let Some(delta) = all.remove("delta") { all.insert("ev".into(), delta); }
            all.insert("ev_mode".into(), json!(1.0));
        }
        if let Some(individual) = node.get_mut("individual").and_then(Value::as_object_mut) {
            for params in individual.values_mut().filter_map(Value::as_object_mut) {
                if let Some(delta) = params.remove("delta") { params.insert("ev".into(), delta); }
            }
        }
        notes.push(format!("Node {id} \"Capture EV\" became \"Exposure\" (Capture correction)"));
    }
    let mut notes = Vec::new();
    let mut converted = HashSet::new();
    let mut visit = |id: String, node: &mut Value| {
        if node.as_object().and_then(kind_of) == Some("CaptureEv") {
            converted.insert(node.get("id").map(Value::to_string).unwrap_or_else(|| id.clone()));
        }
        convert(node, &id, &mut notes);
    };
    match obj.get_mut("nodes") {
        Some(Value::Object(nodes)) => for (id, node) in nodes { visit(id.clone(), node); },
        Some(Value::Array(nodes)) => for (index, node) in nodes.iter_mut().enumerate() { visit(index.to_string(), node); },
        _ => {}
    }
    let rewrite = |node: &mut Value| {
        if let Some(published) = node.get_mut("group").and_then(|g| g.get_mut("published")).and_then(Value::as_array_mut) {
            for entry in published {
                if entry.get("node").is_some_and(|id| converted.contains(&id.to_string())) && entry.get("param").and_then(Value::as_str) == Some("delta") {
                    entry["param"] = json!("ev");
                }
            }
        }
    };
    match obj.get_mut("nodes") {
        Some(Value::Object(nodes)) => nodes.values_mut().for_each(rewrite),
        Some(Value::Array(nodes)) => nodes.iter_mut().for_each(rewrite),
        _ => {}
    }
    notes
}

fn catalog_source(obj: &mut Obj) -> Vec<String> {
    fn convert(value: &mut Value, fallback_id: &str, notes: &mut Vec<String>) {
        let Some(node) = value.as_object_mut() else { return };
        if kind_of(node) != Some("TimelapseSource") { return; }
        let id = node.get("id").map(Value::to_string).unwrap_or_else(|| fallback_id.to_owned());
        set_kind(node, "Source");
        let all = node.entry("all").or_insert_with(|| json!({}));
        if let Some(all) = all.as_object_mut() { all.insert("order".into(), json!(1.0)); }
        notes.push(format!("Node {id} \"Timelapse Source\" became \"Source\" (order: capture time)"));
    }
    let mut notes = Vec::new();
    match obj.get_mut("nodes") {
        Some(Value::Object(nodes)) => for (id, node) in nodes { convert(node, id, &mut notes); },
        Some(Value::Array(nodes)) => for (index, node) in nodes.iter_mut().enumerate() { convert(node, &index.to_string(), &mut notes); },
        _ => {}
    }
    notes
}

/// Preserve relative shifts and per-image overrides when retiring WhiteBalance.
fn catalog_white_balance(obj: &mut Obj) -> Vec<String> {
    fn convert(value: &mut Value, fallback_id: &str, notes: &mut Vec<String>) {
        let Some(node) = value.as_object_mut() else { return };
        if kind_of(node) != Some("WhiteBalance") { return; }
        let id = node.get("id").map(Value::to_string).unwrap_or_else(|| fallback_id.to_owned());
        set_kind(node, "Develop");
        let all = node.entry("all").or_insert_with(|| json!({}));
        if let Some(all) = all.as_object_mut() {
            if let Some(v) = all.remove("temp") { all.insert("shift_temp".into(), v); }
            if let Some(v) = all.remove("tint") { all.insert("shift_tint".into(), v); }
            all.insert("wb_relative".into(), json!(1.0));
        }
        if let Some(individual) = node.get_mut("individual").and_then(Value::as_object_mut) {
            for params in individual.values_mut().filter_map(Value::as_object_mut) {
                if let Some(v) = params.remove("temp") { params.insert("shift_temp".into(), v); }
                if let Some(v) = params.remove("tint") { params.insert("shift_tint".into(), v); }
            }
        }
        notes.push(format!("Node {id} \"WB Shift (relative)\" became \"White Balance\" (Relative)"));
    }
    let mut notes = Vec::new();
    let mut converted = Vec::new();
    match obj.get_mut("nodes") {
        Some(Value::Object(nodes)) => {
            for (id, node) in nodes.iter_mut() {
                if node.get("kind").and_then(Value::as_str) == Some("WhiteBalance") {
                    if let Some(id) = node.get("id").and_then(Value::as_u64).or_else(|| id.parse().ok()) { converted.push(id); }
                }
                convert(node, id, &mut notes);
            }
            for node in nodes.values_mut() { remap_publications(node, &converted); }
        }
        Some(Value::Array(nodes)) => {
            for (index, node) in nodes.iter_mut().enumerate() {
                if node.get("kind").and_then(Value::as_str) == Some("WhiteBalance") { converted.push(index as u64); }
                convert(node, &index.to_string(), &mut notes);
            }
            for node in nodes { remap_publications(node, &converted); }
        }
        _ => {}
    }
    notes
}

fn catalog_colour(obj: &mut Obj) -> Vec<String> {
    fn convert(value: &mut Value, fallback: &str, ids: &mut HashSet<String>, notes: &mut Vec<String>) {
        let Some(node) = value.as_object_mut() else { return };
        if kind_of(node) != Some("Saturation") { return; }
        let id = node.get("id").map(Value::to_string).unwrap_or_else(|| fallback.to_owned());
        ids.insert(id.clone());
        set_kind(node, "HueSaturation");
        fn rename(map: &mut Value) {
            if let Some(map) = map.as_object_mut() {
                if let Some(value) = map.remove("amount") { map.insert("saturation".into(), value); }
            }
        }
        if let Some(all) = node.get_mut("all") { rename(all); }
        if let Some(individual) = node.get_mut("individual").and_then(Value::as_object_mut) {
            for values in individual.values_mut() { rename(values); }
        }
        if let Some(inputs) = node.get_mut("exposed_inputs").and_then(Value::as_array_mut) {
            for input in inputs {
                if input.get("parameter").and_then(Value::as_str) == Some("amount") { input["parameter"] = json!("saturation"); }
            }
        }
        notes.push(format!("Node {id} \"Presence\" became \"Colour\""));
    }
    let mut ids = HashSet::new();
    let mut notes = Vec::new();
    if let Some(nodes) = obj.get_mut("nodes") {
        match &mut *nodes {
            Value::Object(nodes) => for (id, node) in nodes { convert(node, id, &mut ids, &mut notes); },
            Value::Array(nodes) => for (i, node) in nodes.iter_mut().enumerate() { convert(node, &i.to_string(), &mut ids, &mut notes); },
            _ => {}
        }
        fn published(node: &mut Value, ids: &HashSet<String>) {
            let Some(entries) = node.get_mut("group").and_then(|g| g.get_mut("published")).and_then(Value::as_array_mut) else { return };
            for entry in entries {
                if entry.get("node").map(Value::to_string).is_some_and(|id| ids.contains(&id)) && entry.get("param").and_then(Value::as_str) == Some("amount") {
                    entry["param"] = json!("saturation");
                }
            }
        }
        match nodes {
            Value::Object(nodes) => for node in nodes.values_mut() { published(node, &ids); },
            Value::Array(nodes) => for node in nodes { published(node, &ids); },
            _ => {}
        }
    }
    notes
}

// ===== Sharpen: Lightroom scales (graph 9 / sub-graph 8) ======================================
// Old Sharpen: Amount 0..3 (default 0), Radius 0.05..2 per mille of the long edge (default 0.15),
// Threshold 0..1. New: Amount 0..150 (default 40), Radius 0.5..3 px of the full-size file, Detail
// 0..100 (default 25), Masking 0..100 (default 0). The defaults changed, so the step writes EVERY
// new value of every Sharpen node explicitly (a missing old value counts as the OLD default):
// an old node at its old defaults stays an identity (Amount 0) and does not start to sharpen.
//
// The old gain was `exp(amount * 0.8 d / (0.2 + |d|))` on `d = ln(Y + 0.02) - blur`, about
// `2 * amount * d` for small detail; the new one is `Y' = Y + amount / 100 * 1.2 * (Y - blur)`,
// about `amount / 100 * 1.2 * d`. Equal small-detail gain: `amount_new = amount_old * 100 * 2 / 1.2`.
// Equal soft limit (old 0.2 on the relative detail) is Detail 33. The old radius depended on the
// image size; it is converted for a 24 MP file (6000 px long edge: 1 per mille = 6 px). The old
// threshold (coring of the detail) becomes the edge Masking 1:100. The look is close, not identical.

const SHARPEN_AMOUNT_FACTOR: f64 = 100.0 * 2.0 / 1.2;
const SHARPEN_PX_PER_MILLE: f64 = 6.0;
const SHARPEN_MIGRATED_DETAIL: f64 = 33.0;

/// Converts one parameter map. `explicit`: the `all` map, where missing values mean the old defaults and
/// all four new values are written; otherwise (one image's overrides) only the values present are converted.
fn sharpen_params(m: &mut Obj, explicit: bool) {
    let read = |m: &Obj, key: &str, default: f64| m.get(key).and_then(Value::as_f64).or(explicit.then_some(default));
    let (amount, radius, threshold) = (read(m, "amount", 0.0), read(m, "radius", 0.15), read(m, "threshold", 0.0));
    m.remove("threshold");
    if let Some(a) = amount {
        m.insert("amount".into(), json!((a * SHARPEN_AMOUNT_FACTOR).clamp(0.0, 150.0)));
    }
    if let Some(r) = radius {
        m.insert("radius".into(), json!((r * SHARPEN_PX_PER_MILLE).clamp(0.5, 3.0)));
    }
    if let Some(t) = threshold {
        m.insert("masking".into(), json!((t * 100.0).clamp(0.0, 100.0)));
    }
    if explicit {
        m.insert("detail".into(), json!(SHARPEN_MIGRATED_DETAIL));
    }
}

fn catalog_sharpen(obj: &mut Obj) -> Vec<String> {
    let mut ids: Vec<u64> = Vec::new();
    let mut convert = |id: u64, node: &mut Value| {
        let Some(n) = node.as_object_mut() else { return };
        if kind_of(n) != Some("Sharpen") {
            return;
        }
        ids.push(id);
        if let Some(all) = n.entry("all").or_insert_with(|| json!({})).as_object_mut() {
            sharpen_params(all, true);
        }
        if let Some(individual) = n.get_mut("individual").and_then(Value::as_object_mut) {
            for values in individual.values_mut().filter_map(Value::as_object_mut) {
                sharpen_params(values, false);
            }
        }
    };
    match obj.get_mut("nodes") {
        Some(Value::Object(nodes)) => {
            for (key, node) in nodes.iter_mut() {
                let id = node.get("id").and_then(Value::as_u64).or_else(|| key.parse().ok());
                if let Some(id) = id {
                    convert(id, node);
                }
            }
        }
        Some(Value::Array(nodes)) => {
            for (i, node) in nodes.iter_mut().enumerate() {
                convert(i as u64, node);
            }
        }
        _ => {}
    }
    if ids.is_empty() {
        return Vec::new();
    }
    // The retired Threshold can no longer be a published control.
    for_each_node(obj, |n| {
        let Some(published) = n.get_mut("group").and_then(|g| g.get_mut("published")).and_then(Value::as_array_mut) else { return };
        published.retain(|p| {
            let on_sharpen = p.get("node").and_then(Value::as_u64).is_some_and(|id| ids.contains(&id));
            !(on_sharpen && p.get("param").and_then(Value::as_str) == Some("threshold"))
        });
    });
    vec![format!("{} Sharpen node(s) were converted to the new Amount / Radius (px) / Detail / Masking scales (the look is close, not identical; Threshold became Masking)", ids.len())]
}
// ===========================================================================================

fn remap_publications(node: &mut Value, converted: &[u64]) {
    let Some(published) = node.get_mut("group").and_then(|g| g.get_mut("published")).and_then(Value::as_array_mut) else { return };
    for p in published {
        if !p.get("node").and_then(Value::as_u64).is_some_and(|id| converted.contains(&id)) { continue; }
        let Some(param) = p.get_mut("param") else { continue };
        match param.as_str() {
            Some("temp") => *param = json!("shift_temp"),
            Some("tint") => *param = json!("shift_tint"),
            _ => {}
        }
    }
}

type Obj = Map<String, Value>;

/// Grey value of mid-grey on the perceptual axis of the Curves node.
const GREY: f32 = 0.18;
/// Longest curve a Curves node stores.
const MAX_KNOTS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct E {
    from: u64,
    from_port: u64,
    to: u64,
    to_port: u64,
}

fn bad<T>(msg: impl Into<String>) -> Result<T, GraphError> {
    Err(GraphError::Parse(msg.into()))
}

/// Kinds that produced a mask in format 2 and 1 (Depth Estimate is renamed, not rebuilt).
const MASK_KINDS: [&str; 8] =
    ["GradientMask", "RadialMask", "BrushMask", "LuminanceMask", "HueMask", "MaskAdjust", "MaskCombine", "DepthEstimate"];

fn is_mask_kind(k: &str) -> bool {
    MASK_KINDS.contains(&k)
}

/// Mask kinds that are rebuilt (their input edges are rewired by the migration).
fn is_rebuilt_kind(k: &str) -> bool {
    is_mask_kind(k) && k != "DepthEstimate"
}

fn old_label(kind: &str) -> &str {
    match kind {
        "GradientMask" => "Gradient Mask",
        "RadialMask" => "Radial Mask",
        "BrushMask" => "Brush Mask",
        "LuminanceMask" => "Luminance Mask",
        "HueMask" => "Hue Mask",
        "MaskAdjust" => "Mask Adjust",
        "MaskCombine" => "Mask Combine",
        "DepthEstimate" => "Depth Estimate",
        "Normals" => "Normals",
        "Blur" => "Filter",
        "PointCurve" => "Curves",
        "HighlightsShadows" => "Highlights / Shadows",
        other => other,
    }
}

/// Input ports of a kind in format 2 and earlier (fixed mask ports included).
fn old_input_len(kind: &str) -> u64 {
    match kind {
        "Source" | "GradientMask" | "RadialMask" | "BrushMask" => 0,
        "Exposure" | "Contrast" | "Saturation" | "Sharpen" | "Normals" | "MaskCombine" => 2,
        "Blur" => 3,
        "Merge" => 4,
        "Layer" => 8,
        _ => 1,
    }
}

/// A Layer node starts with two layers (identities 1 and 2); the migrated Layer nodes use only the second.
fn set_layers(node: &mut Obj, kind: &str) {
    if kind == "Layer" {
        node.insert("layers".into(), json!([1, 2]));
        node.insert("next_layer".into(), json!(3));
    }
}

/// Input ports of a kind in format 3 (exposed control inputs come after them).
fn new_input_len(kind: &str) -> u64 {
    match kind {
        "Source" => 0,
        "Merge" => 4,
        "Layer" => 2,
        _ => 1,
    }
}

/// Parameter a fixed old input port modulated, now an exposed control input.
fn fixed_port_param(kind: &str, port: u64) -> Option<&'static str> {
    match (kind, port) {
        ("Exposure", 1) => Some("ev"),
        ("Contrast" | "Saturation" | "Sharpen", 1) => Some("amount"),
        ("Blur", 1) => Some("radius"),
        ("Blur", 2) => Some("direction"),
        _ => None,
    }
}

fn num(v: &Value) -> Option<f32> {
    v.as_f64().map(|v| v as f32)
}

fn param_of(node: &Obj, image: Option<&str>, name: &str, default: f32) -> f32 {
    let from = |key: &str, scope: Option<&str>| -> Option<f32> {
        let m = node.get(key)?.as_object()?;
        let m = match scope {
            Some(i) => m.get(i)?.as_object()?,
            None => m,
        };
        num(m.get(name)?)
    };
    image.and_then(|i| from("individual", Some(i))).or_else(|| from("all", None)).unwrap_or(default)
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    if e1 <= e0 {
        return if x >= e0 { 1.0 } else { 0.0 };
    }
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Value -> perceptual axis `t = v / (v + 0.18)`.
fn to_t(v: f32) -> f32 {
    let v = v.max(0.0);
    v / (v + GREY)
}

/// Perceptual axis -> value; `t >= 1` is unbounded.
fn to_v(t: f32) -> f32 {
    if t >= 1.0 {
        f32::INFINITY
    } else {
        GREY * t.max(0.0) / (1.0 - t.max(0.0))
    }
}

// ---------------------------------------------------------------- old formulas

fn luminance_mask_value(t: f32, low: f32, high: f32, feather: f32, invert: bool) -> f32 {
    let half = feather.max(0.0) * 0.5;
    let m = if half <= 0.0 {
        if t >= low && t < high {
            1.0
        } else {
            0.0
        }
    } else {
        smoothstep(low - half, low + half, t) * (1.0 - smoothstep(high - half, high + half, t))
    };
    if invert {
        1.0 - m
    } else {
        m
    }
}

fn mask_adjust_value(m: f32, low: f32, high: f32, gamma: f32, invert: bool) -> f32 {
    let m = m.clamp(0.0, 1.0);
    let n = if high <= low {
        if m >= low {
            1.0
        } else {
            0.0
        }
    } else {
        let t = ((m - low) / (high - low)).clamp(0.0, 1.0);
        if gamma == 1.0 {
            t
        } else {
            t.powf(gamma.max(1e-4))
        }
    };
    if invert {
        1.0 - n
    } else {
        n
    }
}

// ---------------------------------------------------------------- curves

/// Curve points `(x, y)` on the perceptual axis that map a value `v` (x = t(v)) to the
/// mask value `f(x)`: `y = t(f)`. Knots are sorted, merged and thinned to the limit.
fn curve_through(mut knots: Vec<f32>, f: impl Fn(f32) -> f32) -> Vec<[f32; 2]> {
    knots.retain(|k| k.is_finite());
    for k in &mut knots {
        *k = k.clamp(0.0, 1.0);
    }
    knots.push(0.0);
    knots.push(1.0);
    knots.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut merged: Vec<f32> = Vec::with_capacity(knots.len());
    for k in knots {
        if merged.last().is_none_or(|l| k - l > 1e-5) {
            merged.push(k);
        }
    }
    // Thin out by removing the closest pair's inner knot until the limit holds.
    while merged.len() > MAX_KNOTS {
        let i = (1..merged.len() - 1)
            .min_by(|&a, &b| (merged[a + 1] - merged[a - 1]).partial_cmp(&(merged[b + 1] - merged[b - 1])).unwrap_or(std::cmp::Ordering::Equal))
            .unwrap_or(1);
        merged.remove(i);
    }
    merged.iter().map(|&x| [x, to_t(f(x).clamp(0.0, 1.0))]).collect()
}

fn neutral_curve_points(points: &[[f32; 2]]) -> bool {
    points.len() == 2 && points[0] == [0.0, 0.0] && points[1] == [1.0, 1.0]
}

/// A Curves data value editing Red, Green and Blue with the same points.
fn rgb_curve_set(points: &[[f32; 2]]) -> Value {
    let entries: Vec<Value> = if neutral_curve_points(points) {
        Vec::new()
    } else {
        (1..=3).map(|c| json!({"channel": c, "points": points})).collect()
    };
    json!({ "CurveSet": entries })
}

/// Curves data that clamps values above 1 (a mask value of 1 is t = 0.847 on the perceptual axis).
fn clamp_curve_set() -> Value {
    // Dense near the corner: a monotone spline flattens before a plateau.
    let mut knots: Vec<f32> = (0..=12).map(|k| to_t(k as f32 / 12.0 * 0.9)).collect();
    knots.extend([0.95, 0.98, 0.99, 1.0].map(to_t));
    rgb_curve_set(&curve_through(knots, |x| to_v(x).min(1.0)))
}

fn adjust_curve(low: f32, high: f32, gamma: f32, invert: bool) -> Vec<[f32; 2]> {
    let (low, high) = (low.clamp(0.0, 1.0), high.clamp(0.0, 1.0));
    if low == 0.0 && high == 1.0 && gamma == 1.0 && !invert {
        // The default adjust does nothing; the control input clamps to 0..1 anyway.
        return vec![[0.0, 0.0], [1.0, 1.0]];
    }
    let mut knots: Vec<f32> = vec![0.0, to_t(low), to_t(high), to_t(1.0), 1.0];
    if high <= low {
        knots.push(to_t((low - 0.002).max(0.0)));
    } else {
        for k in 0..=14 {
            let f = k as f32 / 14.0;
            knots.push(to_t(low + (high - low) * f));
        }
        for k in 1..=3 {
            let f = (k as f32 / 14.0).powi(2);
            knots.push(to_t(low + (high - low) * f));
        }
    }
    curve_through(knots, |x| mask_adjust_value(to_v(x).min(1.0), low, high, gamma, invert))
}

fn luminance_curve(low: f32, high: f32, feather: f32, invert: bool) -> Vec<[f32; 2]> {
    let half = feather.max(0.0) * 0.5;
    let mut knots: Vec<f32> = (0..=8).map(|k| k as f32 / 8.0).collect();
    for edge in [low, high] {
        if half > 0.0 {
            for k in 0..=8 {
                knots.push(edge - half + 2.0 * half * k as f32 / 8.0);
            }
        } else {
            knots.push(edge - 0.001);
            knots.push(edge);
        }
    }
    curve_through(knots, |x| luminance_mask_value(x, low, high, feather, invert))
}

// ---------------------------------------------------------------- the working graph

/// The uses of a mask that share one frame source, each with the chain nodes behind it.
/// Frame source, "always copy" (the frame depends on the mask itself), and the uses.
type FrameGroup = ((u64, u64), bool, Vec<(E, BTreeSet<u64>)>);

/// Node kinds that keep the frame and the collection of their image input (pixels only).
const FRAME_KEEPING: &[&str] = &[
    "Exposure", "Contrast", "Saturation", "WhiteBalance", "HighlightsShadows", "ToneCurve", "PointCurve",
    "HueSaturation", "ColorWheels", "BlackWhite", "Develop", "CaptureEv", "Sharpen", "Clarity", "NoiseReduction",
    "Blur", "Vignette",
];

/// Reads one old parameter (name, default) for All or for one image.
type Param<'a> = &'a dyn Fn(&str, f32) -> f32;

struct Conv {
    params: Vec<(&'static str, f32)>,
    data: Option<Value>,
    notes: Vec<String>,
}

struct Work {
    nodes: BTreeMap<u64, Obj>,
    /// Edges as stored in the old file.
    old: Vec<E>,
    /// Edges of the migrated graph.
    edges: Vec<E>,
    next_id: u64,
    notes: Vec<String>,
    /// Kind of every node as it was stored.
    kinds: HashMap<u64, String>,
    /// For mask nodes: the node whose output now carries the mask (None = removed).
    resolved: HashMap<u64, Option<u64>>,
    in_progress: HashSet<u64>,
    /// Edges created while rebuilding mask nodes.
    produced: Vec<E>,
    /// Generators that should take the frame of their consumer.
    framed: Vec<u64>,
    /// Nodes created or converted by the mask migration.
    chain: BTreeSet<u64>,
}

impl Work {
    fn label(&self, id: u64) -> String {
        let kind = self.kinds.get(&id).map_or("node", String::as_str);
        format!("{} (node {id})", old_label(kind))
    }

    fn note(&mut self, text: String) {
        if !self.notes.contains(&text) {
            self.notes.push(text);
        }
    }

    fn new_node(&mut self, kind: &str, pos: [f64; 2]) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let mut o = Obj::new();
        o.insert("id".into(), json!(id));
        o.insert("kind".into(), json!(kind));
        o.insert("mode".into(), json!("All"));
        o.insert("all".into(), json!({}));
        o.insert("individual".into(), json!({}));
        o.insert("pos".into(), json!(pos));
        set_layers(&mut o, kind);
        self.nodes.insert(id, o);
        self.chain.insert(id);
        id
    }

    fn pos_of(&self, id: u64) -> [f64; 2] {
        self.nodes
            .get(&id)
            .and_then(|n| n.get("pos"))
            .and_then(Value::as_array)
            .and_then(|a| Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?]))
            .unwrap_or([0.0, 0.0])
    }

    fn images_of(&self, id: u64) -> Vec<String> {
        self.nodes
            .get(&id)
            .and_then(|n| n.get("individual"))
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Replaces the kind and every parameter and data value of `id` by what `convert`
    /// computes from the old values, for All and for every image with its own values.
    fn rebuild(&mut self, id: u64, new_kind: &str, convert: &dyn Fn(Param) -> Conv) {
        let images = self.images_of(id);
        let Some(node) = self.nodes.get_mut(&id) else { return };
        let all = convert(&|n, d| param_of(node, None, n, d));
        let per_image: Vec<(String, Conv)> =
            images.into_iter().map(|img| (img.clone(), convert(&|n, d| param_of(node, Some(&img), n, d)))).collect();
        let to_obj = |p: &[(&'static str, f32)]| -> Value {
            Value::Object(p.iter().map(|(k, v)| ((*k).to_owned(), json!(*v))).collect())
        };
        node.insert("kind".into(), json!(new_kind));
        set_layers(node, new_kind);
        node.insert("all".into(), to_obj(&all.params));
        // An image keeps only what differs from All.
        let mut individual = Obj::new();
        let mut individual_data = Obj::new();
        for (img, c) in &per_image {
            let diff: Vec<(&'static str, f32)> =
                c.params.iter().filter(|(k, v)| all.params.iter().find(|(k2, _)| k2 == k).is_none_or(|(_, v2)| v2 != v)).copied().collect();
            if !diff.is_empty() {
                individual.insert(img.clone(), to_obj(&diff));
            }
            if let Some(d) = c.data.as_ref().filter(|d| all.data.as_ref() != Some(*d)) {
                individual_data.insert(img.clone(), d.clone());
            }
        }
        node.insert("individual".into(), Value::Object(individual));
        match &all.data {
            Some(d) => node.insert("data".into(), d.clone()),
            None => node.remove("data"),
        };
        if individual_data.is_empty() {
            node.remove("individual_data");
        } else {
            node.insert("individual_data".into(), Value::Object(individual_data));
        }
        let label = self.label(id);
        for n in &all.notes {
            self.note(format!("{label}: {n}"));
        }
        for (img, c) in &per_image {
            for n in c.notes.iter().filter(|n| !all.notes.contains(n)) {
                self.note(format!("{label}: image {img}: {n}"));
            }
        }
        self.chain.insert(id);
    }

    fn input_edge(&self, node: u64, port: u64) -> Option<E> {
        self.old.iter().find(|e| e.to == node && e.to_port == port).copied()
    }

    /// Where the value arriving through `e` comes from after migration (`None` = removed mask).
    fn source_of(&mut self, e: E) -> Option<(u64, u64)> {
        if is_mask_kind(self.kinds.get(&e.from).map_or("", String::as_str)) {
            let out = self.resolve(e.from)?;
            Some((out, if out == e.from { e.from_port } else { 0 }))
        } else {
            Some((e.from, e.from_port))
        }
    }

    fn drop_node(&mut self, id: u64, why: &str) -> Option<u64> {
        let label = self.label(id);
        self.nodes.remove(&id);
        self.note(format!("{label}: {why}"));
        self.resolved.insert(id, None);
        None
    }

    /// Rebuilds the mask node `id`; returns the node that now outputs the mask.
    fn resolve(&mut self, id: u64) -> Option<u64> {
        if let Some(r) = self.resolved.get(&id) {
            return *r;
        }
        if !self.in_progress.insert(id) {
            return None;
        }
        let kind = self.kinds.get(&id).cloned().unwrap_or_default();
        let out = match kind.as_str() {
            "GradientMask" => {
                self.rebuild(id, "Generator", &convert_gradient);
                self.framed.push(id);
                Some(id)
            }
            "RadialMask" => {
                self.rebuild(id, "Generator", &convert_radial);
                self.framed.push(id);
                Some(id)
            }
            "BrushMask" => self.rebuild_brush(id),
            "LuminanceMask" => self.rebuild_luminance(id),
            "HueMask" => {
                self.drop_node(id, "has no equivalent in graph format 3 and was removed; the effect it controlled now applies without it");
                None
            }
            "MaskAdjust" => self.rebuild_adjust(id),
            "MaskCombine" => self.rebuild_combine(id),
            "DepthEstimate" => {
                if let Some(n) = self.nodes.get_mut(&id) {
                    n.insert("kind".into(), json!("DepthMap"));
                }
                Some(id)
            }
            _ => None,
        };
        self.in_progress.remove(&id);
        self.resolved.insert(id, out);
        out
    }

    fn rebuild_brush(&mut self, id: u64) -> Option<u64> {
        let images = self.images_of(id);
        let node = self.nodes.get(&id)?;
        let inv_all = param_of(node, None, "invert", 0.0) >= 0.5;
        let inv_img: Vec<(String, bool)> = images.iter().map(|i| (i.clone(), param_of(node, Some(i), "invert", 0.0) >= 0.5)).collect();
        let any_invert = inv_all || inv_img.iter().any(|(_, v)| *v);
        let pos = self.pos_of(id);
        // The node itself becomes the Draw; an inverted brush gets a Curves node behind it.
        let draw = if any_invert {
            let d = self.new_node("Draw", [pos[0] - 180.0, pos[1]]);
            let src = self.nodes.get(&id)?.clone();
            let dn = self.nodes.get_mut(&d)?;
            for key in ["mode", "data", "individual_data"] {
                if let Some(v) = src.get(key) {
                    dn.insert(key.to_owned(), v.clone());
                }
            }
            self.framed.push(d);
            d
        } else {
            self.framed.push(id);
            id
        };
        let strip = |n: &mut Obj| {
            for key in ["all", "individual"] {
                if let Some(Value::Object(m)) = n.get_mut(key) {
                    if key == "all" {
                        m.remove("invert");
                    } else {
                        for v in m.values_mut() {
                            if let Value::Object(p) = v {
                                p.remove("invert");
                            }
                        }
                    }
                }
            }
        };
        if let Some(n) = self.nodes.get_mut(&draw) {
            strip(n);
            n.insert("kind".into(), json!("Draw"));
        }
        self.chain.insert(draw);
        if !any_invert {
            return Some(id);
        }
        // n -> Curves (inversion), data per image where it differs.
        let invert = rgb_curve_set(&adjust_curve(0.0, 1.0, 1.0, true));
        let plain = rgb_curve_set(&adjust_curve(0.0, 1.0, 1.0, false));
        let n = self.nodes.get_mut(&id)?;
        for key in ["data", "individual_data", "all", "individual"] {
            n.remove(key);
        }
        n.insert("kind".into(), json!("PointCurve"));
        n.insert("all".into(), json!({}));
        n.insert("individual".into(), json!({}));
        n.insert("data".into(), if inv_all { invert.clone() } else { plain.clone() });
        let per: Obj = inv_img.iter().map(|(i, v)| (i.clone(), if *v { invert.clone() } else { plain.clone() })).collect();
        if !per.is_empty() {
            n.insert("individual_data".into(), Value::Object(per));
        }
        self.chain.insert(id);
        self.produced.push(E { from: draw, from_port: 0, to: id, to_port: 0 });
        Some(id)
    }

    fn rebuild_luminance(&mut self, id: u64) -> Option<u64> {
        let Some(e) = self.input_edge(id, 0) else {
            return self.drop_node(id, "has no input image; the mask could not be rebuilt and was removed");
        };
        let Some((s, sp)) = self.source_of(e) else {
            return self.drop_node(id, "its input image could not be rebuilt; it was removed");
        };
        let pos = self.pos_of(id);
        // Grey from the AP1 luminance, then the range curve on Red, Green and Blue.
        let bw = self.new_node("BlackWhite", [pos[0] - 180.0, pos[1]]);
        if let Some(n) = self.nodes.get_mut(&bw) {
            n.insert("all".into(), json!({"red": AP1_LUMA[0], "green": AP1_LUMA[1], "blue": AP1_LUMA[2]}));
        }
        self.rebuild(id, "PointCurve", &|p| {
            let (low, high, feather) = (p("low", 0.0), p("high", 1.0), p("feather", 0.1));
            let invert = p("invert", 0.0) >= 0.5;
            Conv { params: Vec::new(), data: Some(rgb_curve_set(&luminance_curve(low, high, feather, invert))), notes: Vec::new() }
        });
        self.produced.push(E { from: s, from_port: sp, to: bw, to_port: 0 });
        self.produced.push(E { from: bw, from_port: 0, to: id, to_port: 0 });
        Some(id)
    }

    fn rebuild_adjust(&mut self, id: u64) -> Option<u64> {
        let Some(e) = self.input_edge(id, 0) else {
            return self.drop_node(id, "has no input mask; it was removed");
        };
        let Some((s, sp)) = self.source_of(e) else {
            return self.drop_node(id, "its input mask was removed, so it was removed too");
        };
        self.rebuild(id, "PointCurve", &|p| {
            let (low, high, gamma) = (p("low", 0.0), p("high", 1.0), p("gamma", 1.0));
            let invert = p("invert", 0.0) >= 0.5;
            Conv { params: Vec::new(), data: Some(rgb_curve_set(&adjust_curve(low, high, gamma, invert))), notes: Vec::new() }
        });
        self.produced.push(E { from: s, from_port: sp, to: id, to_port: 0 });
        Some(id)
    }

    fn rebuild_combine(&mut self, id: u64) -> Option<u64> {
        let (Some(ea), Some(eb)) = (self.input_edge(id, 0), self.input_edge(id, 1)) else {
            return self.drop_node(id, "needs two input masks and one is not connected; it was removed");
        };
        let a = self.source_of(ea);
        let b = self.source_of(eb);
        let (Some((sa, pa)), Some((sb, pb))) = (a, b) else {
            return self.drop_node(id, "one of its input masks was removed, so it was removed too");
        };
        let images = self.images_of(id);
        let node = self.nodes.get(&id)?;
        let mode = param_of(node, None, "mode", 0.0).round() as i32;
        let differs = images.iter().any(|i| param_of(node, Some(i), "mode", 0.0).round() as i32 != mode);
        let pos = self.pos_of(id);
        if differs {
            let label = self.label(id);
            self.note(format!("{label}: the per-image mode is not kept; the mode for All images is used"));
        }
        let layer = |blend: f32| move |_: Param| Conv { params: vec![("l2_blend", blend), ("l2_fit", 3.0)], data: None, notes: Vec::new() };
        match mode {
            // The old combine clamped to 0..1 after every step; a Layer does not.
            // Subtract: a - min(a, b) is never negative.
            2 => {
                let h = self.new_node("Layer", [pos[0] - 180.0, pos[1] + 60.0]);
                if let Some(n) = self.nodes.get_mut(&h) {
                    n.insert("all".into(), json!({"l2_blend": 6.0, "l2_fit": 3.0}));
                }
                self.produced.push(E { from: sa, from_port: pa, to: h, to_port: 0 });
                self.produced.push(E { from: sb, from_port: pb, to: h, to_port: 1 });
                self.rebuild(id, "Layer", &layer(2.0));
                self.produced.push(E { from: sa, from_port: pa, to: id, to_port: 0 });
                self.produced.push(E { from: h, from_port: 0, to: id, to_port: 1 });
            }
            // Add: the Layer, then a curve that clamps at 1.
            1 => {
                let l = self.new_node("Layer", [pos[0] - 180.0, pos[1]]);
                if let Some(n) = self.nodes.get_mut(&l) {
                    n.insert("all".into(), json!({"l2_blend": 1.0, "l2_fit": 3.0}));
                }
                self.produced.push(E { from: sa, from_port: pa, to: l, to_port: 0 });
                self.produced.push(E { from: sb, from_port: pb, to: l, to_port: 1 });
                self.rebuild(id, "PointCurve", &|_| Conv { params: Vec::new(), data: Some(clamp_curve_set()), notes: Vec::new() });
                self.produced.push(E { from: l, from_port: 0, to: id, to_port: 0 });
            }
            // Multiply, Maximum and Minimum of masks within 0..1 stay within 0..1.
            m => {
                let blend = match m {
                    3 => 7.0,
                    4 => 6.0,
                    _ => 3.0,
                };
                self.rebuild(id, "Layer", &layer(blend));
                self.produced.push(E { from: sa, from_port: pa, to: id, to_port: 0 });
                self.produced.push(E { from: sb, from_port: pb, to: id, to_port: 1 });
            }
        }
        Some(id)
    }

    // ------------------------------------------------------------ consumers

    /// Slot of the exposed input for `parameter`, created when missing.
    fn ensure_slot(&mut self, node: u64, parameter: &str) -> usize {
        let Some(n) = self.nodes.get_mut(&node) else { return 0 };
        let list = n.entry("exposed_inputs").or_insert_with(|| json!([]));
        let Some(arr) = list.as_array_mut() else { return 0 };
        if let Some(i) = arr.iter().position(|e| e.get("parameter").and_then(Value::as_str) == Some(parameter)) {
            return i;
        }
        arr.push(json!({"parameter": parameter, "ty": "Images"}));
        arr.len() - 1
    }

    fn slot_parameter(&self, node: u64, slot: usize) -> Option<String> {
        self.nodes.get(&node)?.get("exposed_inputs")?.as_array()?.get(slot)?.get("parameter")?.as_str().map(str::to_owned)
    }

    /// Rewires every edge that ends in a node whose input layout changed.
    fn migrate_consumers(&mut self) {
        let old_edges = self.old.clone();
        let mut out: Vec<E> = Vec::new();
        // (consumer, slot) pairs that carry a fixed-port mask.
        let mut taken: HashSet<(u64, usize)> = HashSet::new();
        // Blur nodes whose exposed radius was wired in the old file.
        let mut blur_range: BTreeSet<u64> = BTreeSet::new();

        let ordered: Vec<(bool, E)> = old_edges
            .iter()
            .map(|e| (fixed_port_param(self.kinds.get(&e.to).map_or("", String::as_str), e.to_port).is_some(), *e))
            .collect();
        for pass_fixed in [true, false] {
            for (fixed, e) in ordered.iter().filter(|(f, _)| *f == pass_fixed) {
                let e = *e;
                let Some(to_kind) = self.kinds.get(&e.to).cloned() else { continue };
                if !self.nodes.contains_key(&e.to) || is_rebuilt_kind(&to_kind) || to_kind == "Normals" {
                    continue;
                }
                let src = self.source_of(e);
                let (old_len, new_len) = (old_input_len(&to_kind), new_input_len(&to_kind));
                if *fixed {
                    let param = fixed_port_param(&to_kind, e.to_port).unwrap_or("");
                    let to_label = self.label(e.to);
                    let Some((s, sp)) = src else {
                        self.note(format!(
                            "{to_label}: the control input \"{param}\" was connected to {} which was removed; the slider now applies everywhere",
                            self.label(e.from)
                        ));
                        continue;
                    };
                    let slot = self.ensure_slot(e.to, param);
                    taken.insert((e.to, slot));
                    out.push(E { from: s, from_port: sp, to: e.to, to_port: new_len + slot as u64 });
                } else if e.to_port < old_len {
                    // An ordinary image input keeps its number.
                    if let Some((s, sp)) = src {
                        if e.to_port < new_len {
                            out.push(E { from: s, from_port: sp, to: e.to, to_port: e.to_port });
                        }
                    } else {
                        let (a, b) = (self.label(e.to), self.label(e.from));
                        self.note(format!("{a}: its input from {b} was removed"));
                    }
                } else {
                    // An exposed input of the old file: slot numbers keep, ports shift.
                    let slot = (e.to_port - old_len) as usize;
                    let Some(param) = self.slot_parameter(e.to, slot) else { continue };
                    let to_label = self.label(e.to);
                    let Some((s, sp)) = src else {
                        self.note(format!("{to_label}: the control input \"{param}\" came from {} which was removed", self.label(e.from)));
                        continue;
                    };
                    if taken.contains(&(e.to, slot)) {
                        let port = new_len + slot as u64;
                        if to_kind == "Blur" && param == "radius" {
                            // Old: radius = maximum * exposed map * mask. Multiply the two maps.
                            if let Some(idx) = out.iter().position(|o| o.to == e.to && o.to_port == port) {
                                let fixed = out[idx];
                                let pos = self.pos_of(e.to);
                                let l = self.new_node("Layer", [pos[0] - 200.0, pos[1] + 80.0]);
                                if let Some(n) = self.nodes.get_mut(&l) {
                                    n.insert("all".into(), json!({"l2_blend": 3.0, "l2_fit": 3.0}));
                                }
                                out[idx] = E { from: l, from_port: 0, to: e.to, to_port: port };
                                out.push(E { from: fixed.from, from_port: fixed.from_port, to: l, to_port: 0 });
                                out.push(E { from: s, from_port: sp, to: l, to_port: 1 });
                                blur_range.insert(e.to);
                                self.note(format!(
                                    "{to_label}: the exposed radius input and the radius mask port were both connected; the two maps are multiplied and the radius slider is at its maximum, as before"
                                ));
                                continue;
                            }
                        }
                        let extra = if param == "ev" { "; the old result (the exposed map set the stops, the mask the strength) cannot be expressed in format 3 and differs" } else { "" };
                        self.note(format!(
                            "{to_label}: the exposed input \"{param}\" was connected twice (fixed mask port and exposed input); only the mask port is kept{extra}"
                        ));
                        continue;
                    }
                    out.push(E { from: s, from_port: sp, to: e.to, to_port: new_len + slot as u64 });
                    match (to_kind.as_str(), param.as_str()) {
                        ("Blur", "radius") => {
                            blur_range.insert(e.to);
                        }
                        ("Develop" | "Exposure", _) => self.note(format!(
                            "{to_label}: the exposed input \"{param}\" used to map the control over the whole parameter range; in format 3 it scales the slider (black = neutral, white = slider value). Check the slider"
                        )),
                        _ => {}
                    }
                }
            }
        }
        // Old Blur with an exposed radius: the slider was the maximum (1000), now it scales the map.
        for id in &blur_range {
            if let Some(n) = self.nodes.get_mut(id) {
                if let Some(Value::Object(all)) = n.get_mut("all") {
                    all.insert("radius".into(), json!(1000.0));
                }
                if let Some(Value::Object(ind)) = n.get_mut("individual") {
                    for v in ind.values_mut() {
                        if let Value::Object(p) = v {
                            p.remove("radius");
                        }
                    }
                }
            }
        }
        self.edges = out;
    }

    /// Normals -> Normal Map: the depth input and the height input become one image input.
    fn migrate_normals(&mut self) {
        let ids: Vec<u64> = self.nodes.keys().copied().filter(|id| self.kinds.get(id).is_some_and(|k| k == "Normals")).collect();
        for id in ids {
            let label = self.label(id);
            let images = self.images_of(id);
            let Some(node) = self.nodes.get_mut(&id) else { continue };
            let mode = param_of(node, None, "mode", 0.0).round() as i32;
            if images.iter().any(|i| param_of(node, Some(i), "mode", 0.0).round() as i32 != mode) {
                self.notes.push(format!("{label}: the per-image input choice is not available in format 3; the choice for All images is used"));
            }
            if let Some(Value::Object(all)) = node.get_mut("all") {
                all.remove("mode");
            }
            if let Some(Value::Object(ind)) = node.get_mut("individual") {
                for v in ind.values_mut() {
                    if let Value::Object(p) = v {
                        p.remove("mode");
                    }
                }
            }
            node.insert("kind".into(), json!("NormalMap"));
            let used = if mode == 1 { 1 } else { 0 };
            let other = 1 - used;
            if let Some(e) = self.input_edge(id, other) {
                let l = self.label(e.from);
                self.note(format!("{label}: the unused {} input from {l} was disconnected", if other == 0 { "depth" } else { "height" }));
            }
            let Some(e) = self.input_edge(id, used) else { continue };
            if let Some((s, sp)) = self.source_of(e) {
                self.produced.push(E { from: s, from_port: sp, to: id, to_port: 0 });
            } else {
                let l = self.label(e.from);
                self.note(format!("{label}: its input from {l} was removed"));
            }
        }
    }

    // ------------------------------------------------------------ frames

    fn reaches(&self, from: u64, target: u64) -> bool {
        let mut seen = HashSet::new();
        let mut stack = vec![from];
        while let Some(n) = stack.pop() {
            if n == target {
                return true;
            }
            if !seen.insert(n) {
                continue;
            }
            stack.extend(self.edges.iter().filter(|e| e.from == n).map(|e| e.to));
        }
        false
    }

    /// Chain nodes upstream of `q`, `q` included.
    fn chain_ancestors(&self, q: u64) -> BTreeSet<u64> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![q];
        while let Some(n) = stack.pop() {
            if !self.chain.contains(&n) || !seen.insert(n) {
                continue;
            }
            stack.extend(self.edges.iter().filter(|e| e.to == n).map(|e| e.from));
        }
        seen
    }

    /// Copies the nodes of `set` (and the edges into them); returns old id -> new id.
    fn clone_nodes(&mut self, set: &BTreeSet<u64>) -> HashMap<u64, u64> {
        let mut map = HashMap::new();
        for &old in set {
            let Some(mut n) = self.nodes.get(&old).cloned() else { continue };
            let id = self.next_id;
            self.next_id += 1;
            n.insert("id".into(), json!(id));
            let p = self.pos_of(old);
            let mut y = p[1] + 70.0;
            while self.nodes.values().any(|m| m.get("pos").and_then(Value::as_array).is_some_and(|a| {
                a.first().and_then(Value::as_f64) == Some(p[0]) && a.get(1).and_then(Value::as_f64) == Some(y)
            })) {
                y += 70.0;
            }
            n.insert("pos".into(), json!([p[0], y]));
            self.nodes.insert(id, n);
            self.chain.insert(id);
            if let Some(k) = self.kinds.get(&old).cloned() {
                self.kinds.insert(id, k);
            }
            if self.framed.contains(&old) {
                self.framed.push(id);
            }
            map.insert(old, id);
        }
        for e in self.edges.clone() {
            // The frame of a generated mask is wired per copy afterwards.
            if self.framed.contains(&e.to) && e.to_port == 0 {
                continue;
            }
            if let Some(&to) = map.get(&e.to) {
                self.edges.push(E { from: map.get(&e.from).copied().unwrap_or(e.from), from_port: e.from_port, to, to_port: e.to_port });
            }
        }
        map
    }

    /// The node whose frame and photos a source really carries: walks up through nodes that only
    /// change pixels (Exposure, Curves, ...), so consumers in one pixel chain share one frame.
    fn frame_root(&self, mut s: (u64, u64)) -> (u64, u64) {
        for _ in 0..10_000 {
            if s.1 != 0 || self.chain.contains(&s.0) {
                break;
            }
            let kind = self.nodes.get(&s.0).and_then(|n| n.get("kind")).and_then(Value::as_str).unwrap_or("");
            if !FRAME_KEEPING.contains(&kind) {
                break;
            }
            let Some(up) = self.edges.iter().find(|x| x.to == s.0 && x.to_port == 0) else { break };
            s = (up.from, up.from_port);
        }
        s
    }

    /// Generated masks take the frame (and so the photos) of the nodes they feed, like the old masks did.
    /// A mask used with different frames is duplicated, one copy per frame source.
    fn wire_frames(&mut self) {
        // The only Source of the graph frames a Normal Map that is fed by a mask alone.
        let sources: Vec<u64> =
            self.nodes.iter().filter(|(_, n)| n.get("kind").and_then(Value::as_str) == Some("Source")).map(|(id, _)| *id).collect();
        let single_source = (sources.len() == 1).then(|| (sources[0], 0));
        let mut uses: Vec<(E, Option<(u64, u64)>)> = Vec::new();
        for e in &self.edges {
            if !self.chain.contains(&e.from) || self.chain.contains(&e.to) {
                continue;
            }
            let kind = self.nodes.get(&e.to).and_then(|n| n.get("kind")).and_then(Value::as_str).unwrap_or("");
            let src = if kind == "NormalMap" && e.to_port == 0 {
                single_source
            } else {
                self.edges.iter().find(|x| x.to == e.to && x.to_port == 0 && e.to_port != 0).map(|x| (x.from, x.from_port))
            };
            uses.push((*e, src));
        }
        uses.sort_by_key(|(e, _)| (e.to, e.to_port, e.from));
        // Each use with the frame source it can take (one the mask does not depend on).
        let mut groups: Vec<FrameGroup> = Vec::new();
        for (e, src) in uses {
            let anc = self.chain_ancestors(e.from);
            let gens: Vec<u64> = anc.iter().copied().filter(|g| self.framed.contains(g)).collect();
            if gens.is_empty() {
                continue;
            }
            let Some(s) = src else { continue };
            let root = self.frame_root(s);
            // A frame that comes after the mask (e.g. behind Crop / Rotate) cannot frame the original
            // mask without a cycle: that use gets its own copy, framed by its own input.
            let (key, forced) = if gens.iter().any(|g| self.reaches(*g, root.0)) { (s, true) } else { (root, false) };
            match groups.iter_mut().find(|g| g.0 == key && g.1 == forced) {
                Some(g) => g.2.push((e, anc)),
                None => groups.push((key, forced, vec![(e, anc)])),
            }
        }
        // Ordinary groups first, so that a forced copy never takes the original nodes.
        groups.sort_by_key(|g| g.1);
        let mut used: BTreeSet<u64> = BTreeSet::new();
        for (src, forced, members) in groups {
            let union: BTreeSet<u64> = members.iter().flat_map(|(_, a)| a.iter().copied()).collect();
            let shared = forced || !union.is_disjoint(&used);
            if !forced {
                used.extend(union.iter().copied());
            }
            let map = if shared { self.clone_nodes(&union) } else { HashMap::new() };
            if shared {
                let masks: Vec<u64> = union.iter().copied().filter(|g| self.kinds.get(g).is_some_and(|k| is_mask_kind(k))).collect();
                for g in masks {
                    let l = self.label(g);
                    if forced {
                        let c = members.first().map(|(e, _)| self.label(e.to)).unwrap_or_default();
                        self.note(format!("{l}: {c} saw it in a frame that comes after the mask (e.g. behind Crop / Rotate); a copy was made in that frame, check its placement"));
                    } else {
                        self.note(format!("{l}: it feeds nodes with different frames; a copy was made for each frame"));
                    }
                }
                for (e, _) in &members {
                    if let Some(i) = self.edges.iter().position(|x| x == e) {
                        self.edges[i].from = map.get(&e.from).copied().unwrap_or(e.from);
                    }
                }
            }
            for g in union.iter().filter(|g| self.framed.contains(g)) {
                let g2 = map.get(g).copied().unwrap_or(*g);
                if !self.edges.iter().any(|x| x.to == g2 && x.to_port == 0) {
                    self.edges.push(E { from: src.0, from_port: src.1, to: g2, to_port: 0 });
                }
            }
        }
        // A generated mask that still has no image input renders at its own size and is stretched.
        let unframed: Vec<u64> = self
            .framed
            .iter()
            .copied()
            .filter(|g| self.nodes.contains_key(g) && !self.edges.iter().any(|x| x.to == *g && x.to_port == 0))
            .filter(|g| self.edges.iter().any(|x| x.from == *g))
            .collect();
        for g in unframed {
            let l = self.label(g);
            self.note(format!("{l}: has no image input to take its size and photos from; connect the image it should match"));
        }
    }
}

fn convert_gradient(p: Param) -> Conv {
    let angle = p("angle", 90.0);
    let center = p("center", 0.5);
    let width = p("width", 0.5);
    let a = if angle > 180.0 { angle - 360.0 } else { angle };
    let (sin, cos) = angle.to_radians().sin_cos();
    // Move the gradient origin along the gradient direction so that the old centre is at t = 0.5.
    let cx = 0.5 + (center - 0.5) * cos;
    let cy = 0.5 + (center - 0.5) * sin;
    let mut notes = Vec::new();
    if width < 0.01 {
        notes.push("the hard edge became a 1 % wide transition (the smallest Generator gradient scale)".to_owned());
    }
    Conv {
        params: vec![
            ("gradient_angle", a.clamp(-180.0, 180.0)),
            ("gradient_scale", (width * 100.0).clamp(1.0, 400.0)),
            ("gradient_center_x", (cx * 100.0).clamp(-100.0, 200.0)),
            ("gradient_center_y", (cy * 100.0).clamp(-100.0, 200.0)),
            ("output", 1.0),
        ],
        data: None,
        notes,
    }
}

fn convert_radial(p: Param) -> Conv {
    let (cx, cy) = (p("center_x", 0.5), p("center_y", 0.5));
    let (rx, ry) = (p("radius_x", 0.3), p("radius_y", 0.3));
    let feather = p("feather", 0.5).clamp(0.0, 1.0);
    let angle = p("angle", 0.0);
    let invert = p("invert", 0.0) >= 0.5;
    let mut notes = Vec::new();
    // The old radii were fractions of the image width / height, so the shape stretched with the
    // image. The Generator's `gradient_frame_axes` keeps exactly that: X / Y scales are the
    // diameters as fractions of width / height. The old angle turned the ellipse in pixel space;
    // it has no frame-relative counterpart and is dropped (rotation 0).
    if angle != 0.0 {
        notes.push("the angle is dropped; the Generator radial gradient keeps the radii but is not rotated".to_owned());
    }
    if rx <= 0.0 || ry <= 0.0 {
        notes.push("a zero radius gives an empty mask; a 1 % radius is used".to_owned());
    }
    // Plateau up to d = 1 - feather, then a smoothstep to 0 at d = 1.
    let edge = (1.0 - feather).clamp(0.001, 0.999);
    let (inside, outside) = if invert { ([0.0; 3], [1.0; 3]) } else { ([1.0; 3], [0.0; 3]) };
    let colors = if feather >= 0.999 {
        json!([{"position": 0.0, "color": inside, "midpoint": 0.5}, {"position": 1.0, "color": outside, "midpoint": 0.5}])
    } else {
        json!([
            {"position": 0.0, "color": inside, "midpoint": 0.5},
            {"position": edge, "color": inside, "midpoint": 0.5},
            {"position": 1.0, "color": outside, "midpoint": 0.5}
        ])
    };
    let opacities = json!([{"position": 0.0, "opacity": 1.0, "midpoint": 0.5}, {"position": 1.0, "opacity": 1.0, "midpoint": 0.5}]);
    Conv {
        params: vec![
            ("gradient_style", 1.0),
            ("gradient_scale", (2.0 * rx * 100.0).clamp(1.0, 400.0)),
            ("gradient_scale_y", (2.0 * ry * 100.0).clamp(1.0, 400.0)),
            ("gradient_angle", 0.0),
            ("gradient_frame_axes", 1.0),
            ("gradient_center_x", (cx * 100.0).clamp(-100.0, 200.0)),
            ("gradient_center_y", (cy * 100.0).clamp(-100.0, 200.0)),
            ("ramp_interpolation", 1.0),
            ("output", 1.0),
        ],
        data: Some(json!({"GradientRamp": {"colors": colors, "opacities": opacities}})),
        notes,
    }
}

// ---------------------------------------------------------------- entry points

fn parse_edges(v: &Value, subgraph: bool) -> Result<Vec<E>, GraphError> {
    let Some(arr) = v.as_array() else { return bad("graph file: \"edges\" is not a list") };
    let get = |e: &Value, k: &str, default: Option<u64>| -> Result<u64, GraphError> {
        match e.get(k) {
            Some(x) => x.as_u64().ok_or_else(|| GraphError::Parse(format!("graph file: edge field \"{k}\" is not a number"))),
            None => default.ok_or_else(|| GraphError::Parse(format!("graph file: edge field \"{k}\" is missing"))),
        }
    };
    arr.iter()
        .map(|e| {
            let shift = u64::from(subgraph);
            Ok(E { from: get(e, "from", None)? + shift, from_port: get(e, "from_port", Some(0))?, to: get(e, "to", None)? + shift, to_port: get(e, "to_port", None)? })
        })
        .collect()
}

fn edges_json(edges: &[E], map: &dyn Fn(u64) -> u64) -> Value {
    Value::Array(
        edges
            .iter()
            .map(|e| {
                let mut o = Obj::new();
                o.insert("from".into(), json!(map(e.from)));
                if e.from_port != 0 {
                    o.insert("from_port".into(), json!(e.from_port));
                }
                o.insert("to".into(), json!(map(e.to)));
                o.insert("to_port".into(), json!(e.to_port));
                Value::Object(o)
            })
            .collect(),
    )
}

fn run(nodes: BTreeMap<u64, Obj>, edges: Vec<E>, next_id: u64) -> Result<Work, GraphError> {
    let kinds: HashMap<u64, String> = nodes
        .iter()
        .map(|(id, n)| Ok((*id, n.get("kind").and_then(Value::as_str).ok_or_else(|| GraphError::Parse(format!("node {id} has no kind")))?.to_owned())))
        .collect::<Result<_, GraphError>>()?;
    let mut w = Work {
        nodes,
        old: edges,
        edges: Vec::new(),
        next_id,
        notes: Vec::new(),
        kinds,
        resolved: HashMap::new(),
        in_progress: HashSet::new(),
        produced: Vec::new(),
        framed: Vec::new(),
        chain: BTreeSet::new(),
    };
    // Exposed inputs carry images only.
    for n in w.nodes.values_mut() {
        if let Some(Value::Array(list)) = n.get_mut("exposed_inputs") {
            for e in list.iter_mut().filter_map(Value::as_object_mut) {
                e.insert("ty".into(), json!("Images"));
            }
        }
    }
    let masks: Vec<u64> = w.kinds.iter().filter(|(_, k)| is_mask_kind(k)).map(|(id, _)| *id).collect();
    let mut masks = masks;
    masks.sort_unstable();
    for id in masks {
        w.resolve(id);
    }
    w.migrate_consumers();
    w.migrate_normals();
    let produced = std::mem::take(&mut w.produced);
    w.edges.extend(produced);
    w.wire_frames();
    // Nodes that still carry an old kind name (Normals handled above) are not expected.
    Ok(w)
}


/// Export toggles that decided before format 5 whether an export copied any metadata, with their defaults.
const OLD_META_TOGGLES: [(&str, bool); 6] = [
    ("meta_camera", true),
    ("meta_exposure", true),
    ("meta_date", true),
    ("meta_gps", false),
    ("meta_author", true),
    ("meta_software", true),
];

fn toggle_in(scope: Option<&Obj>, name: &str) -> Option<bool> {
    scope?.get(name).and_then(Value::as_f64).map(|v| v >= 0.5)
}

/// Whether an export copied metadata before the Keywords toggle existed: any old metadata toggle on.
fn copied_metadata(all: Option<&Obj>, individual: Option<&Obj>) -> bool {
    OLD_META_TOGGLES.iter().any(|&(name, default)| toggle_in(individual, name).or_else(|| toggle_in(all, name)).unwrap_or(default))
}

/// Graph format 5 / sub-graph format 4 added the Export "Keywords" toggle (default on). Exports that copied
/// no metadata before (every old toggle off) must not start embedding keywords, so they get it switched off;
/// per-image overrides are compared with the node-wide value and only get an entry where they differ.
fn keyword_step<'a>(nodes: impl Iterator<Item = &'a mut Obj>) {
    for n in nodes {
        if n.get("kind").and_then(Value::as_str) != Some("Export") {
            continue;
        }
        let all_on = copied_metadata(n.get("all").and_then(Value::as_object), None);
        if !all_on {
            if let Some(Value::Object(all)) = n.get_mut("all") {
                all.entry("meta_keywords").or_insert_with(|| json!(0.0));
            } else {
                n.insert("all".into(), json!({"meta_keywords": 0.0}));
            }
        }
        let all_copy = n.get("all").and_then(Value::as_object).cloned();
        if let Some(Value::Object(ind)) = n.get_mut("individual") {
            for v in ind.values_mut() {
                let Value::Object(p) = v else { continue };
                if p.contains_key("meta_keywords") {
                    continue;
                }
                let on = copied_metadata(all_copy.as_ref(), Some(p));
                if on != all_on {
                    p.insert("meta_keywords".into(), json!(if on { 1.0 } else { 0.0 }));
                }
            }
        }
    }
}

// ===== Export metadata -> Metadata node (graph 8 / sub-graph 7) ===============================
// Before, an Export node carried the metadata choices itself: seven include switches (`meta_*`) and the
// artist / copyright / description texts of its data. They now live in a Metadata node directly upstream of
// the Export. An Export whose choices were all at the defaults gets none (an Export without a Metadata node
// still writes exactly what the defaults wrote). Otherwise the node gets the equivalent per-field edits:
// a switched-off group excludes its fields (GPS is off by default, so it is excluded too, since a Metadata
// node passes every untouched field through), the texts become `Set`s (artist and copyright only while the
// old "Author" switch was on, as before). The old parameters and texts are removed from the Export.

use crate::metadata_edit::{MetaEdits, MetaKey};

const META_PARAMS: [&str; 7] = ["meta_camera", "meta_exposure", "meta_date", "meta_gps", "meta_author", "meta_software", "meta_keywords"];
const META_DEFAULTS: [bool; 7] = [true, true, true, false, true, true, true];
/// EXIF fields (and the keywords) each switch used to cover, as the export writer can write them.
const META_GROUP_FIELDS: [&[&str]; 7] = [
    &["Make", "Model", "LensModel"],
    &["PhotographicSensitivity", "ExposureTime", "FNumber", "FocalLength"],
    &["DateTimeOriginal"],
    &["GPSLatitude", "GPSLatitudeRef", "GPSLongitude", "GPSLongitudeRef", "GPSAltitude", "GPSAltitudeRef"],
    &["Artist", "Copyright"],
    &["Software"],
    &[],
];

struct OldMeta {
    on: [bool; 7],
    artist: String,
    copyright: String,
    description: String,
}

fn old_meta(all: Option<&Obj>, individual: Option<&Obj>, data: Option<&Value>) -> OldMeta {
    let mut on = META_DEFAULTS;
    for (slot, name) in on.iter_mut().zip(META_PARAMS) {
        if let Some(v) = toggle_in(individual, name).or_else(|| toggle_in(all, name)) {
            *slot = v;
        }
    }
    let text = |key: &str| data.and_then(|d| d.get("Export")).and_then(|e| e.get(key)).and_then(Value::as_str).unwrap_or("").to_owned();
    OldMeta { on, artist: text("artist"), copyright: text("copyright"), description: text("description") }
}

impl OldMeta {
    fn is_default(&self) -> bool {
        self.on == META_DEFAULTS && self.artist.is_empty() && self.copyright.is_empty() && self.description.is_empty()
    }

    fn edits(&self) -> MetaEdits {
        // Every switch off (and so no metadata block at all before): strip everything, then add the texts back.
        let mut e = MetaEdits { strip_all: self.on.iter().all(|on| !on), ..MetaEdits::default() };
        for (i, names) in META_GROUP_FIELDS.iter().enumerate() {
            if !self.on[i] {
                for name in *names {
                    e.exclude(MetaKey::exif(name));
                }
            }
        }
        if !self.on[6] {
            e.exclude(MetaKey::iptc("Keywords"));
        }
        if self.on[4] {
            if !self.artist.is_empty() {
                e.set(MetaKey::exif("Artist"), self.artist.clone());
            }
            if !self.copyright.is_empty() {
                e.set(MetaKey::exif("Copyright"), self.copyright.clone());
            }
        }
        if !self.description.is_empty() {
            e.set(MetaKey::exif("ImageDescription"), self.description.clone());
        }
        e
    }
}

struct MetaPlan {
    all: MetaEdits,
    /// Per-image edits that differ from `all`, keyed like the Export's `individual`.
    per: BTreeMap<String, MetaEdits>,
    mode: Value,
    pos: [f64; 2],
}

/// Reads the old metadata choices of an Export node and removes them from it. `None`: nothing to migrate
/// (`force`: migrate even when every choice is at its default, e.g. GPS off by default).
fn take_export_meta(node: &mut Obj, force: bool) -> Option<MetaPlan> {
    let all_p = node.get("all").and_then(Value::as_object).cloned();
    let ind_p = node.get("individual").and_then(Value::as_object).cloned();
    let data = node.get("data").cloned();
    let ind_d = node.get("individual_data").and_then(Value::as_object).cloned();
    let base = old_meta(all_p.as_ref(), None, data.as_ref());
    let base_edits = base.edits();
    let mut needed = force || !base.is_default();
    let mut keys: BTreeSet<String> = BTreeSet::new();
    keys.extend(ind_p.iter().flat_map(|m| m.keys().cloned()));
    keys.extend(ind_d.iter().flat_map(|m| m.keys().cloned()));
    let mut per = BTreeMap::new();
    for k in keys {
        let own = ind_p.as_ref().and_then(|m| m.get(&k)).and_then(Value::as_object);
        let d = ind_d.as_ref().and_then(|m| m.get(&k)).or(data.as_ref());
        let m = old_meta(all_p.as_ref(), own, d);
        needed |= !m.is_default();
        let e = m.edits();
        if e != base_edits {
            per.insert(k, e);
        }
    }
    // Remove the old choices (also where nothing is migrated: they are at their defaults).
    let strip_params = |v: &mut Value| {
        if let Some(m) = v.as_object_mut() {
            m.retain(|k, _| !META_PARAMS.contains(&k.as_str()));
        }
    };
    let strip_text = |v: &mut Value| {
        if let Some(Value::Object(e)) = v.get_mut("Export") {
            for k in ["artist", "copyright", "description"] {
                e.remove(k);
            }
        }
    };
    if let Some(v) = node.get_mut("all") {
        strip_params(v);
    }
    if let Some(Value::Object(m)) = node.get_mut("individual") {
        m.values_mut().for_each(strip_params);
    }
    if let Some(v) = node.get_mut("data") {
        strip_text(v);
    }
    if let Some(Value::Object(m)) = node.get_mut("individual_data") {
        m.values_mut().for_each(strip_text);
    }
    let pos = node.get("pos").and_then(Value::as_array).and_then(|p| Some([p.first()?.as_f64()?, p.get(1)?.as_f64()?])).unwrap_or([0.0, 0.0]);
    let mode = if per.is_empty() { json!("All") } else { node.get("mode").cloned().unwrap_or_else(|| json!("All")) };
    needed.then_some(MetaPlan { all: base_edits, per, mode, pos })
}

fn for_each_node(obj: &mut Obj, mut f: impl FnMut(&mut Value)) {
    match obj.get_mut("nodes") {
        Some(Value::Object(nodes)) => nodes.values_mut().for_each(&mut f),
        Some(Value::Array(nodes)) => nodes.iter_mut().for_each(&mut f),
        _ => {}
    }
}

/// Adds the Metadata node of `plan` between the inputs of Export `export` and the Export; returns its id
/// (graph: node id, sub-graph: node index).
fn insert_metadata_node(obj: &mut Obj, sub: bool, export: u64, plan: MetaPlan) -> u64 {
    let data = |e: &MetaEdits| json!({"MetaEdits": serde_json::to_value(e).unwrap_or(Value::Null)});
    let mut node = Obj::new();
    node.insert("kind".into(), json!("Metadata"));
    node.insert("mode".into(), plan.mode.clone());
    node.insert("all".into(), json!({}));
    node.insert("data".into(), data(&plan.all));
    node.insert("pos".into(), json!([plan.pos[0] - 190.0, plan.pos[1]]));
    let id = match obj.get("nodes") {
        Some(Value::Array(nodes)) => nodes.len() as u64,
        Some(Value::Object(nodes)) => {
            let top = nodes.keys().filter_map(|k| k.parse::<u64>().ok()).max().unwrap_or(0);
            obj.get("next_id").and_then(Value::as_u64).unwrap_or(1).max(top + 1)
        }
        _ => return export,
    };
    if !sub {
        node.insert("id".into(), json!(id));
        node.insert("individual".into(), json!({}));
        if !plan.per.is_empty() {
            let per: Obj = plan.per.iter().map(|(k, e)| (k.clone(), data(e))).collect();
            node.insert("individual_data".into(), Value::Object(per));
        }
    }
    match obj.get_mut("nodes") {
        Some(Value::Array(nodes)) => nodes.push(Value::Object(node)),
        Some(Value::Object(nodes)) => {
            nodes.insert(id.to_string(), Value::Object(node));
        }
        _ => {}
    }
    if !sub {
        obj.insert("next_id".into(), json!(id + 1));
    }
    // Every image wire of the Export now ends in the Metadata node, which feeds the Export.
    if let Some(Value::Array(edges)) = obj.get_mut("edges") {
        for e in edges.iter_mut() {
            if e.get("to").and_then(Value::as_u64) == Some(export) && e.get("to_port").and_then(Value::as_u64) == Some(0) {
                e["to"] = json!(id);
            }
        }
        edges.push(json!({"from": id, "to": export, "to_port": 0}));
    }
    // Groups: the new node joins the Export's group, group inputs that stood for the Export's input now
    // stand for the Metadata node's, and publications of the removed switches go.
    for_each_node(obj, |n| {
        let Some(g) = n.get_mut("group").and_then(Value::as_object_mut) else { return };
        let member = g.get("members").and_then(Value::as_array).is_some_and(|m| m.iter().any(|x| x.as_u64() == Some(export)));
        if member {
            if let Some(Value::Array(m)) = g.get_mut("members") {
                m.push(json!(id));
            }
        }
        if let Some(Value::Array(inputs)) = g.get_mut("inputs") {
            for p in inputs {
                if p.get("node").and_then(Value::as_u64) == Some(export) && p.get("port").and_then(Value::as_u64) == Some(0) {
                    p["node"] = json!(id);
                }
            }
        }
        if let Some(Value::Array(published)) = g.get_mut("published") {
            published.retain(|p| {
                !(p.get("node").and_then(Value::as_u64) == Some(export) && p.get("param").and_then(Value::as_str).is_some_and(|q| META_PARAMS.contains(&q)))
            });
        }
    });
    id
}

fn catalog_metadata(obj: &mut Obj) -> Vec<String> {
    let sub = matches!(obj.get("nodes"), Some(Value::Array(_)));
    let exports: Vec<u64> = match obj.get("nodes") {
        Some(Value::Object(nodes)) => nodes
            .iter()
            .filter(|(_, n)| n.as_object().and_then(kind_of) == Some("Export"))
            .filter_map(|(k, n)| n.get("id").and_then(Value::as_u64).or_else(|| k.parse().ok()))
            .collect(),
        Some(Value::Array(nodes)) => nodes.iter().enumerate().filter(|(_, n)| n.as_object().and_then(kind_of) == Some("Export")).map(|(i, _)| i as u64).collect(),
        _ => Vec::new(),
    };
    let mut notes = Vec::new();
    for export in exports {
        let plan = match obj.get_mut("nodes") {
            Some(Value::Object(nodes)) => nodes.get_mut(&export.to_string()).and_then(Value::as_object_mut).and_then(|n| take_export_meta(n, false)),
            Some(Value::Array(nodes)) => nodes.get_mut(export as usize).and_then(Value::as_object_mut).and_then(|n| take_export_meta(n, false)),
            _ => None,
        };
        if let Some(plan) = plan {
            let id = insert_metadata_node(obj, sub, export, plan);
            notes.push(format!("Node {export} \"Export\": its metadata settings moved to a new Metadata node ({id}) in front of it"));
        }
    }
    notes
}
// ===========================================================================================

// ===== Metadata Filter merged into Split by Metadata (graph 10 / sub-graph 9) =================
// #141: there is ONE filter node now, the old "Split by Metadata" (kind `MetadataSplit`, labelled
// "Metadata Filter"), with up to 12 ranges and one output per range plus "Unmatched". This step
//
//  1. turns every old `MetadataFilter` node into a `MetadataSplit` node with ONE range, and rewires
//     the wires that left it (see the table below);
//  2. moves the wires of old `MetadataSplit` nodes: they had 6 range outputs and Unmatched on port 6,
//     now 12 range outputs and Unmatched on port 12 (range ports 0..=5 stay). Output aliases that
//     were added with "Add Output" sit behind the built-in ports (7.. before, 13.. now) and move
//     with them: group output ports, aliases (`source_port`) and published controls follow.
//
// Old Metadata Filter -> one range [min, max] (name "": the output keeps the label "Range 1"):
//
//   invert  missing   consumers move to   new `missing`  exact?
//   off     Exclude   Range 1 (port 0)    Exclude        yes: present values inside the range
//   off     Include   Range 1 (port 0)    Exclude        NO, closest: images WITHOUT the value
//                                                          (the old "also pass missing") are not
//                                                          carried on; the note says so
//   on      Exclude   Unmatched (12)      Exclude        yes: present values outside the range
//   on      Include   Unmatched (12)      Unmatched      yes: outside the range plus missing
//
// A Keyword filter becomes one range named like the keyword text (cut to 40 characters); `keyword_op`
// stays; "invert" moves the consumers to Unmatched (a Keyword filter never had missing values).
// A range with min > max matched nothing before: it becomes NO range (everything unmatched).
// Individual (per-image) values: `min` / `max` / `measure` / keyword text become the per-image ranges
// of that image; per-image `missing` is translated like the node-wide one. The wiring cannot differ
// per image, so a per-image Invert that differs from the node-wide one is dropped (with a note).
// Published controls of the removed parameters (min, max, invert, missing) are dropped.

const FILTER_PARAMS_GONE: [&str; 4] = ["min", "max", "invert", "missing"];
/// Highest keyword text kept as a range name.
const RANGE_NAME_CHARS: usize = 40;
/// The Keyword measure's stored index.
const KEYWORD_MEASURE: f64 = 5.0;

/// Port of an old Split by Metadata (6 ranges, Unmatched = 6, aliases from 7) in the new one.
fn old_split_port(p: u64) -> u64 {
    match p {
        0..=5 => p,
        6 => 12,
        _ => p + 6,
    }
}

/// Port of an old Metadata Filter (one output, aliases from 1) in the new node (13 outputs).
fn old_filter_port(p: u64, unmatched: bool) -> u64 {
    match p {
        0 if unmatched => 12,
        0 => 0,
        _ => p + 12,
    }
}

/// What happens to a node: an old Split (`None`) or an old Filter whose consumers go to Unmatched (`Some(true)`).
type PortPlan = BTreeMap<u64, Option<bool>>;

fn map_port(plan: &PortPlan, node: u64, port: u64) -> u64 {
    match plan.get(&node) {
        Some(None) => old_split_port(port),
        Some(Some(unmatched)) => old_filter_port(port, *unmatched),
        None => port,
    }
}

fn number_of(map: Option<&Obj>, key: &str) -> Option<f64> {
    map?.get(key).and_then(Value::as_f64)
}

/// The keyword text of a `{"Keyword": "text"}` data value.
fn keyword_text(data: Option<&Value>) -> Option<String> {
    data?.get("Keyword")?.as_str().map(str::to_owned)
}

/// The one range (or none) an old filter scope becomes.
fn filter_ranges(measure: f64, lo: f64, hi: f64, text: &str, cut: &mut bool) -> Value {
    if (measure - KEYWORD_MEASURE).abs() < 0.5 {
        let name: String = text.trim().chars().take(RANGE_NAME_CHARS).collect();
        *cut |= text.trim().chars().count() > RANGE_NAME_CHARS;
        return json!({"Ranges": [{"name": name, "min": 0.0, "max": 0.0}]});
    }
    // min > max matched nothing before: no range at all.
    if lo <= hi {
        json!({"Ranges": [{"name": "", "min": lo, "max": hi}]})
    } else {
        json!({"Ranges": []})
    }
}

/// Rewrites one old Metadata Filter node (in place) into a Split node. Returns whether its consumers
/// move to the Unmatched output, and the notes.
fn convert_filter(node: &mut Obj, label: &str) -> (bool, Vec<String>) {
    let all = node.get("all").and_then(Value::as_object).cloned().unwrap_or_default();
    let individual = node.get("individual").and_then(Value::as_object).cloned().unwrap_or_default();
    let individual_data = node.get("individual_data").and_then(Value::as_object).cloned().unwrap_or_default();
    let all_text = keyword_text(node.get("data")).unwrap_or_default();
    let invert = number_of(Some(&all), "invert").unwrap_or(0.0) >= 0.5;
    let include_missing = number_of(Some(&all), "missing").unwrap_or(0.0) >= 0.5;
    let (all_measure, all_lo, all_hi) = (number_of(Some(&all), "measure").unwrap_or(0.0), number_of(Some(&all), "min").unwrap_or(0.0), number_of(Some(&all), "max").unwrap_or(1_000_000.0));
    let mut cut = false;
    let mut notes = Vec::new();
    // New `missing` for an old one: only the Unmatched output can carry the missing images.
    let new_missing = |old_include: bool| json!(if invert && old_include { 0.0 } else { 1.0 });
    let mut lost_missing = !invert && include_missing;
    let mut dropped_invert = false;

    // Node-wide data.
    node.insert("data".into(), filter_ranges(all_measure, all_lo, all_hi, &all_text, &mut cut));
    let mut new_all = all.clone();
    for k in FILTER_PARAMS_GONE {
        new_all.remove(k);
    }
    new_all.insert("missing".into(), new_missing(include_missing));
    node.insert("all".into(), Value::Object(new_all));

    // Per-image values: every image with its own params or data gets its own range.
    let mut images: BTreeSet<String> = individual.keys().cloned().collect();
    images.extend(individual_data.keys().cloned());
    let mut new_individual = Obj::new();
    let mut new_data = Obj::new();
    for image in &images {
        let own = individual.get(image).and_then(Value::as_object);
        let measure = number_of(own, "measure").unwrap_or(all_measure);
        let lo = number_of(own, "min").unwrap_or(all_lo);
        let hi = number_of(own, "max").unwrap_or(all_hi);
        let text = keyword_text(individual_data.get(image)).unwrap_or_else(|| all_text.clone());
        new_data.insert(image.clone(), filter_ranges(measure, lo, hi, &text, &mut cut));
        if let Some(own) = own {
            if number_of(Some(own), "invert").is_some_and(|v| (v >= 0.5) != invert) {
                dropped_invert = true;
            }
            let mut params = own.clone();
            for k in FILTER_PARAMS_GONE {
                params.remove(k);
            }
            if let Some(m) = number_of(Some(own), "missing") {
                lost_missing |= !invert && m >= 0.5;
                params.insert("missing".into(), new_missing(m >= 0.5));
            }
            if !params.is_empty() {
                new_individual.insert(image.clone(), Value::Object(params));
            }
        }
    }
    if node.contains_key("individual") || !new_individual.is_empty() {
        node.insert("individual".into(), Value::Object(new_individual));
    }
    node.remove("individual_data");
    if !new_data.is_empty() {
        node.insert("individual_data".into(), Value::Object(new_data));
    }
    set_kind(node, "MetadataSplit");

    notes.push(format!("{label} \"Metadata Filter\" became a filter with one range; it passes on through {}", if invert { "its Unmatched output" } else { "its Range 1 output" }));
    if lost_missing {
        notes.push(format!("{label}: images without the metadata value used to pass this filter (Missing metadata: Include); a range cannot carry them, so they no longer pass"));
    }
    if dropped_invert {
        notes.push(format!("{label}: a per-image Invert that differs from the node-wide one cannot be kept (the output a wire leaves from is the same for every image)"));
    }
    if cut {
        notes.push(format!("{label}: a keyword text longer than {RANGE_NAME_CHARS} characters was cut"));
    }
    (invert, notes)
}

/// Rewrites `source_port` of the output aliases of a node whose ports moved.
fn remap_aliases(node: &mut Obj, id: u64, plan: &PortPlan) {
    let Some(Value::Array(aliases)) = node.get_mut("exposed_outputs") else { return };
    for a in aliases.iter_mut().filter(|a| a.is_object()) {
        if let Some(p) = a.get("source_port").and_then(Value::as_u64) {
            a["source_port"] = json!(map_port(plan, id, p));
        }
    }
}

fn catalog_metadata_filter(obj: &mut Obj) -> Vec<String> {
    // (node id or index, old Metadata Filter?)
    let found: Vec<(u64, bool)> = match obj.get("nodes") {
        Some(Value::Object(nodes)) => nodes
            .iter()
            .filter_map(|(key, node)| {
                let filter = match node.get("kind")?.as_str()? {
                    "MetadataFilter" => true,
                    "MetadataSplit" => false,
                    _ => return None,
                };
                Some((key.parse().ok()?, filter))
            })
            .collect(),
        Some(Value::Array(nodes)) => nodes
            .iter()
            .enumerate()
            .filter_map(|(i, node)| match node.get("kind")?.as_str()? {
                "MetadataFilter" => Some((i as u64, true)),
                "MetadataSplit" => Some((i as u64, false)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    if found.is_empty() {
        return Vec::new();
    }
    let mut notes = Vec::new();
    let mut plan = PortPlan::new();
    for &(id, filter) in &found {
        let node = match obj.get_mut("nodes") {
            Some(Value::Object(nodes)) => nodes.get_mut(&id.to_string()),
            Some(Value::Array(nodes)) => nodes.get_mut(id as usize),
            _ => None,
        };
        let Some(node) = node.and_then(Value::as_object_mut) else { continue };
        if filter {
            let (unmatched, n) = convert_filter(node, &format!("Node {id}"));
            notes.extend(n);
            plan.insert(id, Some(unmatched));
        } else {
            plan.insert(id, None);
        }
        remap_aliases(node, id, &plan);
    }
    if let Some(Value::Array(edges)) = obj.get_mut("edges") {
        for e in edges.iter_mut() {
            let Some(from) = e.get("from").and_then(Value::as_u64) else { continue };
            if !plan.contains_key(&from) {
                continue;
            }
            let port = e.get("from_port").and_then(Value::as_u64).unwrap_or(0);
            let new = map_port(&plan, from, port);
            if new != port {
                e["from_port"] = json!(new);
            }
        }
    }
    let converted: BTreeSet<u64> = plan.iter().filter(|(_, v)| v.is_some()).map(|(k, _)| *k).collect();
    for_each_node(obj, |n| {
        let Some(g) = n.get_mut("group").and_then(Value::as_object_mut) else { return };
        if let Some(Value::Array(outputs)) = g.get_mut("outputs") {
            for p in outputs.iter_mut() {
                let (Some(node), Some(port)) = (p.get("node").and_then(Value::as_u64), p.get("port").and_then(Value::as_u64)) else { continue };
                p["port"] = json!(map_port(&plan, node, port));
            }
        }
        if let Some(Value::Array(published)) = g.get_mut("published") {
            let gone = |node: Option<u64>, param: Option<&str>| node.is_some_and(|n| converted.contains(&n)) && param.is_some_and(|p| FILTER_PARAMS_GONE.contains(&p));
            published.retain(|p| !gone(p.get("node").and_then(Value::as_u64), p.get("param").and_then(Value::as_str)));
            for p in published.iter_mut() {
                if let Some(Value::Array(fan)) = p.get_mut("fan") {
                    fan.retain(|t| !gone(t.get("node").and_then(Value::as_u64), t.get("param").and_then(Value::as_str)));
                }
            }
        }
    });
    notes
}

/// Parameters the White Balance (Develop) node used to have. They never reach the pixels any more, so
/// older files that still store them load with the values ignored (silently dropped).
const RETIRED_DEVELOP_PARAMS: &[&str] = &["baseline", "baseline_default", "brightness"];

/// Removes the retired Develop parameters from `nodes` (graph: object keyed by id, sub-graph: array),
/// including per-image values and group entries that publish one of them.
fn retired_develop_step(nodes: &mut Value) {
    let mut list: Vec<(u64, &mut Value)> = match nodes {
        Value::Object(m) => m.iter_mut().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect(),
        Value::Array(a) => a.iter_mut().enumerate().map(|(i, v)| (i as u64, v)).collect(),
        _ => return,
    };
    let mut develop = Vec::new();
    for (id, node) in &mut list {
        let Some(n) = node.as_object_mut() else { continue };
        if n.get("kind").and_then(Value::as_str) != Some("Develop") {
            continue;
        }
        develop.push(*id);
        if let Some(Value::Object(all)) = n.get_mut("all") {
            all.retain(|k, _| !RETIRED_DEVELOP_PARAMS.contains(&k.as_str()));
        }
        if let Some(Value::Object(ind)) = n.get_mut("individual") {
            for v in ind.values_mut() {
                if let Value::Object(p) = v {
                    p.retain(|k, _| !RETIRED_DEVELOP_PARAMS.contains(&k.as_str()));
                }
            }
        }
    }
    if develop.is_empty() {
        return;
    }
    for (_, node) in &mut list {
        let Some(Value::Array(published)) = node.get_mut("group").and_then(|g| g.get_mut("published")) else { continue };
        published.retain(|p| {
            let on_develop = p.get("node").and_then(Value::as_u64).is_some_and(|id| develop.contains(&id));
            let retired = p.get("param").and_then(Value::as_str).is_some_and(|q| RETIRED_DEVELOP_PARAMS.contains(&q));
            !(on_develop && retired)
        });
    }
}

/// Rewrites an older graph document in place into the current format and returns the notes:
/// formats 1 and 2 lose the old mask nodes and ports, formats up to 3 get the Develop tone toggle.
pub(crate) fn migrate_graph(root: &mut Value) -> Result<Vec<String>, GraphError> {
    if let Some(nodes) = root.get_mut("nodes") {
        retired_develop_step(nodes);
    }
    let Some(obj) = root.as_object_mut() else { return Ok(Vec::new()) };
    let Some(version) = obj.get("format_version").and_then(Value::as_u64) else { return Ok(Vec::new()) };
    let mut tone_notes = Vec::new();
    if version < KEYWORD_GRAPH_FORMAT {
        if let Some(Value::Object(nodes)) = obj.get_mut("nodes") {
            keyword_step(nodes.values_mut().filter_map(Value::as_object_mut));
        }
    }
    if version >= MASK_FREE_GRAPH_FORMAT {
        groups_step(obj, version, GROUPS_GRAPH_FORMAT, GROUPS_GRAPH_FORMAT as u32);
        if version < u64::from(GRAPH_FORMAT_VERSION) {
            tone_notes.extend(catalog_step(obj, GRAPH_FORMAT_VERSION, version, false));
        } else {
            // Format 7 files written while Vignette and Grain were still node kinds.
            tone_notes.extend(catalog_vignette_grain(obj));
        }
        return Ok(tone_notes);
    }
    let (Some(nodes_v), Some(edges_v)) = (obj.get("nodes"), obj.get("edges")) else { return Ok(tone_notes) };
    let Some(nodes_o) = nodes_v.as_object() else { return Ok(tone_notes) };
    let mut nodes = BTreeMap::new();
    for (key, v) in nodes_o {
        let Some(o) = v.as_object() else { return bad(format!("node {key} is not an object")) };
        let id: u64 = o.get("id").and_then(Value::as_u64).or_else(|| key.parse().ok()).ok_or_else(|| GraphError::Parse(format!("node {key} has no id")))?;
        if key.parse::<u64>().ok() != Some(id) {
            // Leave the mismatch to the normal consistency check.
            return Ok(tone_notes);
        }
        nodes.insert(id, o.clone());
    }
    let edges = parse_edges(edges_v, false)?;
    let next_id = obj.get("next_id").and_then(Value::as_u64).unwrap_or(1).max(nodes.keys().max().map_or(1, |m| m + 1));
    let w = run(nodes, edges, next_id)?;
    let nodes_out: Obj = w.nodes.iter().map(|(id, n)| (id.to_string(), Value::Object(n.clone()))).collect();
    obj.insert("nodes".into(), Value::Object(nodes_out));
    obj.insert("edges".into(), edges_json(&w.edges, &|i| i));
    obj.insert("next_id".into(), json!(w.next_id));
    obj.insert("format_version".into(), json!(GROUPS_GRAPH_FORMAT));
    tone_notes.extend(w.notes);
    tone_notes.extend(catalog_step(obj, GRAPH_FORMAT_VERSION, version, false));
    Ok(tone_notes)
}

/// Rewrites an older sub-graph document in place into the current format and returns the notes.
pub(crate) fn migrate_subgraph(root: &mut Value) -> Result<Vec<String>, GraphError> {
    if let Some(nodes) = root.get_mut("nodes") {
        retired_develop_step(nodes);
    }
    let Some(obj) = root.as_object_mut() else { return Ok(Vec::new()) };
    let Some(version) = obj.get("format_version").and_then(Value::as_u64) else { return Ok(Vec::new()) };
    let mut tone_notes = Vec::new();
    if version < KEYWORD_SUBGRAPH_FORMAT {
        if let Some(Value::Array(nodes)) = obj.get_mut("nodes") {
            keyword_step(nodes.iter_mut().filter_map(Value::as_object_mut));
        }
    }
    if version >= MASK_FREE_SUBGRAPH_FORMAT {
        groups_step(obj, version, GROUPS_SUBGRAPH_FORMAT, GROUPS_SUBGRAPH_FORMAT as u32);
        if version < u64::from(SUBGRAPH_FORMAT_VERSION) {
            tone_notes.extend(catalog_step(obj, SUBGRAPH_FORMAT_VERSION, version, true));
        } else {
            tone_notes.extend(catalog_vignette_grain(obj));
        }
        return Ok(tone_notes);
    }
    let (Some(nodes_v), Some(edges_v)) = (obj.get("nodes"), obj.get("edges")) else { return Ok(tone_notes) };
    let Some(list) = nodes_v.as_array() else { return Ok(tone_notes) };
    let mut nodes = BTreeMap::new();
    for (i, v) in list.iter().enumerate() {
        let Some(o) = v.as_object() else { return bad(format!("sub-graph node {i} is not an object")) };
        let mut o = o.clone();
        o.insert("id".into(), json!(i as u64 + 1));
        o.entry("all").or_insert_with(|| json!({}));
        o.entry("individual").or_insert_with(|| json!({}));
        nodes.insert(i as u64 + 1, o);
    }
    let edges = parse_edges(edges_v, true)?;
    let count = list.len() as u64;
    let w = run(nodes, edges, count + 1)?;
    // Surviving nodes keep their order; new ones follow.
    let order: Vec<u64> = w.nodes.keys().copied().collect();
    let index: HashMap<u64, u64> = order.iter().enumerate().map(|(i, id)| (*id, i as u64)).collect();
    let nodes_out: Vec<Value> = order
        .iter()
        .map(|id| {
            let mut n = w.nodes[id].clone();
            for key in ["id", "individual", "individual_data"] {
                n.remove(key);
            }
            Value::Object(n)
        })
        .collect();
    obj.insert("nodes".into(), Value::Array(nodes_out));
    obj.insert("edges".into(), edges_json(&w.edges, &|i| index.get(&i).copied().unwrap_or(0)));
    obj.insert("format_version".into(), json!(GROUPS_SUBGRAPH_FORMAT));
    tone_notes.extend(w.notes);
    tone_notes.extend(catalog_step(obj, SUBGRAPH_FORMAT_VERSION, version, true));
    Ok(tone_notes)
}
