//! The Metadata node's Controls card: every metadata field of the selected image's source file
//! (EXIF / IPTC / XMP / Custom) merged with the node's edits, with include / exclude, an editable
//! value, reset to the original and custom fields. The row model and the edit rules are pure (top of
//! the file, tested); the Slint wiring is below. The widgets are in `ui/meta_node.slint`.
//!
//! Edits are `MetaEdits` stored with `Node::set_data` like every other per-image node data, so the
//! node's All / Individual mode, undo and saving work as for the other nodes. An untouched field has
//! no entry: the original passes through.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rawgraph_core::{FieldEdit, Graph, ImageId, MetaEdits, MetaKey, Node, NodeData, NodeId, NodeKind};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::app::App;
use crate::{Ctx, MainWindow, MetaEditRow, MetaNodeState, Shared};

// ------------------------------------------------------------------------------ pure rules

/// The groups of the list and of the "Add custom field" choice, in display order.
pub const GROUPS: [&str; 4] = ["EXIF", "IPTC", "XMP", "Custom"];

pub const TOKENS_HINT: &str = "Values may use {Model}, {DateTimeOriginal}, {filename}";
pub const RESET_TIP: &str = "Double-click: back to the original value";

/// Which of [`GROUPS`] a key's group belongs to ("EXIF: Photo" is EXIF, "Embedded XMP" is XMP).
pub fn group_slot(group: &str) -> usize {
    let g = group.to_ascii_uppercase();
    if g.starts_with("EXIF") {
        0
    } else if g.starts_with("IPTC") {
        1
    } else if g.contains("XMP") {
        2
    } else {
        3
    }
}

/// The Show: All / Edited / Excluded filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Edited,
    Excluded,
}

impl Filter {
    pub fn from_index(i: i32) -> Filter {
        match i {
            1 => Filter::Edited,
            2 => Filter::Excluded,
            _ => Filter::All,
        }
    }
}

/// One line of the list: a group header or a field.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Line {
    pub header: bool,
    pub group: String,
    pub count: usize,
    pub open: bool,
    pub name: String,
    /// The effective value (an excluded field shows its original).
    pub value: String,
    pub original: String,
    pub has_original: bool,
    /// The value was changed (or the field was added by hand).
    pub edited: bool,
    pub excluded: bool,
    pub key: Option<MetaKey>,
}

fn field_line(key: &MetaKey, original: Option<&str>, edit: Option<&FieldEdit>) -> Line {
    let orig = original.unwrap_or_default();
    let (value, edited, excluded) = match edit {
        Some(FieldEdit::Exclude) => (orig.to_owned(), false, true),
        Some(FieldEdit::Set(v)) => (v.clone(), original != Some(v.as_str()), false),
        None => (orig.to_owned(), false, false),
    };
    Line {
        group: key.group.clone(),
        name: key.name.clone(),
        value,
        original: orig.to_owned(),
        has_original: original.is_some(),
        edited,
        excluded,
        key: Some(key.clone()),
        ..Line::default()
    }
}

fn matches(l: &Line, q: &str) -> bool {
    q.is_empty() || l.name.to_lowercase().contains(q) || l.value.to_lowercase().contains(q) || l.group.to_lowercase().contains(q)
}

