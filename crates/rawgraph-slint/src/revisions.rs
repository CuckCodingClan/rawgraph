//! Edit > History… : the revisions of the open project (port of the egui `revisions.rs` and `revs.rs`). Every
//! write of the library adds a revision with a generated summary of what changed; the window lists them newest
//! first, compares one with the current graph and restores its graph as one undoable step. Ratings, flags,
//! labels and the image list are not touched by a restore.
//!
//! The summary, the comparison and the rows are pure and tested below; the glue at the end drives `HistoryUi`
//! (ui/library_dialogs.slint).

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use rawgraph_core::{Graph, ImageId, Mode};
use rawgraph_project::{ColorLabel, Flag, HistoryEntry, Project};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{HistoryRow, HistoryUi, MainWindow, Shared};

// ------------------------------------------------------------------ summary of a save

type Cull = (u8, Flag, Option<ColorLabel>, Vec<String>);

fn cull_of(project: &Project) -> HashMap<ImageId, Cull> {
    project.images().iter().map(|e| (e.id, (e.rating, e.flag, e.color_label, e.keywords.clone()))).collect()
}

/// The state of the document as of the last commit or load: what a new revision's summary is compared against.
#[derive(Clone, Debug)]
pub struct Baseline {
    graph: Graph,
    images: HashMap<ImageId, Cull>,
}

impl Baseline {
    pub fn of(project: &Project) -> Self {
        Self { graph: project.graph.clone(), images: cull_of(project) }
    }

    /// A short factual text of what changed since the baseline; "Saved" when nothing can be derived.
    pub fn summarize(&self, project: &Project) -> String {
        let ids: Vec<ImageId> = project.images().iter().map(|e| e.id).collect();
        let d = diff_graphs(&self.graph, &project.graph, &ids);
        let mut parts: Vec<String> = Vec::new();
        let mut add = |n: usize, one: &str, many: &str| {
            if n > 0 {
                parts.push(format!("{n} {}", if n == 1 { one } else { many }));
            }
        };
        add(d.added.len(), "node added", "nodes added");
        add(d.removed.len(), "node removed", "nodes removed");
        add(d.param_changes, "parameter change", "parameter changes");
        add(d.edge_changes, "connection change", "connection changes");
        let now = cull_of(project);
        add(now.keys().filter(|k| !self.images.contains_key(k)).count(), "image added", "images added");
        add(self.images.keys().filter(|k| !now.contains_key(k)).count(), "image removed", "images removed");
        let both = || now.iter().filter_map(|(k, v)| self.images.get(k).map(|old| (old, v)));
        add(both().filter(|(o, n)| o.0 != n.0).count(), "rating", "ratings");
        add(both().filter(|(o, n)| o.1 != n.1).count(), "flag", "flags");
        add(both().filter(|(o, n)| o.2 != n.2).count(), "label", "labels");
        add(both().filter(|(o, n)| o.3 != n.3).count(), "keyword change", "keyword changes");
        if parts.is_empty() {
            "Saved".to_owned()
        } else {
            parts.join(", ")
        }
    }
}

// ------------------------------------------------------------------ comparing graphs

/// What differs between two graphs (positions of nodes are ignored).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphDiff {
    /// Labels of nodes only in the second graph.
    pub added: Vec<String>,
    /// Labels of nodes only in the first graph.
    pub removed: Vec<String>,
    /// Nodes in both whose parameters or data differ: label and number of differences.
    pub changed: Vec<(String, usize)>,
    pub param_changes: usize,
    pub edge_changes: usize,
}

impl GraphDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty() && self.edge_changes == 0
    }
}

fn node_changes(a: &rawgraph_core::Node, b: &rawgraph_core::Node, images: &[ImageId]) -> usize {
    if a.kind != b.kind {
        return 1;
    }
    let sample: Vec<ImageId> = if images.is_empty() { vec![ImageId(0)] } else { images.to_vec() };
    let per_image = a.mode == Mode::Individual || b.mode == Mode::Individual;
    let used = if per_image { &sample[..] } else { &sample[..1] };
    let mut n = usize::from(a.mode != b.mode);
    for spec in a.kind.params() {
        n += used.iter().filter(|img| a.param(spec.name, **img).to_bits() != b.param(spec.name, **img).to_bits()).count();
    }
    n += used.iter().filter(|img| a.data(**img) != b.data(**img)).count();
    if n == 0 {
        let mut moved = a.clone();
        moved.pos = b.pos;
        if moved != *b {
            n = 1;
        }
    }
    n
}

