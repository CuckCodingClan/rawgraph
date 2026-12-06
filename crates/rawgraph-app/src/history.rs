//! Undo/redo of the graph as a bounded stack of snapshots.
//!
//! The history tracks a *baseline*: the last committed graph. Call
//! [`History::commit_if_changed`] every frame; it records a step only when the
//! graph differs from the baseline and no gesture (slider drag, node drag) is
//! still in progress. So a whole drag is exactly one undo step.

use std::collections::VecDeque;

use rawgraph_core::Graph;

pub const MAX_STEPS: usize = 200;

pub struct History {
    baseline: Graph,
    undo: VecDeque<Graph>,
    redo: Vec<Graph>,
    /// Counts every change of the graph that went through the history (commit, undo, redo).
    changes: u64,
}

impl History {
    pub fn new(initial: &Graph) -> Self {
        Self { baseline: initial.clone(), undo: VecDeque::new(), redo: Vec::new(), changes: 0 }
    }

    /// Forgets all steps and starts over from `graph` (new/opened file).
    pub fn reset(&mut self, graph: &Graph) {
        self.baseline = graph.clone();
        self.undo.clear();
        self.redo.clear();
        self.changes += 1;
    }

    /// Number of recorded graph changes so far (for autosave).
    pub fn changes(&self) -> u64 {
        self.changes
    }

