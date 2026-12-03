//! Tests of saving with revisions, the conflict questions, the History window's logic and the
//! small defects of wave 8b-2. No window: temp folders and the pure logic behind the dialogs.

use std::path::{Path, PathBuf};

use rawgraph_core::{Graph, ImageId, Mode, NodeId, NodeKind};
use rawgraph_project::{Flag, Project};

use crate::history::History;
use crate::revisions::{self, Baseline, Row};
use crate::session::tests::{png_project, provider};
use crate::session::Session;

fn session_with_images(dir: &Path, n: usize) -> Session {
    Session::new(png_project(dir, n), provider())
}

fn add(s: &mut Session, kind: NodeKind) -> NodeId {
    let n = s.project.graph.nodes().count() as f32;
    let id = s.project.graph.add_node(kind, [n * 240.0, 300.0]);
    s.touch();
    id
}

fn last_summary(s: &Session) -> String {
    s.project.history().last().map(|e| e.summary.clone()).unwrap_or_default()
}

thread_local! {
    static STORE: std::cell::RefCell<Option<(tempfile::TempDir, rawgraph_project::library::Library)>> = const { std::cell::RefCell::new(None) };
}

/// Saves the session as the next revision of its library project (created on the first call).
fn commit(s: &mut Session, _name: &Path) -> u64 {
    STORE.with(|st| {
        let mut st = st.borrow_mut();
        let (_, lib) = st.get_or_insert_with(|| {
            let dir = tempfile::tempdir().unwrap();
            let lib = rawgraph_project::library::Library::open(&dir.path().join("lib.db")).unwrap();
            (dir, lib)
        });
        if !lib.list().unwrap().iter().any(|p| p.id == s.project.uuid()) {
            let created = lib.create_from("test", s.saveable_project()).unwrap();
            s.library_saved(created);
        }
        let mut p = s.saveable_project();
        let summary = s.save_summary();
        let revision = lib.save(&mut p, &summary).unwrap();
        s.library_saved(p);
        revision
    })
}

// ------------------------------------------------------------------ A1: revisions and summaries

#[test]
fn every_save_is_a_revision_with_a_summary_of_what_changed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("p.rawgraph");
    let mut s = session_with_images(dir.path(), 3);
    let ids: Vec<ImageId> = s.visible().to_vec();

    assert_eq!(commit(&mut s, &file), 1);
    assert_eq!(last_summary(&s), "Saved", "nothing changed since the start");
    assert!(!s.dirty);

    let a = add(&mut s, NodeKind::Exposure);
    add(&mut s, NodeKind::Contrast);
    assert_eq!(commit(&mut s, &file), 2);
    assert_eq!(last_summary(&s), "2 nodes added");

    assert!(s.project.graph.node_mut(a).unwrap().set_param("ev", ImageId(0), 0.4));
    s.touch();
    assert_eq!(commit(&mut s, &file), 3);
    assert_eq!(last_summary(&s), "1 parameter change");

    s.set_rating(ids[0], 4);
    s.set_rating(ids[1], 2);
    s.set_flag(ids[2], Flag::Pick);
    assert_eq!(commit(&mut s, &file), 4);
    assert_eq!(last_summary(&s), "2 ratings, 1 flag");

    s.project.graph.remove_node(a);
    s.touch();
    assert_eq!(commit(&mut s, &file), 5);
    assert!(last_summary(&s).starts_with("1 node removed"), "{}", last_summary(&s));

    assert_eq!(commit(&mut s, &file), 6);
    assert_eq!(last_summary(&s), "Saved");

    assert_eq!(s.project.revision(), 6);
    let revs: Vec<u64> = s.project.history().iter().map(|e| e.revision).collect();
    assert_eq!(revs, [1, 2, 3, 4, 5, 6]);
}

#[test]
fn added_images_and_connection_changes_are_in_the_summary() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Session::new(Project::new(), provider());
    let base = Baseline::of(&s.project);
    let finished = png_project(dir.path(), 4);
    s.finish_scan(finished, true);
    let text = base.summarize(&s.project);
    assert!(text.contains("4 images added"), "{text}");
    let base = Baseline::of(&s.project);
    let out = s.output_node().unwrap();
    s.project.graph.disconnect(out, 0);
    assert_eq!(base.summarize(&s.project), "1 connection change");
}

// ------------------------------------------------------------------ B1 / B2: history window

