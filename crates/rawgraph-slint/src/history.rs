//! Undo/redo of the graph as a bounded stack of snapshots (same model as the egui app's
//! `history.rs`; `Graph` clones share their nodes, so a snapshot is cheap).
//!
//! The history tracks a *baseline*: the last committed graph. Call [`History::commit`] after an
//! edit (the graph canvas does it after every discrete edit and on drag release) and from a timer
//! as a catch-all (the Controls code needs nothing else: a slider drag is one step because the
//! timer only commits while no gesture is active). `commit` records a step only when the graph
//! differs from the baseline.

use std::collections::VecDeque;

use rawgraph_core::Graph;

pub const MAX_STEPS: usize = 200;

pub struct History {
    baseline: Graph,
    undo: VecDeque<Graph>,
    redo: Vec<Graph>,
}

impl Default for History {
    fn default() -> Self {
        Self::new(&Graph::new())
    }
}

impl History {
    pub fn new(initial: &Graph) -> Self {
        Self { baseline: initial.clone(), undo: VecDeque::new(), redo: Vec::new() }
    }

    /// Forgets all steps and starts over from `graph` (project opened).
    pub fn reset(&mut self, graph: &Graph) {
        self.baseline = graph.clone();
        self.undo.clear();
        self.redo.clear();
    }

    /// Records `graph` as a new step when it differs from the last committed state. Returns true
    /// when a step was recorded. A new step drops the redo steps.
    pub fn commit(&mut self, graph: &Graph) -> bool {
        if *graph == self.baseline {
            return false;
        }
        let previous = std::mem::replace(&mut self.baseline, graph.clone());
        self.undo.push_back(previous);
        while self.undo.len() > MAX_STEPS {
            self.undo.pop_front();
        }
        self.redo.clear();
        true
    }

    #[allow(dead_code)] // for the Controls code (menu enable state)
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    #[allow(dead_code)] // for the Controls code (menu enable state)
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    #[cfg(test)]
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// Steps back; returns the graph to put in place of the live one. Commit pending edits first
    /// or they are discarded.
    pub fn undo(&mut self) -> Option<Graph> {
        let previous = self.undo.pop_back()?;
        let undone = std::mem::replace(&mut self.baseline, previous.clone());
        self.redo.push(undone);
        Some(previous)
    }

    pub fn redo(&mut self) -> Option<Graph> {
        let next = self.redo.pop()?;
        let current = std::mem::replace(&mut self.baseline, next.clone());
        self.undo.push_back(current);
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::NodeKind;

    fn count(g: &Graph) -> usize {
        g.nodes().count()
    }

    #[test]
    fn commit_records_only_real_changes_and_undo_redo_walk_the_steps() {
        let mut g = Graph::new();
        let mut h = History::new(&g);
        assert!(!h.commit(&g), "no change, no step");
        g.add_node(NodeKind::Source, [0.0, 0.0]);
        assert!(h.commit(&g));
        assert!(!h.commit(&g));
        g.add_node(NodeKind::Exposure, [200.0, 0.0]);
        assert!(h.commit(&g));
        assert_eq!((h.undo_len(), h.can_undo(), h.can_redo()), (2, true, false));
        let back = h.undo().unwrap();
        assert_eq!(count(&back), 1);
        let back = h.undo().unwrap();
        assert_eq!(count(&back), 0);
        assert!(h.undo().is_none());
        assert_eq!(count(&h.redo().unwrap()), 1);
        assert_eq!(count(&h.redo().unwrap()), 2);
        assert!(h.redo().is_none());
    }

    #[test]
    fn a_new_edit_after_undo_drops_the_redo_steps() {
        let mut g = Graph::new();
        let mut h = History::new(&g);
        g.add_node(NodeKind::Source, [0.0, 0.0]);
        h.commit(&g);
        g = h.undo().unwrap();
        assert!(h.can_redo());
        g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        assert!(h.commit(&g));
        assert!(!h.can_redo());
    }

    #[test]
    fn the_stack_is_bounded_and_reset_clears_it() {
        let mut g = Graph::new();
        let mut h = History::new(&g);
        for _ in 0..MAX_STEPS + 20 {
            g.add_node(NodeKind::Exposure, [0.0, 0.0]);
            h.commit(&g);
        }
        assert_eq!(h.undo_len(), MAX_STEPS);
        h.reset(&g);
        assert!(!h.can_undo() && !h.can_redo());
        assert!(!h.commit(&g));
    }
}
