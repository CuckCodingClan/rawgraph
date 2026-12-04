//! Which graph level the canvas shows: the root or the inside of an open group (nested groups give
//! a path). Pure logic, no Slint types; the breadcrumb of the canvas is `crumbs`.

use rawgraph_core::{Graph, NodeId};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Nav {
    path: Vec<NodeId>,
}

impl Nav {
    /// The open group, `None` at the root.
    pub fn level(&self) -> Option<NodeId> {
        self.path.last().copied()
    }

    pub fn depth(&self) -> usize {
        self.path.len()
    }

    /// Opens group `id`, which must be a group box of the current level. Returns whether it did.
    pub fn open(&mut self, graph: &Graph, id: NodeId) -> bool {
        let is_group = graph.node(id).is_some_and(|n| n.group().is_some());
        if !is_group || graph.parent_of(id) != self.level() {
            return false;
        }
        self.path.push(id);
        true
    }

    #[cfg(test)]
    /// Goes back to `depth` open groups (0 = root). Deeper values change nothing.
    pub fn up_to(&mut self, depth: usize) {
        self.path.truncate(depth);
    }

    /// One level up; false at the root.
    pub fn up(&mut self) -> bool {
        self.path.pop().is_some()
    }

    pub fn clear(&mut self) {
        self.path.clear();
    }

    /// Drops the part of the path that no longer exists (group deleted, ungrouped, undo).
    pub fn sync(&mut self, graph: &Graph) {
        let mut parent = None;
        let mut keep = 0;
        for id in &self.path {
            let ok = graph.node(*id).is_some_and(|n| n.group().is_some()) && graph.parent_of(*id) == parent;
            if !ok {
                break;
            }
            parent = Some(*id);
            keep += 1;
        }
        self.path.truncate(keep);
    }

    /// Breadcrumb labels: the root first, then every open group.
    pub fn crumbs(&self, graph: &Graph) -> Vec<String> {
        let mut out = vec!["Graph".to_owned()];
        out.extend(self.path.iter().map(|id| graph.node(*id).and_then(|n| n.group()).map_or_else(|| "?".to_owned(), |g| g.label.clone())));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::NodeKind;

    /// Source -> Exposure -> Contrast, with the first two grouped as "Pre".
    fn grouped() -> (Graph, NodeId, NodeId, NodeId, NodeId) {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Exposure, [200.0, 0.0]);
        let c = g.add_node(NodeKind::Contrast, [400.0, 0.0]);
        g.connect(a, b, 0).unwrap();
        g.connect(b, c, 0).unwrap();
        let grp = g.group_nodes(&[a, b], "Pre").unwrap();
        (g, a, b, c, grp)
    }

    #[test]
    fn open_goes_into_a_group_and_back_up() {
        let (g, a, _, c, grp) = grouped();
        let mut nav = Nav::default();
        assert!(!nav.open(&g, c), "an ordinary node does not open");
        assert!(!nav.open(&g, a), "a node inside a closed group is not at this level");
        assert!(nav.open(&g, grp));
        assert_eq!((nav.level(), nav.depth()), (Some(grp), 1));
        assert_eq!(nav.crumbs(&g), vec!["Graph".to_owned(), "Pre".to_owned()]);
        assert!(nav.up());
        assert_eq!(nav.level(), None);
        assert!(!nav.up());
        nav.open(&g, grp);
        nav.up_to(5);
        assert_eq!(nav.depth(), 1);
        nav.up_to(0);
        assert_eq!(nav.level(), None);
    }

    #[test]
    fn sync_drops_a_path_that_no_longer_exists() {
        let (mut g, _, _, _, grp) = grouped();
        let mut nav = Nav::default();
        nav.open(&g, grp);
        nav.sync(&g);
        assert_eq!(nav.depth(), 1, "still valid");
        g.ungroup(grp).unwrap();
        nav.sync(&g);
        assert_eq!(nav.depth(), 0);
    }
}