#[test]
fn history_rows_are_newest_first_with_their_texts() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("h.rawgraph");
    let mut s = session_with_images(dir.path(), 2);
    commit(&mut s, &file);
    add(&mut s, NodeKind::Contrast);
    commit(&mut s, &file);
    s.set_rating(s.visible()[0], 1);
    commit(&mut s, &file);
    let rows = revisions::rows(&s.project);
    assert_eq!(rows.iter().map(|r| r.revision).collect::<Vec<_>>(), [3, 2, 1]);
    assert_eq!(rows[0].summary, "1 rating");
    assert_eq!(rows[1].summary, "1 node added");
    assert!(rows.iter().all(|r| r.has_graph && !r.author.is_empty() && !r.device.is_empty()));
    assert!(rows[0].when.len() == 19 && rows[0].when.as_bytes()[4] == b'-', "{}", rows[0].when);
    assert_eq!(rows[0].summary_text(), "1 rating");
    let dropped = Row { has_graph: false, ..rows[2].clone() };
    assert_eq!(dropped.summary_text(), "Saved (graph not kept)");
}

#[test]
fn the_comparison_names_nodes_and_counts_parameter_changes() {
    let mut old = Graph::new();
    let src = old.add_node(NodeKind::Source, [0.0, 0.0]);
    let exp = old.add_node(NodeKind::Exposure, [200.0, 0.0]);
    let out = old.add_node(NodeKind::Output, [400.0, 0.0]);
    old.connect(src, exp, 0).unwrap();
    old.connect(exp, out, 0).unwrap();
    let mut cur = old.clone();
    assert_eq!(revisions::compare_lines(&cur, &old, &[]), ["This graph is the same as the current one."]);
    // Moving a node is not a difference.
    cur.node_mut(exp).unwrap().pos = [250.0, 40.0];
    assert_eq!(revisions::compare_lines(&cur, &old, &[]).len(), 1);
    cur.node_mut(exp).unwrap().set_param("ev", ImageId(0), 1.5);
    cur.add_node(NodeKind::Contrast, [0.0, 0.0]);
    cur.remove_node(src);
    let lines = revisions::compare_lines(&cur, &old, &[ImageId(1)]);
    let text = lines.join("\n");
    assert!(text.contains("Nodes that come back (1): Source"), "{text}");
    assert!(text.contains("Nodes that go away (1): Contrast"), "{text}");
    assert!(text.contains("Parameters that differ: 1 in 1 node(s)"), "{text}");
    assert!(text.contains("Exposure: 1 value(s)"), "{text}");
}

#[test]
fn the_comparison_is_never_longer_than_ten_lines() {
    let mut old = Graph::new();
    let ids: Vec<NodeId> = (0..25).map(|i| old.add_node(NodeKind::Exposure, [i as f32 * 10.0, 0.0])).collect();
    let mut cur = old.clone();
    for id in &ids {
        cur.node_mut(*id).unwrap().set_param("ev", ImageId(0), 2.0);
    }
    cur.add_node(NodeKind::Contrast, [0.0, 0.0]);
    let lines = revisions::compare_lines(&cur, &old, &[]);
    assert!(lines.len() <= revisions::MAX_COMPARE_LINES, "{lines:?}");
    assert!(lines.last().unwrap().contains("more node(s)"), "{lines:?}");
}

/// A session at revision 2 with a history of the graph: (session, history stack, file, graph of revision 1).
fn restore_setup(dir: &Path) -> (Session, History, PathBuf, Graph) {
    let file = dir.join("r.rawgraph");
    let mut s = session_with_images(dir, 3);
    let mut hist = History::new(&s.project.graph);
    add(&mut s, NodeKind::Exposure);
    hist.commit_if_changed(&s.project.graph, false);
    commit(&mut s, &file);
    let rev1 = s.project.graph.clone();
    add(&mut s, NodeKind::Contrast);
    add(&mut s, NodeKind::Blur);
    hist.commit_if_changed(&s.project.graph, false);
    commit(&mut s, &file);
    (s, hist, file, rev1)
}

#[test]
fn restoring_is_one_undo_step_and_leaves_ratings_flags_and_images_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, mut hist, _file, rev1) = restore_setup(dir.path());
    let ids: Vec<ImageId> = s.visible().to_vec();
    s.set_rating(ids[0], 5);
    s.set_flag(ids[1], Flag::Reject);
    let before = s.project.graph.clone();
    let images_before = s.project.images().to_vec();
    let steps = hist.undo_len();
    s.dirty = false;

    assert_eq!(revisions::restore_graph(&mut s, &mut hist, 1), Ok(true));
    assert_eq!(s.project.graph, rev1);
    assert!(s.dirty, "the project is changed");
    assert_eq!(hist.undo_len(), steps + 1, "exactly one step");
    assert_eq!(s.project.images(), &images_before[..], "ratings, flags and the image list are as they were");
    // A second call with the same target changes nothing.
    assert_eq!(revisions::restore_graph(&mut s, &mut hist, 1), Ok(false));
    assert_eq!(hist.undo_len(), steps + 1);
    // Undo brings the previous graph back in one go.
    assert_eq!(hist.undo(), Some(before));
}