/// Differences from `old` to `new`; `images` are the images whose individual values are compared.
pub fn diff_graphs(old: &Graph, new: &Graph, images: &[ImageId]) -> GraphDiff {
    let mut d = GraphDiff::default();
    for n in new.nodes() {
        match old.node(n.id) {
            None => d.added.push(n.kind.label().to_owned()),
            Some(o) => {
                let c = node_changes(o, n, images);
                if c > 0 {
                    d.changed.push((n.kind.label().to_owned(), c));
                    d.param_changes += c;
                }
            }
        }
    }
    for o in old.nodes() {
        if new.node(o.id).is_none() {
            d.removed.push(o.kind.label().to_owned());
        }
    }
    d.edge_changes = old.edges().iter().filter(|e| !new.edges().contains(e)).count() + new.edges().iter().filter(|e| !old.edges().contains(e)).count();
    d
}

/// Most lines the comparison shows.
pub const MAX_COMPARE_LINES: usize = 10;

fn list(prefix: &str, labels: &[String]) -> String {
    let shown: Vec<&str> = labels.iter().take(6).map(String::as_str).collect();
    let more = labels.len().saturating_sub(shown.len());
    let tail = if more > 0 { format!(" and {more} more") } else { String::new() };
    format!("{prefix} ({}): {}{tail}", labels.len(), shown.join(", "))
}

/// The comparison of the current graph with the graph of a revision, as lines (at most [`MAX_COMPARE_LINES`])
/// describing what "Restore this graph" would do.
pub fn compare_lines(current: &Graph, revision: &Graph, images: &[ImageId]) -> Vec<String> {
    let d = diff_graphs(current, revision, images);
    if d.is_empty() {
        return vec!["This graph is the same as the current one.".to_owned()];
    }
    let mut lines = Vec::new();
    if !d.added.is_empty() {
        lines.push(list("Nodes that come back", &d.added));
    }
    if !d.removed.is_empty() {
        lines.push(list("Nodes that go away", &d.removed));
    }
    if d.edge_changes > 0 {
        lines.push(format!("Connections that differ: {}", d.edge_changes));
    }
    if !d.changed.is_empty() {
        lines.push(format!("Parameters that differ: {} in {} node(s)", d.param_changes, d.changed.len()));
        let room = MAX_COMPARE_LINES.saturating_sub(lines.len());
        let take = if d.changed.len() > room { room.saturating_sub(1) } else { d.changed.len() };
        for (label, n) in d.changed.iter().take(take) {
            lines.push(format!("   {label}: {n} value(s)"));
        }
        if take < d.changed.len() {
            lines.push(format!("   and {} more node(s)", d.changed.len() - take));
        }
    }
    lines.truncate(MAX_COMPARE_LINES);
    lines
}

// ------------------------------------------------------------------ the history window

/// One line of the history window.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub revision: u64,
    pub when: String,
    pub author: String,
    pub device: String,
    pub summary: String,
    pub has_graph: bool,
}

impl Row {
    fn of(e: &HistoryEntry) -> Self {
        Self { revision: e.revision, when: crate::clock::local_stamp(e.time_unix_ms), author: e.author.clone(), device: e.device.clone(), summary: e.summary.clone(), has_graph: e.has_graph }
    }

    /// The summary, marked when the graph snapshot was dropped.
    pub fn summary_text(&self) -> String {
        if self.has_graph {
            self.summary.clone()
        } else {
            format!("{} (graph not kept)", self.summary)
        }
    }

    /// "author @ device" (either may be empty).
    pub fn who(&self) -> String {
        match (self.author.is_empty(), self.device.is_empty()) {
            (false, false) => format!("{} @ {}", self.author, self.device),
            (false, true) => self.author.clone(),
            (true, false) => self.device.clone(),
            (true, true) => String::new(),
        }
    }
}

/// The revisions of the project, newest first.
pub fn rows(project: &Project) -> Vec<Row> {
    project.history().iter().rev().map(Row::of).collect()
}

/// The graph to put in place for "Restore this graph" with the notes of the migration of a snapshot saved in an
/// older graph format. `Ok(None)`: it is the same graph as the current one.
pub fn restored_graph(project: &Project, revision: u64) -> Result<Option<(Graph, Vec<String>)>, String> {
    let (graph, notes) = project.graph_at_with_notes(revision).ok_or_else(|| format!("The graph of revision {revision} was not kept"))?;
    Ok((graph != project.graph).then_some((graph, notes)))
}

