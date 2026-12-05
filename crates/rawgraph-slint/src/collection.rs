//! Background membership of the node displayed by the viewer.
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use rawgraph_core::{CaptureInfo, Catalog, Graph, ImageId, NodeId, NodeKind};

/// Mirrors `rawgraph-app/src/collection.rs` view_members and node_members.
pub fn collection_members(graph: &Graph, ids: &[ImageId], captures: &HashMap<ImageId, CaptureInfo>, node: NodeId) -> HashSet<ImageId> {
    let capture = |id| captures.get(&id).cloned();
    let catalog = Catalog { images: ids, capture: &capture, memo: None };
    let Some(n) = graph.node(node) else { return HashSet::new() };
    match n.kind {
        NodeKind::Group => graph.view_target(node).map(|(n, port)| graph.members(n, port, &catalog)).unwrap_or_default().into_iter().collect(),
        NodeKind::MetadataSplit => graph.input_edges(node, 0).flat_map(|edge| graph.members(edge.from, edge.from_port, &catalog)).collect(),
        _ => graph.members(node, 0, &catalog).into_iter().collect(),
    }
}

#[derive(PartialEq)]
struct Key { graph: Graph, node: Option<NodeId>, project: String, token: u64, count: usize }
struct Request { generation: u64, graph: Graph, node: NodeId, ids: Vec<ImageId>, captures: HashMap<ImageId, CaptureInfo> }

pub struct Worker {
    tx: Sender<Request>, rx: Receiver<(u64, NodeId, HashSet<ImageId>)>, generation: u64,
    key: Option<Key>, result: Option<(NodeId, HashSet<ImageId>)>,
}
impl Worker {
    pub fn new() -> Self {
        let (tx, requests) = channel::<Request>();
        let (results, rx) = channel();
        let _ = std::thread::Builder::new().name("slint-collection".into()).spawn(move || {
            while let Ok(mut r) = requests.recv() {
                while let Ok(newer) = requests.try_recv() { r = newer; }
                let members = collection_members(&r.graph, &r.ids, &r.captures, r.node);
                if results.send((r.generation, r.node, members)).is_err() { break; }
            }
        });
        Self { tx, rx, generation: 0, key: None, result: None }
    }
    pub fn members(&self, node: Option<NodeId>) -> Option<&HashSet<ImageId>> {
        self.result.as_ref().filter(|(n, _)| Some(*n) == node).map(|(_, m)| m)
    }
    pub fn update(&mut self, project: Option<&rawgraph_project::Project>, node: Option<NodeId>, token: u64) -> bool {
        let Some(p) = project else { self.key = None; self.result = None; self.generation += 1; return false };
        let mut graph = p.graph.clone();
        let nodes: Vec<_> = graph.nodes().map(|n| n.id).collect();
        for id in nodes { if let Some(n) = graph.node_mut(id) { n.pos = [0.0, 0.0]; } }
        let key = Key { graph, node, project: p.uuid().to_owned(), token, count: p.images().len() };
        let mut changed = false;
        if self.key.as_ref() != Some(&key) {
            if self.key.as_ref().is_none_or(|old| old.node != node || old.project != key.project) { self.result = None; changed = true; }
            self.generation += 1;
            if let Some(node) = node {
                let ids = p.images().iter().map(|e| e.id).collect();
                let captures = p.images().iter().map(|e| {
                    let mut capture = e.capture.clone();
                    capture.path = Some(e.path.to_string_lossy().into_owned());
                    capture.keywords = e.keywords.clone();
                    (e.id, capture)
                }).collect();
                let _ = self.tx.send(Request { generation: self.generation, graph: key.graph.clone(), node, ids, captures });
            }
            self.key = Some(key);
        }
        while let Ok((generation, node, members)) = self.rx.try_recv() {
            if generation == self.generation { self.result = Some((node, members)); changed = true; }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_output_group_and_empty_members() {
        let ids = [ImageId(1), ImageId(2)];
        let captures = HashMap::from([
            (ids[0], CaptureInfo { iso: Some(100.0), ..Default::default() }),
            (ids[1], CaptureInfo { iso: Some(800.0), ..Default::default() }),
        ]);
        let mut graph = Graph::new();
        let source = graph.add_node(NodeKind::Source, [0.0, 0.0]);
        let filter = graph.add_node(NodeKind::MetadataFilter, [0.0, 0.0]);
        let output = graph.add_node(NodeKind::Output, [0.0, 0.0]);
        let empty = graph.add_node(NodeKind::Exposure, [0.0, 0.0]);
        graph.connect(source, filter, 0).unwrap();
        graph.connect(filter, output, 0).unwrap();
        graph.node_mut(filter).unwrap().set_param("max", ImageId(0), 400.0);
        let expected = HashSet::from([ids[0]]);
        assert_eq!(collection_members(&graph, &ids, &captures, output), expected);
        assert!(collection_members(&graph, &ids, &captures, empty).is_empty());
        let group = graph.group_nodes(&[filter], "filter").unwrap();
        assert_eq!(collection_members(&graph, &ids, &captures, group), expected);
    }

    #[test]
    fn cached_result_is_only_visible_for_its_node() {
        let mut worker = Worker::new();
        let a = NodeId(1);
        let b = NodeId(2);
        worker.result = Some((a, HashSet::from([ImageId(1)])));
        assert!(worker.members(Some(a)).is_some());
        assert!(worker.members(Some(b)).is_none());
    }
}
