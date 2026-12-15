//! Graph 11 / sub-graph 10 removed the Export metadata switches (`meta_*`): what reaches the Export
//! is written, a Metadata Edit node in front of it decides. Files older than graph 8 lost the switches
//! in the graph-8 step already; this step handles graph 8..=10 files, which still stored them.
//!
//! Before, the switches only mattered for an Export with no Metadata node upstream. So per Export:
//!
//! - a Metadata node upstream: the switches had no effect; they are dropped.
//! - no Metadata node upstream and every switch effectively on (GPS switched on explicitly): dropped,
//!   nothing changes.
//! - otherwise (a switch off, which includes GPS at its old default "off"): a Metadata node is inserted
//!   in front of the Export that excludes the same fields (the graph-8 conversion), so the files keep
//!   exactly their metadata and GPS positions do not start leaking into old projects' exports; with a
//!   note naming the excluded groups.
//!
//! Published group controls of the switches are removed.

use serde_json::Value;

use super::{for_each_node, insert_metadata_node, kind_of, take_export_meta, toggle_in, Obj, META_DEFAULTS, META_PARAMS};

const LABELS: [&str; 7] = ["Camera data", "Exposure data", "Date", "GPS location", "Author", "Software", "Keywords"];

fn node_of(obj: &Obj, id: u64) -> Option<&Obj> {
    match obj.get("nodes")? {
        Value::Object(nodes) => nodes.get(&id.to_string())?.as_object(),
        Value::Array(nodes) => nodes.get(usize::try_from(id).ok()?)?.as_object(),
        _ => None,
    }
}

fn node_mut(obj: &mut Obj, id: u64) -> Option<&mut Obj> {
    match obj.get_mut("nodes")? {
        Value::Object(nodes) => nodes.get_mut(&id.to_string())?.as_object_mut(),
        Value::Array(nodes) => nodes.get_mut(usize::try_from(id).ok()?)?.as_object_mut(),
        _ => None,
    }
}

/// The switches effectively off for the node or any image (per-image value, else the All value, else the
/// old default), as indices into `META_PARAMS`.
fn switched_off(n: &Obj) -> Vec<usize> {
    let all = n.get("all").and_then(Value::as_object);
    let mut scopes: Vec<Option<&Obj>> = vec![None];
    if let Some(Value::Object(ind)) = n.get("individual") {
        scopes.extend(ind.values().filter_map(Value::as_object).map(Some));
    }
    (0..META_PARAMS.len())
        .filter(|&i| scopes.iter().any(|own| !toggle_in(*own, META_PARAMS[i]).or_else(|| toggle_in(all, META_PARAMS[i])).unwrap_or(META_DEFAULTS[i])))
        .collect()
}

/// Whether a (not bypassed) Metadata node lies upstream of `export`: every wire into the Export, and into
/// a group holding it, is followed back.
fn metadata_upstream(obj: &Obj, export: u64) -> bool {
    let mut stack = vec![export];
    let mut seen = vec![export];
    let mut groups = Vec::new();
    for_each_node_ref(obj, |id, n| {
        let members = n.get("group").and_then(|g| g.get("members")).and_then(Value::as_array);
        if members.is_some_and(|m| m.iter().any(|x| x.as_u64() == Some(export))) {
            groups.push(id);
        }
    });
    stack.extend(groups.iter().copied());
    seen.extend(groups);
    let edges: Vec<(u64, u64)> = obj
        .get("edges")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|e| Some((e.get("from")?.as_u64()?, e.get("to")?.as_u64()?))).collect())
        .unwrap_or_default();
    while let Some(at) = stack.pop() {
        for &(from, _) in edges.iter().filter(|(_, to)| *to == at) {
            if seen.contains(&from) {
                continue;
            }
            seen.push(from);
            let Some(n) = node_of(obj, from) else { continue };
            let bypassed = n.get("bypassed").and_then(Value::as_bool).unwrap_or(false);
            if kind_of(n) == Some("Metadata") && !bypassed {
                return true;
            }
            stack.push(from);
        }
    }
    false
}

fn for_each_node_ref(obj: &Obj, mut f: impl FnMut(u64, &Obj)) {
    match obj.get("nodes") {
        Some(Value::Object(nodes)) => {
            for (k, v) in nodes {
                if let (Some(o), Ok(id)) = (v.as_object(), k.parse()) {
                    f(o.get("id").and_then(Value::as_u64).unwrap_or(id), o);
                }
            }
        }
        Some(Value::Array(nodes)) => {
            for (i, v) in nodes.iter().enumerate() {
                if let Some(o) = v.as_object() {
                    f(i as u64, o);
                }
            }
        }
        _ => {}
    }
}

fn strip(n: &mut Obj) {
    let drop = |v: &mut Value| {
        if let Some(m) = v.as_object_mut() {
            m.retain(|k, _| !META_PARAMS.contains(&k.as_str()));
        }
    };
    if let Some(v) = n.get_mut("all") {
        drop(v);
    }
    if let Some(Value::Object(m)) = n.get_mut("individual") {
        m.values_mut().for_each(drop);
    }
}

fn drop_publications(obj: &mut Obj, exports: &[u64]) {
    for_each_node(obj, |n| {
        let Some(Value::Array(published)) = n.get_mut("group").and_then(|g| g.get_mut("published")) else { return };
        published.retain(|p| {
            let on_export = p.get("node").and_then(Value::as_u64).is_some_and(|id| exports.contains(&id));
            let meta = p.get("param").and_then(Value::as_str).is_some_and(|q| META_PARAMS.contains(&q));
            !(on_export && meta)
        });
    });
}

pub(super) fn catalog_export_meta(obj: &mut Obj) -> Vec<String> {
    let sub = matches!(obj.get("nodes"), Some(Value::Array(_)));
    let mut exports = Vec::new();
    for_each_node_ref(obj, |id, n| {
        if kind_of(n) == Some("Export") {
            exports.push(id);
        }
    });
    let mut notes = Vec::new();
    for &export in &exports {
        let off = node_of(obj, export).map(switched_off).unwrap_or_default();
        let insert = !off.is_empty() && !metadata_upstream(obj, export);
        let Some(n) = node_mut(obj, export) else { continue };
        if !insert {
            strip(n);
            continue;
        }
        let plan = take_export_meta(n, true);
        strip(n);
        if let Some(plan) = plan {
            let id = insert_metadata_node(obj, sub, export, plan);
            let names: Vec<&str> = off.iter().map(|&i| LABELS[i]).collect();
            notes.push(format!(
                "Node {export} \"Export\": its metadata switches are gone (a Metadata Edit node decides now); {} stay excluded through a new Metadata Edit node ({id}) in front of it",
                names.join(", ")
            ));
        }
    }
    drop_publications(obj, &exports);
    notes
}