    /// Records `graph` as a new step if it differs from the last committed
    /// state. Does nothing while `gesture_active`. Returns true if a step was
    /// recorded.
    pub fn commit_if_changed(&mut self, graph: &Graph, gesture_active: bool) -> bool {
        if gesture_active || *graph == self.baseline {
            return false;
        }
        let previous = std::mem::replace(&mut self.baseline, graph.clone());
        self.undo.push_back(previous);
        while self.undo.len() > MAX_STEPS {
            self.undo.pop_front();
        }
        self.redo.clear();
        self.changes += 1;
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    #[cfg(test)]
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// Steps back; returns the graph to restore (the live graph is replaced,
    /// so uncommitted edits are discarded).
    pub fn undo(&mut self) -> Option<Graph> {
        let previous = self.undo.pop_back()?;
        let undone = std::mem::replace(&mut self.baseline, previous.clone());
        self.redo.push(undone);
        self.changes += 1;
        Some(previous)
    }

    pub fn redo(&mut self) -> Option<Graph> {
        let next = self.redo.pop()?;
        let before = std::mem::replace(&mut self.baseline, next.clone());
        self.undo.push_back(before);
        self.changes += 1;
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::{ImageId, NodeKind};

    fn graph_with_exposure() -> (Graph, rawgraph_core::NodeId) {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        (g, id)
    }

    #[test]
    fn a_whole_drag_is_one_step() {
        let (mut g, id) = graph_with_exposure();
        let mut h = History::new(&g);
        for i in 1..=30 {
            g.node_mut(id).unwrap().set_param("ev", ImageId(1), i as f32 * 0.1);
            assert!(!h.commit_if_changed(&g, true), "no step while dragging");
        }
        assert!(h.commit_if_changed(&g, false));
        assert_eq!(h.undo_len(), 1);
        assert!(!h.commit_if_changed(&g, false), "no change, no step");
        let back = h.undo().unwrap();
        assert_eq!(back.node(id).unwrap().param("ev", ImageId(1)), 0.0);
        assert!(h.undo().is_none());
        let again = h.redo().unwrap();
        assert!((again.node(id).unwrap().param("ev", ImageId(1)) - 3.0).abs() < 1e-5);
    }

    #[test]
    fn stack_is_bounded() {
        let (mut g, id) = graph_with_exposure();
        let mut h = History::new(&g);
        for i in 0..(MAX_STEPS + 50) {
            g.node_mut(id).unwrap().pos = [i as f32 + 1.0, 0.0];
            assert!(h.commit_if_changed(&g, false));
        }
        assert_eq!(h.undo_len(), MAX_STEPS);
        let mut steps = 0;
        while h.undo().is_some() {
            steps += 1;
        }
        assert_eq!(steps, MAX_STEPS);
    }

    #[test]
    fn new_edit_clears_redo() {
        let (mut g, id) = graph_with_exposure();
        let mut h = History::new(&g);
        g.node_mut(id).unwrap().pos = [1.0, 1.0];
        h.commit_if_changed(&g, false);
        g = h.undo().unwrap();
        assert!(h.can_redo());
        g.node_mut(id).unwrap().pos = [5.0, 5.0];
        h.commit_if_changed(&g, false);
        assert!(!h.can_redo());
    }

    #[test]
    fn reset_forgets_everything() {
        let (mut g, id) = graph_with_exposure();
        let mut h = History::new(&g);
        g.node_mut(id).unwrap().pos = [1.0, 1.0];
        h.commit_if_changed(&g, false);
        h.reset(&g);
        assert!(!h.can_undo() && !h.can_redo());
    }
}

#[cfg(test)]
mod memory_tests {
    use std::collections::HashSet;

    use rawgraph_core::{BrushStroke, ImageId, NodeData, NodeKind};

    use super::*;

    /// Estimate by counting: a fixed 512 bytes per node plus, for stroke data
    /// of images 1 and 2, 8 bytes per point and 32 bytes per stroke.
    fn node_bytes(node: &rawgraph_core::Node) -> usize {
        let strokes = [ImageId(1), ImageId(2)].into_iter().map(|image| match node.data(image) {
            Some(NodeData::Strokes(s)) => s.iter().map(|k| 32 + k.points.len() * 8).sum(),
            _ => 0usize,
        });
        512 + strokes.sum::<usize>()
    }

    fn snapshots(h: &History) -> impl Iterator<Item = &Graph> {
        std::iter::once(&h.baseline).chain(h.undo.iter()).chain(h.redo.iter())
    }

    /// `(shared, unshared)`: bytes of node data kept by the history when every
    /// node allocation counts once (what is really held), and when every
    /// snapshot would hold private copies of all its nodes (the old full copies).
    fn retained_bytes(h: &History) -> (usize, usize) {
        let mut seen = HashSet::new();
        let (mut shared, mut unshared) = (0, 0);
        for g in snapshots(h) {
            for n in g.nodes() {
                let bytes = node_bytes(n);
                unshared += bytes;
                if g.node_identity(n.id).is_some_and(|p| seen.insert(p)) {
                    shared += bytes;
                }
            }
        }
        (shared, unshared)
    }

    #[test]
    fn two_hundred_parameter_edits_share_the_big_draw_node() {
        let mut g = Graph::new();
        let draw = g.add_node(NodeKind::Draw, [0.0, 0.0]);
        let exposure = g.add_node(NodeKind::Exposure, [300.0, 0.0]);
        // 3,000 strokes of 50 points: the data limit is 2,000 strokes per image, so two images carry 1,500 each.
        let strokes = |offset: usize| -> Vec<BrushStroke> {
            (0..1500)
                .map(|s| BrushStroke {
                    points: (0..50).map(|p| [((s + offset) % 97) as f32 / 97.0, p as f32 / 50.0]).collect(),
                    radius: 0.01,
                    hardness: 0.5,
                    flow: 1.0,
                    erase: false,
                })
                .collect()
        };
        assert!(g.node_mut(draw).unwrap().set_data(ImageId(1), Some(NodeData::Strokes(strokes(0)))));
        assert!(g.node_mut(draw).unwrap().set_data(ImageId(2), Some(NodeData::Strokes(strokes(1)))));
        let mut h = History::new(&g);
        for i in 0..MAX_STEPS {
            g.node_mut(exposure).unwrap().set_param("ev", ImageId(1), (i + 1) as f32 * 0.01);
            assert!(h.commit_if_changed(&g, false));
        }
        assert_eq!(h.undo_len(), MAX_STEPS);
        let (shared, unshared) = retained_bytes(&h);
        eprintln!("undo memory, 3000 strokes x 50 points, {MAX_STEPS} edits of another node: before (full copies) {unshared} bytes, after (shared nodes) {shared} bytes, factor {:.0}", unshared as f64 / shared as f64);
        let draw_bytes = node_bytes(g.node(draw).unwrap());
        assert!(draw_bytes > 1_000_000, "the Draw node is big ({draw_bytes} bytes)");
        assert!(shared < draw_bytes * 2, "one copy of the Draw node plus small nodes, got {shared}");
        assert!(unshared > draw_bytes * MAX_STEPS, "full copies would hold it in every step");
        // Every snapshot still has the full data, and undo/redo walk all steps.
        let back = h.undo().unwrap();
        assert!(matches!(back.node(draw).unwrap().data(ImageId(1)), Some(NodeData::Strokes(s)) if s.len() == 1500));
        assert!((back.node(exposure).unwrap().param("ev", ImageId(1)) - 1.99).abs() < 1e-4);
        assert!(h.redo().is_some());
    }

    fn stroke(i: usize) -> BrushStroke {
        BrushStroke { points: (0..40).map(|p| [(i % 89) as f32 / 89.0, p as f32 / 40.0]).collect(), radius: 0.01, hardness: 0.5, flow: 1.0, erase: false }
    }

    /// Adds stroke number `i` to the Draw node (image 1 for even, image 2 for odd `i`: the limit is
    /// 2,000 strokes per image), the way the brush tool does it: read the list, push, store.
    fn add_stroke(g: &mut Graph, draw: rawgraph_core::NodeId, i: usize) {
        let image = ImageId(1 + (i % 2) as u64);
        let mut list = match g.node(draw).unwrap().data(image) {
            Some(NodeData::Strokes(v)) => v.clone(),
            _ => Vec::new(),
        };
        list.push(stroke(i));
        assert!(g.node_mut(draw).unwrap().set_data(image, Some(NodeData::Strokes(list))));
    }

    fn stroke_count(g: &Graph, draw: rawgraph_core::NodeId) -> usize {
        [ImageId(1), ImageId(2)].into_iter().map(|im| if let Some(NodeData::Strokes(s)) = g.node(draw).unwrap().data(im) { s.len() } else { 0 }).sum()
    }

    /// `(unique, all)` point bytes held by the history: every point allocation once, and as if each
    /// snapshot owned private copies (the old behaviour), plus the stroke list spine of all snapshots.
    fn point_bytes(h: &History, draw: rawgraph_core::NodeId) -> (usize, usize, usize) {
        let mut seen = HashSet::new();
        let (mut unique, mut all, mut spine) = (0, 0, 0);
        for g in snapshots(h) {
            for im in [ImageId(1), ImageId(2)] {
                let Some(NodeData::Strokes(list)) = g.node(draw).unwrap().data(im) else { continue };
                spine += list.len() * std::mem::size_of::<BrushStroke>();
                for k in list {
                    all += k.points.len() * 8;
                    if seen.insert(k.points.identity()) {
                        unique += k.points.len() * 8;
                    }
                }
            }
        }
        (unique, all, spine)
    }

    #[test]
    fn three_thousand_single_stroke_steps_share_the_points() {
        let mut g = Graph::new();
        let draw = g.add_node(NodeKind::Draw, [0.0, 0.0]);
        let mut h = History::new(&g);
        for i in 0..3000 {
            add_stroke(&mut g, draw, i);
            assert!(h.commit_if_changed(&g, false));
        }
        assert_eq!(h.undo_len(), MAX_STEPS);
        let (unique, all, spine) = point_bytes(&h, draw);
        eprintln!("undo memory, 3000 strokes x 40 points added one per step, {MAX_STEPS} steps kept: points before (private copies) {all} bytes, after (shared) {unique} bytes, factor {:.0}; stroke list spines {spine} bytes", all as f64 / unique as f64);
        assert_eq!(unique, 3000 * 40 * 8, "every stroke's points exist once");
        assert!(all > unique * 50, "private copies would hold {all} bytes");
        // The stroke before the last one is the very same allocation in the live graph and in the step before.
        let before = h.undo.back().unwrap();
        let (live, old) = (g.node(draw).unwrap().data(ImageId(1)), before.node(draw).unwrap().data(ImageId(1)));
        let (Some(NodeData::Strokes(live)), Some(NodeData::Strokes(old))) = (live, old) else { panic!("no strokes") };
        let old_stroke = old.last().unwrap();
        assert!(live.iter().any(|k| k.points.identity() == old_stroke.points.identity()), "the prefix is shared");
        assert_eq!(live.len(), 1500);
    }

    #[test]
    fn undo_all_restores_the_original_redo_all_the_final_and_a_branch_drops_the_tail() {
        let mut g = Graph::new();
        let draw = g.add_node(NodeKind::Draw, [0.0, 0.0]);
        let original = g.clone();
        let mut h = History::new(&g);
        let mut states = vec![g.clone()];
        for i in 0..120 {
            add_stroke(&mut g, draw, i);
            assert!(h.commit_if_changed(&g, false));
            states.push(g.clone());
        }
        let final_graph = g.clone();
        let mut at = 120;
        while let Some(prev) = h.undo() {
            at -= 1;
            assert_eq!(prev, states[at], "undo step to {at}");
            assert_eq!(stroke_count(&prev, draw), at);
        }
        assert_eq!(at, 0);
        assert_eq!(h.baseline, original);
        while let Some(next) = h.redo() {
            at += 1;
            assert_eq!(next, states[at]);
        }
        assert_eq!(h.baseline, final_graph);
        assert_eq!(serde_json::to_string(&h.baseline).unwrap(), serde_json::to_string(&final_graph).unwrap());
        // Undo 10 steps, then a new edit: the redo tail is gone.
        for _ in 0..10 {
            g = h.undo().unwrap();
        }
        assert!(h.can_redo());
        add_stroke(&mut g, draw, 999);
        assert!(h.commit_if_changed(&g, false));
        assert!(!h.can_redo() && h.redo().is_none());
        assert_eq!(stroke_count(&g, draw), 111);
    }

    #[test]
    fn shared_points_serialise_as_a_plain_list_and_copy_on_write() {
        let a = stroke(1);
        let mut b = a.clone();
        assert_eq!(a.points.identity(), b.points.identity());
        b.points.push([0.5, 0.5]);
        assert_ne!(a.points.identity(), b.points.identity(), "writing copies shared points");
        assert_eq!(a.points.len(), 40);
        let json = serde_json::to_value(&a).unwrap();
        assert!(json["points"].is_array() && json["points"].as_array().unwrap().len() == 40);
        assert_eq!(json["points"][1], serde_json::json!([a.points[1][0], a.points[1][1]]));
        let back: BrushStroke = serde_json::from_value(json).unwrap();
        assert_eq!(back, a);
    }

    #[test]
    fn an_edit_copies_only_the_node_it_changes() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [100.0, 0.0]);
        let mut h = History::new(&g);
        g.node_mut(a).unwrap().set_param("ev", ImageId(1), 1.0);
        assert!(h.commit_if_changed(&g, false));
        let before = h.undo.back().unwrap();
        assert_eq!(before.node_identity(b), g.node_identity(b), "the untouched node is shared");
        assert_ne!(before.node_identity(a), g.node_identity(a), "the edited node was copied");
        assert_eq!(before.node(a).unwrap().param("ev", ImageId(1)), 0.0, "the snapshot keeps the old value");
    }

    #[test]
    fn multi_node_edit_and_restore_graph_are_single_steps() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [100.0, 0.0]);
        let mut h = History::new(&g);
        // Two nodes changed in the same frame: one step, both restored by undo.
        g.node_mut(a).unwrap().set_param("ev", ImageId(1), 1.0);
        g.node_mut(b).unwrap().pos = [5.0, 5.0];
        assert!(h.commit_if_changed(&g, false));
        // A restored whole graph (new nodes, other edges) is one step as well.
        let mut other = Graph::new();
        other.add_node(NodeKind::Source, [0.0, 0.0]);
        assert!(h.commit_if_changed(&other, false));
        assert_eq!(h.undo_len(), 2);
        let first = h.undo().unwrap();
        assert!(first.node(a).unwrap().param("ev", ImageId(1)) == 1.0 && first.nodes().count() == 2 && first.nodes().all(|n| n.kind != NodeKind::Source));
        let zero = h.undo().unwrap();
        assert_eq!(zero.node(a).unwrap().param("ev", ImageId(1)), 0.0);
        assert_eq!(zero.node(b).unwrap().pos, [100.0, 0.0]);
        assert_eq!(h.redo().unwrap(), first);
    }
}