#[test]
fn restoring_a_revision_that_was_not_kept_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, mut hist, _file, _) = restore_setup(dir.path());
    let g = s.project.graph.clone();
    let err = revisions::restore_graph(&mut s, &mut hist, 99).unwrap_err();
    assert!(err.contains("revision 99"), "{err}");
    assert_eq!(s.project.graph, g);
}

#[test]
fn a_restored_graph_with_values_for_images_that_are_gone_still_renders() {
    use rawgraph_engine::{CancelToken, Evaluator};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("m.rawgraph");
    let mut s = session_with_images(dir.path(), 2);
    let mut hist = History::new(&s.project.graph);
    // Revision 1: an Exposure node (per image) with a value for image 999, which does not exist.
    let exp = add(&mut s, NodeKind::Exposure);
    {
        let node = s.project.graph.node_mut(exp).unwrap();
        node.mode = Mode::Individual;
        assert!(node.set_param("ev", ImageId(999), 1.0));
    }
    // It sits between Source and Output like a real graph.
    let out = s.output_node().unwrap();
    s.project.graph.disconnect(out, 0);
    let src = s.project.graph.nodes().find(|n| n.kind == NodeKind::Source).unwrap().id;
    s.project.graph.connect(src, exp, 0).unwrap();
    s.project.graph.connect(exp, out, 0).unwrap();
    s.touch();
    hist.commit_if_changed(&s.project.graph, false);
    commit(&mut s, &file);
    // Later the graph changed.
    s.project.graph.remove_node(exp);
    s.touch();
    hist.commit_if_changed(&s.project.graph, false);
    s.selected_node = Some(exp);

    assert_eq!(revisions::restore_graph(&mut s, &mut hist, 1), Ok(true));
    assert_eq!(s.project.graph.node(exp).unwrap().param("ev", ImageId(999)), 1.0);
    s.sanitize();
    let image = s.current_image();
    let frame = Evaluator::new().eval_image(&s.project.graph, out, image, &*s.provider, &CancelToken::new());
    assert!(frame.is_ok(), "{:?}", frame.err());
    assert!(s.project.graph.validate().is_empty());
}

// ------------------------------------------------------------------ C2 / CLI

#[test]
fn the_new_cli_flags_parse() {
    let cli = crate::cli::parse_args("--open-history --select-revision 2".split(' ').map(str::to_owned)).unwrap();
    assert!(cli.open_history);
    assert_eq!(cli.select_revision, Some(2));
    assert!(crate::cli::parse_args(["--save-project".to_owned(), "a.rawgraph".to_owned()].into_iter()).is_err());
    assert!(crate::cli::parse_args(["--project".to_owned(), "a.rawgraph".to_owned()].into_iter()).is_err());
    assert!(crate::cli::parse_args(["--select-revision".to_owned(), "x".to_owned()].into_iter()).is_err());
}

#[test]
fn the_export_report_goes_to_standard_error_only_when_nobody_else_prints_it() {
    let plain = crate::cli::Cli::default();
    assert!(crate::app::report_on_stderr(&plain));
    let run = crate::cli::Cli { run_export_node: Some(3), ..Default::default() };
    assert!(!crate::app::report_on_stderr(&run), "--run-export-node prints it once itself");
}

// ------------------------------------------------------------------ C3: the end of a long path

#[test]
fn a_long_output_folder_shows_its_end_in_the_field() {
    use eframe::egui;
    let folder = "D:/Photos/2026/Smith_Jones_Hochzeit/Lieferung_final/export_web_2400px";
    let ctx = egui::Context::default();
    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 200.0))), ..Default::default() };
    let mut texts = Vec::new();
    for _ in 0..2 {
        let out = ctx.run_ui(input.clone(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let key = ui.make_persistent_id("c3-field");
                crate::node_ui::text_field(ui, key, folder, 170.0, "not set");
            });
        });
        texts.clear();
        fn walk(s: &egui::Shape, into: &mut Vec<String>) {
            match s {
                egui::Shape::Text(t) => into.push(t.galley.text().to_owned()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, into)),
                _ => {}
            }
        }
        for c in &out.shapes {
            walk(&c.shape, &mut texts);
        }
        out.drop_without_applying_deltas();
    }
    let shown = texts.iter().find(|t| t.contains("export_web")).cloned().unwrap_or_default();
    assert!(shown.starts_with('\u{2026}') && shown.ends_with("export_web_2400px"), "{texts:?}");
    assert!(!shown.contains("Photos"), "{shown}");
}