/// The list: the fields of the file merged with the edits (fields that exist only as a `Set` show
/// too), filtered and searched, grouped EXIF / IPTC / XMP / Custom with a header (and count) per
/// non-empty group. A collapsed group keeps its header only.
pub fn build_rows(originals: &[(MetaKey, String)], edits: &MetaEdits, search: &str, filter: Filter, collapsed: [bool; 4]) -> Vec<Line> {
    let q = search.trim().to_lowercase();
    let mut fields: Vec<Line> = originals.iter().map(|(k, v)| field_line(k, Some(v), edits.fields.get(k))).collect();
    for (k, e) in &edits.fields {
        if matches!(e, FieldEdit::Set(_)) && !originals.iter().any(|(o, _)| o == k) {
            fields.push(field_line(k, None, Some(e)));
        }
    }
    fields.retain(|l| {
        let shown = match filter {
            Filter::All => true,
            Filter::Edited => l.edited,
            Filter::Excluded => l.excluded,
        };
        shown && matches(l, &q)
    });
    let mut out = Vec::new();
    for (slot, group) in GROUPS.iter().enumerate() {
        let items: Vec<&Line> = fields.iter().filter(|l| group_slot(&l.group) == slot).collect();
        if items.is_empty() {
            continue;
        }
        out.push(Line { header: true, group: (*group).to_owned(), count: items.len(), open: !collapsed[slot], ..Line::default() });
        if !collapsed[slot] {
            out.extend(items.into_iter().cloned());
        }
    }
    out
}

/// (edited, excluded) field counts of `edits`.
pub fn counts(edits: &MetaEdits) -> (usize, usize) {
    let excluded = edits.fields.values().filter(|e| matches!(e, FieldEdit::Exclude)).count();
    (edits.fields.len() - excluded, excluded)
}

/// "3 edited · 2 excluded", "Unchanged" (and "All stripped" while Strip all is on).
pub fn summary_text(edits: &MetaEdits) -> String {
    if edits.strip_all {
        return "All stripped".to_owned();
    }
    let (edited, excluded) = counts(edits);
    let mut parts = Vec::new();
    if edited > 0 {
        parts.push(format!("{edited} edited"));
    }
    if edits.time.fixed.is_some() {
        parts.push("fixed capture time".to_owned());
    } else if !edits.time.is_noop() {
        parts.push("capture time corrected".to_owned());
    }
    if excluded > 0 {
        parts.push(format!("{excluded} excluded"));
    }
    if parts.is_empty() { "Unchanged".to_owned() } else { parts.join(" \u{b7} ") }
}

/// The edits of `n` for `image` (the image's own in Individual mode when it has any, else the All
/// ones); none: unchanged.
pub fn edits_of(n: &Node, image: ImageId) -> MetaEdits {
    match n.data(image) {
        Some(NodeData::MetaEdits(e)) => e.clone(),
        _ => MetaEdits::default(),
    }
}

/// Include (`true`: drop the exclusion, the original or the edited value passes) or exclude a field.
pub fn apply_include(e: &mut MetaEdits, key: &MetaKey, include: bool) {
    if include {
        if matches!(e.fields.get(key), Some(FieldEdit::Exclude)) {
            e.fields.remove(key);
        }
    } else {
        e.fields.insert(key.clone(), FieldEdit::Exclude);
    }
}

/// A typed value: equal to the original it is no edit at all (the original passes through).
pub fn apply_value(e: &mut MetaEdits, key: &MetaKey, original: Option<&str>, text: &str) {
    if original == Some(text) {
        e.fields.remove(key);
    } else {
        e.fields.insert(key.clone(), FieldEdit::Set(text.to_owned()));
    }
}

/// Double-click on the name: back to the original (no entry).
pub fn apply_reset(e: &mut MetaEdits, key: &MetaKey) {
    e.fields.remove(key);
}

/// A hand-made field: group choice (index into [`GROUPS`]), name, value. `None` for an empty name.
pub fn apply_add(e: &mut MetaEdits, group: usize, name: &str, value: &str) -> Option<MetaKey> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let key = MetaKey { group: GROUPS[group.min(GROUPS.len() - 1)].to_owned(), name: name.to_owned() };
    e.fields.insert(key.clone(), FieldEdit::Set(value.to_owned()));
    Some(key)
}

