//! The Metadata node's Controls card: every metadata field of the selected image's source file
//! (EXIF / IPTC / XMP / Custom) merged with the node's edits, with include / exclude, an editable
//! value, reset to the original and custom fields. The row model and the edit rules are pure (top of
//! the file, tested); the Slint wiring is below. The widgets are in `ui/meta_node.slint`.
//!
//! Edits are `MetaEdits` stored with `Node::set_data` like every other per-image node data, so the
//! node's All / Individual mode, undo and saving work as for the other nodes. An untouched field has
//! no entry: the original passes through.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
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
        _ => MetaEdits { fields: BTreeMap::new(), strip_all: false },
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

/// Fields of the last few inspected files, so selecting an image again does not read it again.
#[derive(Default)]
pub struct Originals(Vec<(PathBuf, Arc<Vec<(MetaKey, String)>>)>);

impl Originals {
    const KEEP: usize = 8;

    pub fn get(&self, path: &Path) -> Option<Arc<Vec<(MetaKey, String)>>> {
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
    if let Ok(c) = ctx.try_borrow() {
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
    let status = if edits.strip_all { "Strip all is on: the exported file carries no metadata, the edits below are ignored.".to_owned() } else { status };
    s.set_status(status.into());
    s.set_card_shown(true);
}

/// Applies `f` to the selected Metadata node's edits for the selected image: one undoable edit.
fn commit(ui: &MainWindow, c: &mut Ctx, f: impl FnOnce(&mut MetaEdits)) {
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