/// What the window shows for the selected row: title and comparison lines.
pub fn compare_for(project: &Project, row: &Row) -> (String, Vec<String>) {
    let title = format!("Revision {} compared with the current graph", row.revision);
    if !row.has_graph {
        return (title, vec!["The graph of this revision was not kept, so it cannot be restored.".to_owned()]);
    }
    let ids: Vec<ImageId> = project.images().iter().map(|e| e.id).collect();
    let lines = match project.graph_at(row.revision) {
        Some(g) => compare_lines(&project.graph, &g, &ids),
        None => vec!["The graph of this revision could not be read.".to_owned()],
    };
    (title, lines)
}

// ------------------------------------------------------------------ glue (UI thread)

#[derive(Default)]
struct State {
    selected: Option<u64>,
    /// Project and revision the rows were built for.
    shown: Option<(String, u64)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

const EMPTY: &str = "No revisions yet. Every write of the project library adds one.";

/// Shows the rows, the comparison and the buttons for the project's current state.
fn push(ui: &MainWindow, project: Option<&Project>) {
    let g = ui.global::<HistoryUi>();
    let rows = project.map(rows).unwrap_or_default();
    let selected = STATE.with(|s| {
        let mut s = s.borrow_mut();
        // A selection that is no longer listed (another project) is dropped.
        if !s.selected.is_some_and(|r| rows.iter().any(|row| row.revision == r)) {
            s.selected = None;
        }
        s.shown = project.map(|p| (p.uuid().to_owned(), p.revision()));
        s.selected
    });
    let selected_row = selected.and_then(|r| rows.iter().find(|row| row.revision == r));
    let items: Vec<HistoryRow> = rows
        .iter()
        .map(|r| HistoryRow { revision: row_number(r.revision), when: r.when.clone().into(), who: r.who().into(), summary: r.summary_text().into(), selected: selected == Some(r.revision) })
        .collect();
    g.set_empty_text(EMPTY.into());
    g.set_rows(ModelRc::new(VecModel::from(items)));
    g.set_has_selection(selected_row.is_some());
    g.set_can_restore(selected_row.is_some_and(|r| r.has_graph));
    match (project, selected_row) {
        (Some(p), Some(row)) => {
            let (title, lines) = compare_for(p, row);
            g.set_compare_title(title.into());
            g.set_compare_lines(ModelRc::new(VecModel::from(lines.into_iter().map(slint::SharedString::from).collect::<Vec<_>>())));
        }
        _ => {
            g.set_compare_title("".into());
            g.set_compare_lines(ModelRc::new(VecModel::from(Vec::<slint::SharedString>::new())));
        }
    }
}

/// The revision number as the window's int. A number that does not fit stays unselectable (never wraps).
pub fn row_number(revision: u64) -> i32 {
    i32::try_from(revision).unwrap_or(i32::MAX)
}

/// Ends a running node drag or slider gesture, so that the restore is an undo step of its own and the edit
/// before it keeps its own step.
fn end_gesture(c: &mut crate::Ctx) {
    c.app.gesture = false;
    c.graph.inter.drag = crate::graph_input::Drag::Idle;
    c.graph.inter.pan_key = false;
    c.graph.drop_target = None;
}

/// Edit > History…
pub fn open(ui: &MainWindow, ctx: &Shared) {
    let Ok(c) = ctx.try_borrow() else { return };
    STATE.with(|s| s.borrow_mut().selected = None);
    push(ui, c.app.project.as_ref());
    ui.global::<HistoryUi>().set_open(true);
}

fn restore(ui: &MainWindow, ctx: &Shared) {
    let Ok(mut c) = ctx.try_borrow_mut() else { return };
    let Some(revision) = STATE.with(|s| s.borrow().selected) else { return };
    let Some(p) = c.app.project.as_ref() else { return };
    let result = restored_graph(p, revision);
    match result {
        Err(e) => crate::graph_glue::say(ui, &mut c, e),
        Ok(None) => crate::graph_glue::say(ui, &mut c, "That graph is the same as the current one".to_owned()),
        Ok(Some((graph, notes))) => {
            // A running gesture ends first, then the edits that wait for their undo step are recorded: neither
            // may end up inside the restore step.
            end_gesture(&mut c);
            crate::graph_glue::commit(&mut c);
            c.app.replace_graph(graph);
            crate::graph_glue::graph_edited(ui, &mut c);
            crate::graph_glue::fit_now(ui, &mut c);
            let mut text = format!("Restored the graph of revision {revision}; Undo brings the previous graph back");
            if !notes.is_empty() {
                text.push_str(&format!(" ({})", notes.join("; ")));
            }
            crate::graph_glue::say(ui, &mut c, text);
            push(ui, c.app.project.as_ref());
        }
    }
}

pub fn install(ui: &MainWindow, ctx: &Shared) -> slint::Timer {
    let g = ui.global::<HistoryUi>();
    g.on_select({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move |revision| {
            let Some(ui) = w.upgrade() else { return };
            STATE.with(|s| s.borrow_mut().selected = u64::try_from(revision).ok());
            if let Ok(c) = c.try_borrow() {
                push(&ui, c.app.project.as_ref());
            }
        }
    });
    g.on_restore({
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                restore(&ui, &c);
            }
        }
    });
    g.on_close({
        let w = ui.as_weak();
        move || {
            if let Some(ui) = w.upgrade() {
                ui.global::<HistoryUi>().set_open(false);
            }
        }
    });
    // A Live Save while the window is open adds a revision: the list follows.
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), {
        let (w, c) = (ui.as_weak(), ctx.clone());
        move || {
            let Some(ui) = w.upgrade() else { return };
            if !ui.global::<HistoryUi>().get_open() {
                return;
            }
            let Ok(c) = c.try_borrow() else { return };
            let now = c.app.project.as_ref().map(|p| (p.uuid().to_owned(), p.revision()));
            if STATE.with(|s| s.borrow().shown != now) {
                push(&ui, c.app.project.as_ref());
            }
        }
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::NodeKind;
    use rawgraph_project::library::Library;

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("rawgraph-slint-revisions-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Source -> Exposure -> Output.
    fn chain() -> (Graph, rawgraph_core::NodeId) {
        let mut g = Graph::new();
        let source = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let output = g.add_node(NodeKind::Output, [600.0, 0.0]);
        let exposure = g.add_node(NodeKind::Exposure, [260.0, 0.0]);
        g.connect(source, exposure, 0).unwrap();
        g.connect(exposure, output, 0).unwrap();
        (g, exposure)
    }

    #[test]
    fn identical_graphs_have_no_diff_and_the_message_says_so() {
        let (g, _) = chain();
        assert!(diff_graphs(&g, &g.clone(), &[]).is_empty());
        assert_eq!(compare_lines(&g, &g.clone(), &[]), vec!["This graph is the same as the current one.".to_owned()]);
    }

    #[test]
    fn added_removed_changed_nodes_and_connections_are_counted() {
        let (old, exposure) = chain();
        let mut new = old.clone();
        new.node_mut(exposure).unwrap().set_param("ev", ImageId(1), 1.5);
        let extra = new.add_node(NodeKind::Blur, [400.0, 80.0]);
        let d = diff_graphs(&old, &new, &[ImageId(1)]);
        assert_eq!(d.added, vec![NodeKind::Blur.label().to_owned()]);
        assert_eq!(d.changed.len(), 1);
        assert!(d.param_changes >= 1 && d.removed.is_empty());
        // Positions alone do not count as a parameter change of kind "edge".
        let mut moved = old.clone();
        moved.node_mut(exposure).unwrap().pos = [300.0, 40.0];
        let dm = diff_graphs(&old, &moved, &[]);
        assert_eq!((dm.edge_changes, dm.added.len(), dm.removed.len()), (0, 0, 0));
        let lines = compare_lines(&old, &new, &[ImageId(1)]);
        assert!(lines[0].starts_with("Nodes that come back (1)"), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("Parameters that differ")));
        // Removing it again: the node goes away, the connection count follows the wires.
        let back = compare_lines(&new, &old, &[ImageId(1)]);
        assert!(back.iter().any(|l| l.starts_with("Nodes that go away (1)")), "{back:?}");
        let mut cut = old.clone();
        let edge = cut.edges()[0];
        assert!(cut.disconnect_edge(edge));
        assert_eq!(diff_graphs(&old, &cut, &[]).edge_changes, 1);
        let _ = extra;
    }

    #[test]
    fn the_comparison_never_has_more_than_ten_lines() {
        let (old, _) = chain();
        let mut new = old.clone();
        for i in 0..30 {
            let n = new.add_node(NodeKind::Exposure, [i as f32 * 10.0, 200.0]);
            new.node_mut(n).unwrap().set_param("ev", ImageId(1), 1.0);
        }
        assert!(compare_lines(&old, &new, &[ImageId(1)]).len() <= MAX_COMPARE_LINES);
        let many: Vec<String> = (0..9).map(|i| format!("n{i}")).collect();
        assert_eq!(list("Nodes", &many), "Nodes (9): n0, n1, n2, n3, n4, n5 and 3 more");
    }

    #[test]
    fn a_summary_names_what_changed_since_the_baseline() {
        let (g, exposure) = chain();
        let mut p = Project::new();
        p.graph = g;
        let base = Baseline::of(&p);
        assert_eq!(base.summarize(&p), "Saved");
        p.graph.node_mut(exposure).unwrap().set_param("ev", ImageId(1), 2.0);
        assert!(base.summarize(&p).contains("parameter change"), "{}", base.summarize(&p));
        p.graph.add_node(NodeKind::Blur, [0.0, 0.0]);
        let s = base.summarize(&p);
        assert!(s.starts_with("1 node added, ") && s.contains("parameter change"), "{s}");
    }

    #[test]
    fn a_summary_counts_ratings_flags_labels_and_keywords() {
        let dir = scratch("cull");
        for n in ["a.png", "b.png"] {
            rawgraph_io::save_srgb8(&dir.join(n), 8, 6, &[90u8; 8 * 6 * 3], 90, true).unwrap();
        }
        let mut p = Project::new();
        p.scan_folder(&dir, false, &rawgraph_io::is_supported, &|_| None);
        let ids: Vec<ImageId> = p.images().iter().map(|e| e.id).collect();
        let base = Baseline::of(&p);
        p.image_mut(ids[0]).unwrap().rating = 4;
        p.image_mut(ids[1]).unwrap().rating = 2;
        p.image_mut(ids[1]).unwrap().flag = Flag::Pick;
        p.image_mut(ids[0]).unwrap().color_label = Some(ColorLabel::Red);
        p.set_keywords(ids[0], &["Food".to_owned()]);
        assert_eq!(base.summarize(&p), "2 ratings, 1 flag, 1 label, 1 keyword change");
        p.remove_images(&[ids[1]]);
        assert!(base.summarize(&p).contains("1 image removed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn revision_numbers_never_wrap_into_the_windows_int() {
        assert_eq!(row_number(7), 7);
        assert_eq!(row_number(u64::from(u32::MAX)), i32::MAX);
        assert_eq!(row_number(u64::MAX), i32::MAX);
    }

    #[test]
    fn rows_are_newest_first_with_their_texts_and_the_graph_of_a_revision_comes_back() {
        let dir = scratch("rows");
        let mut lib = Library::open(&dir.join("projects.sqlite3")).unwrap();
        let mut p = lib.create("Rev").unwrap();
        let (g, exposure) = chain();
        p.graph = g;
        let first = lib.save(&mut p, "first").unwrap();
        let before = p.graph.clone();
        p.graph.node_mut(exposure).unwrap().set_param("ev", ImageId(1), 1.0);
        let base = Baseline::of(&lib.load(p.uuid()).unwrap());
        let summary = base.summarize(&p);
        let second = lib.save(&mut p, &summary).unwrap();
        let loaded = lib.load(p.uuid()).unwrap();
        let r = rows(&loaded);
        assert_eq!(r.iter().map(|r| r.revision).collect::<Vec<_>>(), vec![second, first], "newest first");
        assert_eq!(r[0].summary, summary);
        assert!(r[0].has_graph && r[0].when.len() == 19);
        assert_eq!(r[0].summary_text(), summary);
        // Restoring the first revision: a different graph, equal to what was saved then.
        let (restored, notes) = restored_graph(&loaded, first).unwrap().expect("differs from the current graph");
        assert_eq!(restored, before);
        assert!(notes.is_empty());
        // Restoring the current revision is "the same"; an unknown one is an error.
        assert_eq!(restored_graph(&loaded, second).unwrap(), None);
        assert!(restored_graph(&loaded, 99).is_err());
        // The comparison text of a row.
        let (title, lines) = compare_for(&loaded, &r[1]);
        assert_eq!(title, format!("Revision {first} compared with the current graph"));
        assert!(lines.iter().any(|l| l.starts_with("Parameters that differ")), "{lines:?}");
        let mut dropped = r[1].clone();
        dropped.has_graph = false;
        assert!(dropped.summary_text().ends_with("(graph not kept)"));
        assert!(compare_for(&loaded, &dropped).1[0].contains("not kept"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn who_joins_author_and_device() {
        let row = |a: &str, d: &str| Row { revision: 1, when: String::new(), author: a.into(), device: d.into(), summary: String::new(), has_graph: true };
        assert_eq!(row("manuel", "OSWALD").who(), "manuel @ OSWALD");
        assert_eq!(row("manuel", "").who(), "manuel");
        assert_eq!(row("", "OSWALD").who(), "OSWALD");
        assert_eq!(row("", "").who(), "");
    }
}