/// Runs `f` on the edits of the Metadata node `id` for `image` and stores the result (every image in
/// All mode, this image only in Individual mode). `Ok(false)`: nothing changed.
pub fn write_edits(g: &mut Graph, id: NodeId, image: ImageId, f: impl FnOnce(&mut MetaEdits)) -> Result<bool, String> {
    let Some(n) = g.node_mut(id).filter(|n| n.kind == NodeKind::Metadata) else { return Err("The node is not a Metadata node".to_owned()) };
    let before = edits_of(n, image);
    let mut after = before.clone();
    f(&mut after);
    if after == before {
        return Ok(false);
    }
    if n.set_data(image, Some(NodeData::MetaEdits(after))) {
        Ok(true)
    } else {
        Err("The metadata edit was refused: at most 1024 characters, no control characters".to_owned())
    }
}

/// The metadata fields of one file (shared between the cache and the card).
pub type Fields = Arc<Vec<(MetaKey, String)>>;

/// Fields of the last few inspected files, so selecting an image again does not read it again.
#[derive(Default)]
pub struct Originals(Vec<(PathBuf, Fields)>);

impl Originals {
    const KEEP: usize = 8;

    pub fn get(&self, path: &Path) -> Option<Fields> {
        self.0.iter().find(|(p, _)| p == path).map(|(_, v)| Arc::clone(v))
    }

    pub fn put(&mut self, path: PathBuf, fields: Vec<(MetaKey, String)>) {
        self.0.retain(|(p, _)| *p != path);
        self.0.push((path, Arc::new(fields)));
        if self.0.len() > Self::KEEP {
            self.0.remove(0);
        }
    }
}

// ------------------------------------------------------------------------------ the wiring

#[derive(Default)]
struct State {
    originals: Originals,
    loading: HashSet<PathBuf>,
    search: String,
    filter: i32,
    collapsed: [bool; 4],
    /// The lines the model shows now: row index -> field.
    lines: Vec<Line>,
}

struct Env {
    weak: slint::Weak<MainWindow>,
    ctx: Shared,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
    static ENV: RefCell<Option<Env>> = const { RefCell::new(None) };
}

fn row_of(l: &Line) -> MetaEditRow {
    MetaEditRow {
        header: l.header,
        group: l.group.clone().into(),
        count: l.count as i32,
        open: l.open,
        name: l.name.clone().into(),
        value: l.value.clone().into(),
        original: l.original.clone().into(),
        has_original: l.has_original,
        edited: l.edited,
        excluded: l.excluded,
    }
}

/// Reads the fields of `path` on a worker thread; the card is refreshed when it is done.
fn request(path: PathBuf) {
    if !ST.with(|st| st.borrow_mut().loading.insert(path.clone())) {
        return;
    }
    let Some(weak) = ENV.with(|e| e.borrow().as_ref().map(|e| e.weak.clone())) else { return };
    let p = path.clone();
    let spawned = std::thread::Builder::new().name("rawgraph-meta-node".into()).spawn(move || {
        let fields = rawgraph_io::read_all_metadata(&p);
        let _ = weak.upgrade_in_event_loop(move |ui| done(&ui, p, fields));
    });
    if spawned.is_err() {
        ST.with(|st| st.borrow_mut().loading.remove(&path));
    }
}

fn done(ui: &MainWindow, path: PathBuf, fields: Vec<(MetaKey, String)>) {
    ST.with(|st| {
        let mut st = st.borrow_mut();
        st.loading.remove(&path);
        st.originals.put(path, fields);
    });
    let Some(ctx) = ENV.with(|e| e.borrow().as_ref().map(|e| e.ctx.clone())) else { return };
    // Bind the borrow result so the `Ref` is dropped before `ctx` (E0597 with the temporary in `if let`).
    let borrowed = ctx.try_borrow();
    if let Ok(c) = borrowed {
        refresh(ui, &c.app);
    }
}

/// Pushes the card of the selected Metadata node (called from `source_controls::refresh`). The
/// model is updated in place when its length is unchanged, so a field being typed in survives.
pub fn refresh(ui: &MainWindow, app: &App) {
    let s = ui.global::<MetaNodeState>();
    let image = app.image.unwrap_or(ImageId(0));
    let sel = app.graph().zip(app.node).and_then(|(g, id)| g.node(id)).filter(|n| n.kind == NodeKind::Metadata && n.group().is_none());
    let Some(n) = sel else {
        s.set_card_shown(false);
        return;
    };
    let edits = edits_of(n, image);
    let path = app.image.and_then(|i| app.project.as_ref()?.image(i)).map(|e| e.path.clone());
    let (originals, status) = match &path {
        Some(p) => match ST.with(|st| st.borrow().originals.get(p)) {
            Some(o) => (o, String::new()),
            None => {
                request(p.clone());
                (Arc::new(Vec::new()), "Reading the metadata of this file\u{2026}".to_owned())
            }
        },
        None => (Arc::new(Vec::new()), "Select an image to list the fields of its file.".to_owned()),
    };
    let (rows, filter) = ST.with(|st| {
        let mut st = st.borrow_mut();
        let lines = build_rows(&originals, &edits, &st.search, Filter::from_index(st.filter), st.collapsed);
        st.lines = lines.clone();
        (lines, st.filter)
    });
    let rows: Vec<MetaEditRow> = rows.iter().map(row_of).collect();
    let current = s.get_rows();
    if current.row_count() == rows.len() {
        for (i, r) in rows.into_iter().enumerate() {
            if current.row_data(i).as_ref() != Some(&r) {
                current.set_row_data(i, r);
            }
        }
    } else {
        s.set_rows(ModelRc::new(VecModel::from(rows)));
    }
    s.set_summary(summary_text(&edits).into());
    s.set_hint(TOKENS_HINT.into());
    s.set_reset_tip(RESET_TIP.into());
    s.set_filter(filter);
    s.set_strip_all(edits.strip_all);
    let status = if edits.strip_all { "Strip all is on: only the fields with an edited value are written.".to_owned() } else { status };
    s.set_status(status.into());
    s.set_card_shown(true);
    if let Some(id) = app.node {
        crate::meta_time::refresh(ui, app, id, app.image, &edits.time);
    }
}

/// Applies `f` to the selected Metadata node's edits for the selected image: one undoable edit.
pub(crate) fn commit(ui: &MainWindow, c: &mut Ctx, f: impl FnOnce(&mut MetaEdits)) {
    let (Some(id), Some(image)) = (c.app.node, c.app.image) else {
        return crate::graph_glue::say(ui, c, "No image selected".to_owned());
    };
    let Some(p) = c.app.project.as_mut() else { return };
    match write_edits(&mut p.graph, id, image, f) {
        Ok(true) => {
            c.app.touch();
            crate::graph_glue::graph_edited(ui, c);
        }
        Ok(false) => refresh(ui, &c.app),
        Err(e) => {
            crate::graph_glue::say(ui, c, e);
            refresh(ui, &c.app);
        }
    }
}

/// The field of list row `i` (`None` for a header or an index outside the list).
fn key_of(i: i32) -> Option<Line> {
    ST.with(|st| st.borrow().lines.get(i.max(0) as usize).filter(|l| !l.header && l.key.is_some()).cloned())
}

pub fn wire(ui: &MainWindow, ctx: &Shared) {
    ENV.with(|e| *e.borrow_mut() = Some(Env { weak: ui.as_weak(), ctx: ctx.clone() }));
    let s = ui.global::<MetaNodeState>();
    s.set_groups(ModelRc::new(VecModel::from(GROUPS.iter().map(|g| SharedString::from(*g)).collect::<Vec<_>>())));

    macro_rules! on {
        ($setter:ident, |$c:ident, $ui:ident $(, $a:ident)*| $body:block) => {{
            let (ctx, weak) = (ctx.clone(), ui.as_weak());
            s.$setter(move |$($a),*| {
                let (Some($ui), Ok(mut guard)) = (weak.upgrade(), ctx.try_borrow_mut()) else { return };
                let $c = &mut *guard;
                $body
            });
        }};
    }

    on!(on_search, |c, ui, text| {
        ST.with(|st| st.borrow_mut().search = text.to_string());
        refresh(&ui, &c.app);
    });
    on!(on_set_filter, |c, ui, i| {
        ST.with(|st| st.borrow_mut().filter = i.clamp(0, 2));
        refresh(&ui, &c.app);
    });
    on!(on_toggle_group, |c, ui, i| {
        let slot = ST.with(|st| st.borrow().lines.get(i.max(0) as usize).filter(|l| l.header).map(|l| group_slot(&l.group)));
        if let Some(slot) = slot {
            ST.with(|st| {
                let mut st = st.borrow_mut();
                st.collapsed[slot] = !st.collapsed[slot];
            });
            refresh(&ui, &c.app);
        }
    });
    on!(on_set_strip_all, |c, ui, on| {
        commit(&ui, c, |e| e.strip_all = on);
    });
    on!(on_include_field, |c, ui, i, on| {
        let Some(key) = key_of(i).and_then(|l| l.key) else { return };
        commit(&ui, c, |e| apply_include(e, &key, on));
    });
    on!(on_set_value, |c, ui, i, text| {
        let Some(line) = key_of(i) else { return };
        let Some(key) = line.key.clone() else { return };
        // Focus left the field without a change.
        if line.value == text.as_str() {
            return;
        }
        let original = line.has_original.then_some(line.original.as_str());
        commit(&ui, c, |e| apply_value(e, &key, original, &text));
    });
    on!(on_reset, |c, ui, i| {
        let Some(key) = key_of(i).and_then(|l| l.key) else { return };
        commit(&ui, c, |e| apply_reset(e, &key));
    });
    on!(on_add_custom, |c, ui, group, name, value| {
        let group = group.max(0) as usize;
        let mut added = false;
        commit(&ui, c, |e| added = apply_add(e, group, &name, &value).is_some());
        if added {
            // A new field must be visible: open its group.
            ST.with(|st| st.borrow_mut().collapsed[group.min(GROUPS.len() - 1)] = false);
            refresh(&ui, &c.app);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMG: ImageId = ImageId(1);
    const OTHER: ImageId = ImageId(2);

    fn key(group: &str, name: &str) -> MetaKey {
        MetaKey { group: group.to_owned(), name: name.to_owned() }
    }

    fn originals() -> Vec<(MetaKey, String)> {
        vec![
            (key("EXIF: Image", "Model"), "EOS R5".to_owned()),
            (key("EXIF: Photo", "ISOSpeedRatings"), "400".to_owned()),
            (key("EXIF: GPS", "GPSLatitude"), "47.1".to_owned()),
            (key("IPTC", "Keywords"), "alps".to_owned()),
            (key("Embedded XMP", "Rating"), "3".to_owned()),
        ]
    }

    fn none() -> MetaEdits {
        MetaEdits::default()
    }

    fn names(rows: &[Line]) -> Vec<String> {
        rows.iter().map(|l| if l.header { format!("[{} {}]", l.group, l.count) } else { l.name.clone() }).collect()
    }

    fn graph() -> (Graph, NodeId) {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Metadata, [0.0, 0.0]);
        (g, id)
    }

    #[test]
    fn rows_are_grouped_with_counts_and_every_field_shows_by_default() {
        let rows = build_rows(&originals(), &none(), "", Filter::All, [false; 4]);
        assert_eq!(names(&rows), ["[EXIF 3]", "Model", "ISOSpeedRatings", "GPSLatitude", "[IPTC 1]", "Keywords", "[XMP 1]", "Rating"]);
        assert!(rows.iter().filter(|l| !l.header).all(|l| !l.edited && !l.excluded && l.has_original));
        // Collapsed group: header only, count kept.
        let rows = build_rows(&originals(), &none(), "", Filter::All, [true, false, false, false]);
        assert_eq!(names(&rows), ["[EXIF 3]", "[IPTC 1]", "Keywords", "[XMP 1]", "Rating"]);
        assert!(!rows[0].open && rows[1].open);
    }

    #[test]
    fn rows_merge_edits_and_additions_with_the_originals() {
        let mut e = none();
        e.fields.insert(key("EXIF: Image", "Model"), FieldEdit::Set("My camera".to_owned()));
        e.fields.insert(key("EXIF: GPS", "GPSLatitude"), FieldEdit::Exclude);
        e.fields.insert(key("Custom", "Project"), FieldEdit::Set("Alps".to_owned()));
        let rows = build_rows(&originals(), &e, "", Filter::All, [false; 4]);
        let by = |n: &str| rows.iter().find(|l| l.name == n).unwrap();
        let model = by("Model");
        assert!(model.edited && !model.excluded);
        assert_eq!((model.value.as_str(), model.original.as_str()), ("My camera", "EOS R5"));
        let gps = by("GPSLatitude");
        assert!(gps.excluded && !gps.edited);
        assert_eq!(gps.value, "47.1", "an excluded field still shows its original");
        let project = by("Project");
        assert!(project.edited && !project.has_original && project.value == "Alps");
        assert_eq!(names(&rows).last().map(String::as_str), Some("Project"));
        assert!(names(&rows).contains(&"[Custom 1]".to_owned()));
        // A Set equal to the original is not an edit.
        let mut same = none();
        same.fields.insert(key("EXIF: Image", "Model"), FieldEdit::Set("EOS R5".to_owned()));
        assert!(!build_rows(&originals(), &same, "", Filter::All, [false; 4]).iter().any(|l| l.edited));
        // An Exclude of a field the file does not have shows nothing.
        let mut ghost = none();
        ghost.fields.insert(key("Custom", "Nope"), FieldEdit::Exclude);
        assert!(!names(&build_rows(&originals(), &ghost, "", Filter::All, [false; 4])).contains(&"Nope".to_owned()));
    }

    #[test]
    fn filter_and_search_narrow_the_list() {
        let mut e = none();
        e.fields.insert(key("EXIF: Image", "Model"), FieldEdit::Set("My camera".to_owned()));
        e.fields.insert(key("EXIF: GPS", "GPSLatitude"), FieldEdit::Exclude);
        e.fields.insert(key("Custom", "Project"), FieldEdit::Set("Alps".to_owned()));
        let list = |q: &str, f| names(&build_rows(&originals(), &e, q, f, [false; 4]));
        assert_eq!(list("", Filter::Edited), ["[EXIF 1]", "Model", "[Custom 1]", "Project"]);
        assert_eq!(list("", Filter::Excluded), ["[EXIF 1]", "GPSLatitude"]);
        // Search: name, effective value and group, case-insensitive.
        assert_eq!(list("  ISO ", Filter::All), ["[EXIF 1]", "ISOSpeedRatings"]);
        assert_eq!(list("my cam", Filter::All), ["[EXIF 1]", "Model"], "the edited value is searched, not the original");
        assert_eq!(list("iptc", Filter::All), ["[IPTC 1]", "Keywords"]);
        assert_eq!(list("zzz", Filter::All), Vec::<String>::new());
        assert_eq!(list("alps", Filter::Edited), ["[Custom 1]", "Project"], "Keywords matches 'alps' but is not edited");
        assert_eq!(Filter::from_index(1), Filter::Edited);
        assert_eq!(Filter::from_index(2), Filter::Excluded);
        assert_eq!(Filter::from_index(9), Filter::All);
    }

    #[test]
    fn groups_map_to_the_four_headings() {
        for (g, slot) in [("EXIF: Photo", 0), ("EXIF (RAW decoder)", 0), ("IPTC", 1), ("Embedded XMP", 2), ("Sidecar XMP", 2), ("Custom", 3), ("GPS", 3)] {
            assert_eq!(group_slot(g), slot, "{g}");
        }
    }

    #[test]
    fn include_edit_and_reset_write_the_right_edits_in_all_mode() {
        let (mut g, id) = graph();
        let model = key("EXIF: Image", "Model");
        assert_eq!(write_edits(&mut g, id, IMG, |e| apply_include(e, &model, false)), Ok(true));
        assert_eq!(edits_of(g.node(id).unwrap(), OTHER).fields.get(&model), Some(&FieldEdit::Exclude), "All mode: every image");
        // Including again drops the exclusion.
        assert_eq!(write_edits(&mut g, id, IMG, |e| apply_include(e, &model, true)), Ok(true));
        assert!(edits_of(g.node(id).unwrap(), IMG).fields.is_empty());
        // Including an untouched field changes nothing.
        assert_eq!(write_edits(&mut g, id, IMG, |e| apply_include(e, &model, true)), Ok(false));
        // A typed value is a Set; the original text is no edit; reset removes the key.
        assert_eq!(write_edits(&mut g, id, IMG, |e| apply_value(e, &model, Some("EOS R5"), "Mine")), Ok(true));
        assert_eq!(edits_of(g.node(id).unwrap(), IMG).fields.get(&model), Some(&FieldEdit::Set("Mine".to_owned())));
        assert_eq!(write_edits(&mut g, id, IMG, |e| apply_value(e, &model, Some("EOS R5"), "EOS R5")), Ok(true));
        assert!(edits_of(g.node(id).unwrap(), IMG).fields.is_empty(), "typing the original back is a reset");
        write_edits(&mut g, id, IMG, |e| apply_value(e, &model, Some("EOS R5"), "Mine")).unwrap();
        assert_eq!(write_edits(&mut g, id, IMG, |e| apply_reset(e, &model)), Ok(true));
        assert!(edits_of(g.node(id).unwrap(), IMG).fields.is_empty());
        // Strip all.
        assert_eq!(write_edits(&mut g, id, IMG, |e| e.strip_all = true), Ok(true));
        assert!(edits_of(g.node(id).unwrap(), OTHER).strip_all);
    }

    #[test]
    fn individual_mode_edits_only_the_selected_image_and_others_inherit_all() {
        let (mut g, id) = graph();
        let model = key("EXIF: Image", "Model");
        let iso = key("EXIF: Photo", "ISOSpeedRatings");
        write_edits(&mut g, id, IMG, |e| apply_include(e, &iso, false)).unwrap();
        g.node_mut(id).unwrap().mode = rawgraph_core::Mode::Individual;
        // The image first inherits the All edits, then diverges.
        assert_eq!(edits_of(g.node(id).unwrap(), IMG).fields.get(&iso), Some(&FieldEdit::Exclude));
        write_edits(&mut g, id, IMG, |e| apply_value(e, &model, Some("EOS R5"), "Mine")).unwrap();
        let own = edits_of(g.node(id).unwrap(), IMG);
        assert_eq!(own.fields.get(&model), Some(&FieldEdit::Set("Mine".to_owned())));
        assert_eq!(own.fields.get(&iso), Some(&FieldEdit::Exclude), "the All edits are the starting point");
        assert!(!edits_of(g.node(id).unwrap(), OTHER).fields.contains_key(&model), "another image keeps the All edits");
        assert_eq!(edits_of(g.node(id).unwrap(), OTHER).fields.get(&iso), Some(&FieldEdit::Exclude));
        // Reset in Individual mode removes the key of this image only.
        write_edits(&mut g, id, IMG, |e| apply_reset(e, &model)).unwrap();
        assert!(!edits_of(g.node(id).unwrap(), IMG).fields.contains_key(&model));
        // Back in All mode the All values are untouched.
        g.node_mut(id).unwrap().mode = rawgraph_core::Mode::All;
        assert_eq!(edits_of(g.node(id).unwrap(), IMG).fields.len(), 1);
    }

    #[test]
    fn custom_fields_are_added_to_the_chosen_group_and_refused_without_a_name() {
        let mut e = none();
        assert_eq!(apply_add(&mut e, 3, "  Project ", "Alps"), Some(key("Custom", "Project")));
        assert_eq!(apply_add(&mut e, 1, "Caption", "x"), Some(key("IPTC", "Caption")));
        assert_eq!(apply_add(&mut e, 99, "Last", "y"), Some(key("Custom", "Last")), "an index outside the list is the last group");
        assert_eq!(apply_add(&mut e, 0, "   ", "z"), None);
        assert_eq!(e.fields.len(), 3);
        let (mut g, id) = graph();
        assert_eq!(write_edits(&mut g, id, IMG, |e| { apply_add(e, 2, "Rights", "me"); }), Ok(true));
        let rows = build_rows(&[], &edits_of(g.node(id).unwrap(), IMG), "", Filter::All, [false; 4]);
        assert_eq!(names(&rows), ["[XMP 1]", "Rights"]);
        // Not a Metadata node.
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        assert!(write_edits(&mut g, src, IMG, |_| {}).is_err());
    }

    #[test]
    fn summary_counts_edited_and_excluded_fields() {
        assert_eq!(summary_text(&none()), "Unchanged");
        let mut e = none();
        e.fields.insert(key("EXIF: Image", "Model"), FieldEdit::Set("a".to_owned()));
        e.fields.insert(key("EXIF: Image", "Make"), FieldEdit::Set("b".to_owned()));
        e.fields.insert(key("EXIF: Image", "Software"), FieldEdit::Set("c".to_owned()));
        e.fields.insert(key("EXIF: GPS", "GPSLatitude"), FieldEdit::Exclude);
        e.fields.insert(key("EXIF: GPS", "GPSLongitude"), FieldEdit::Exclude);
        assert_eq!(counts(&e), (3, 2));
        assert_eq!(summary_text(&e), "3 edited \u{b7} 2 excluded");
        let mut only = none();
        only.fields.insert(key("IPTC", "Keywords"), FieldEdit::Exclude);
        assert_eq!(summary_text(&only), "1 excluded");
        only.strip_all = true;
        assert_eq!(summary_text(&only), "All stripped");
    }

    #[test]
    fn the_metadata_node_summary_in_the_graph_box_and_the_add_search() {
        let (mut g, id) = graph();
        let geo = crate::graph_view::Geometry::from_graph(&g, None, &[]);
        assert_eq!(geo.node(id).unwrap().rows[0].value, "Unchanged");
        let k = key("EXIF: Image", "Model");
        write_edits(&mut g, id, ImageId(0), |e| {
            apply_value(e, &k, None, "x");
            apply_include(e, &key("EXIF: GPS", "GPSLatitude"), false);
        })
        .unwrap();
        let geo = crate::graph_view::Geometry::from_graph(&g, None, &[]);
        assert_eq!(geo.node(id).unwrap().rows[0].value, "1 edited \u{b7} 1 excluded");
        // The add-node search lists it by name and by category.
        assert!(crate::graph_view::search_kinds(&g, "metadata", None, None, None).contains(&NodeKind::Metadata));
        assert_eq!(NodeKind::Metadata.label(), "Metadata Edit");
        assert_eq!(NodeKind::Metadata.category(), "Input/Output");
        assert!(crate::graph_view::search_kinds(&g, "Output", None, None, None).contains(&NodeKind::Metadata));
    }

    #[test]
    fn the_originals_cache_keeps_the_last_eight_files() {
        let mut c = Originals::default();
        for i in 0..10 {
            c.put(PathBuf::from(format!("f{i}")), vec![(key("IPTC", "K"), i.to_string())]);
        }
        assert!(c.get(Path::new("f0")).is_none() && c.get(Path::new("f1")).is_none());
        assert_eq!(c.get(Path::new("f9")).unwrap()[0].1, "9");
        c.put(PathBuf::from("f9"), Vec::new());
        assert!(c.get(Path::new("f9")).unwrap().is_empty(), "a new read replaces the old one");
    }
}
