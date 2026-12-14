//! Background membership of the node displayed by the viewer.
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use rawgraph_core::{CaptureInfo, Catalog, Graph, ImageId, NodeId, NodeKind};

/// The images of `ids` that a Collection node `node` passes on (its view members and node members).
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

#[derive(PartialEq, Debug)]
struct Key { graph: serde_json::Value, node: Option<NodeId>, project: String, metadata: u64, count: usize, edited: u64 }

// Keep graph wiring, ports, groups and bypass state; only these kinds use parameter/data
// values to calculate membership. HDR/Panorama grouping also depends on their settings.
fn membership_graph(graph: &Graph) -> serde_json::Value {
    let mut value = serde_json::to_value(graph).expect("graph is serializable");
    if let Some(nodes) = value.get_mut("nodes").and_then(serde_json::Value::as_object_mut) {
        for n in graph.nodes() {
            if let Some(object) = nodes.get_mut(&n.id.0.to_string()).and_then(serde_json::Value::as_object_mut) {
                object.remove("pos");
                if !matches!(n.kind, NodeKind::Source | NodeKind::MetadataSplit | NodeKind::Merge | NodeKind::HdrMerge | NodeKind::Panorama | NodeKind::Group | NodeKind::Layer) {
                    for field in ["all", "individual", "data", "individual_data", "mode"] { object.remove(field); }
                }
            }
        }
    }
    value
}

fn key(p: &rawgraph_project::Project, node: Option<NodeId>) -> Key {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    // Rating / flag / label only matter to a graph with a node that filters on them: otherwise an edit in
    // the gallery must not make the worker compute the membership again.
    let state = reads_library_state(&p.graph);
    for e in p.images() {
        e.id.0.hash(&mut hash);
        e.path.hash(&mut hash);
        e.keywords.hash(&mut hash);
        if state {
            e.library_state().hash(&mut hash);
        }
        // CaptureInfo's serialized representation covers metadata used by filters and grouping.
        serde_json::to_string(&e.capture).expect("capture is serializable").hash(&mut hash);
    }
    // `edited`: the values measured on the edited picture (Metadata Filter "Measure on: Edited", #143) arrive
    // in the background; the revision the measuring thread published (at most once a second) re-queries.
    Key { graph: membership_graph(&p.graph), node, project: p.uuid().to_owned(), metadata: hash.finish(), count: p.images().len(), edited: crate::edited_measure::published() }
}

/// True when a node of `graph` filters or splits by metadata, i.e. may read the rating / flag / colour label of
/// the capture lookup copy (`CaptureInfo::{rating, flag, color_label}`). A Group counts too: its inner nodes are
/// not listed by `Graph::nodes`.
pub fn reads_library_state(graph: &Graph) -> bool {
    graph.nodes().any(|n| matches!(n.kind, NodeKind::MetadataSplit | NodeKind::Group))
}
struct Request { generation: u64, graph: Graph, node: NodeId, ids: Vec<ImageId>, captures: HashMap<ImageId, CaptureInfo> }

/// One waiting slot between the UI thread and a worker: a newer request REPLACES one that was not
/// taken yet (and drops its data at once), so requests can never pile up while the worker is busy (#142:
/// every request clones the graph and the capture data of every image).
pub struct Mailbox<T> {
    state: Mutex<Mail<T>>,
    wake: Condvar,
}

struct Mail<T> {
    waiting: Option<T>,
    closed: bool,
    /// Requests dropped unseen because a newer one arrived.
    superseded: u64,
}

impl<T> Mailbox<T> {
    pub fn new() -> Self {
        Self { state: Mutex::new(Mail { waiting: None, closed: false, superseded: 0 }), wake: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Mail<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Leaves `item` for the worker; true when it replaced one that nobody had taken.
    pub fn post(&self, item: T) -> bool {
        let mut s = self.lock();
        let replaced = s.waiting.replace(item).is_some();
        if replaced {
            s.superseded += 1;
        }
        drop(s);
        self.wake.notify_one();
        replaced
    }

    /// Waits for the next item; `None` once the mailbox is closed.
    pub fn take(&self) -> Option<T> {
        let mut s = self.lock();
        loop {
            if let Some(item) = s.waiting.take() {
                return Some(item);
            }
            if s.closed {
                return None;
            }
            s = self.wake.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub fn close(&self) {
        self.lock().closed = true;
        self.wake.notify_all();
    }

    /// (waiting now: 0 or 1, dropped so far).
    pub fn stats(&self) -> (usize, u64) {
        let s = self.lock();
        (usize::from(s.waiting.is_some()), s.superseded)
    }
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // The old channel ended the thread when its sender went away; the mailbox is closed by hand.
        self.mail.close();
    }
}

pub struct Worker {
    mail: Arc<Mailbox<Request>>, rx: Receiver<(u64, NodeId, HashSet<ImageId>)>, generation: u64,
    key: Option<Key>, result: Option<(NodeId, HashSet<ImageId>)>,
    /// (project, edit token, image count, node) of the last `key` computation: while it is
    /// unchanged the key cannot have changed, so the graph is not serialised again.
    stamp: Option<(String, u64, usize, Option<NodeId>, u64)>,
    /// How often `key` was computed (tests).
    pub keys_computed: usize,
}
impl Worker {
    pub fn new() -> Self {
        let mail: Arc<Mailbox<Request>> = Arc::new(Mailbox::new());
        let (results, rx) = channel();
        let inbox = mail.clone();
        let _ = std::thread::Builder::new().name("slint-collection".into()).spawn(move || {
            while let Some(r) = inbox.take() {
                let members = collection_members(&r.graph, &r.ids, &r.captures, r.node);
                if results.send((r.generation, r.node, members)).is_err() { break; }
            }
        });
        Self { mail, rx, generation: 0, key: None, result: None, stamp: None, keys_computed: 0 }
    }
    /// (requests waiting for the worker, requests dropped because a newer one came): the diagnostic's view.
    pub fn queue_stats(&self) -> (usize, u64) {
        self.mail.stats()
    }
    pub fn members(&self, node: Option<NodeId>) -> Option<&HashSet<ImageId>> {
        self.result.as_ref().filter(|(n, _)| Some(*n) == node).map(|(_, m)| m)
    }
    /// `token` changes with every project edit (`App::token`); the key is only recomputed then.
    pub fn update(&mut self, project: Option<&rawgraph_project::Project>, node: Option<NodeId>, token: u64) -> bool {
        let Some(p) = project else { self.key = None; self.stamp = None; self.result = None; self.generation += 1; return false };
        let stamp = (p.uuid().to_owned(), token, p.images().len(), node, crate::edited_measure::published());
        let mut changed = false;
        if self.stamp.as_ref() != Some(&stamp) {
            self.stamp = Some(stamp);
            self.keys_computed += 1;
            let key = key(p, node);
            changed = self.request(p, node, key);
        }
        while let Ok((generation, node, members)) = self.rx.try_recv() {
            if generation == self.generation { self.result = Some((node, members)); changed = true; }
        }
        changed
    }

    fn request(&mut self, p: &rawgraph_project::Project, node: Option<NodeId>, key: Key) -> bool {
        let mut changed = false;
        if self.key.as_ref() != Some(&key) {
            if self.key.as_ref().is_none_or(|old| old.node != node || old.project != key.project) { self.result = None; changed = true; }
            self.generation += 1;
            if let Some(node) = node {
                let ids = p.images().iter().map(|e| e.id).collect();
                let captures = p.images().iter().map(|e| (e.id, e.lookup_capture())).collect();
                self.mail.post(Request { generation: self.generation, graph: p.graph.clone(), node, ids, captures });
            }
            self.key = Some(key);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_request_replaces_one_nobody_took() {
        let mail: Mailbox<Vec<u8>> = Mailbox::new();
        assert!(!mail.post(vec![1; 1000]));
        assert!(mail.post(vec![2; 1000]), "the first one is dropped, not queued behind");
        assert!(mail.post(vec![3; 1000]));
        assert_eq!(mail.stats(), (1, 2));
        assert_eq!(mail.take(), Some(vec![3; 1000]), "only the newest is ever handed over");
        assert_eq!(mail.stats(), (0, 2));
    }

    #[test]
    fn a_closed_mailbox_ends_the_worker_after_the_last_item() {
        let mail = Arc::new(Mailbox::<u32>::new());
        mail.post(7u32);
        mail.close();
        assert_eq!(mail.take(), Some(7), "what was posted before the close is still delivered");
        assert_eq!(mail.take(), None);
        let waiting = Arc::new(Mailbox::<u32>::new());
        let handle = { let w = waiting.clone(); std::thread::spawn(move || w.take()) };
        std::thread::sleep(std::time::Duration::from_millis(50));
        waiting.close();
        assert_eq!(handle.join().unwrap(), None, "a blocked take wakes up on close");
    }

    #[test]
    fn many_requests_while_the_worker_is_busy_leave_one_waiting() {
        let mut worker = Worker::new();
        let mut project = rawgraph_project::Project::new();
        let node = project.graph.children(None).first().copied();
        for token in 0..50 {
            project.graph.add_node(NodeKind::Exposure, [0.0, 0.0]);
            worker.update(Some(&project), node, token);
        }
        assert!(worker.queue_stats().0 <= 1, "never more than one request waits");
    }

    #[test]
    fn filter_output_group_and_empty_members() {
        let ids = [ImageId(1), ImageId(2)];
        let captures = HashMap::from([
            (ids[0], CaptureInfo { iso: Some(100.0), ..Default::default() }),
            (ids[1], CaptureInfo { iso: Some(800.0), ..Default::default() }),
        ]);
        let mut graph = Graph::new();
        let source = graph.add_node(NodeKind::Source, [0.0, 0.0]);
        let filter = graph.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        let output = graph.add_node(NodeKind::Output, [0.0, 0.0]);
        let empty = graph.add_node(NodeKind::Exposure, [0.0, 0.0]);
        graph.connect(source, filter, 0).unwrap();
        graph.connect_ports(filter, 0, output, 0).unwrap();
        graph.node_mut(filter).unwrap().set_data(ImageId(0), Some(rawgraph_core::NodeData::Ranges(vec![rawgraph_core::NamedRange::number("low", 0.0, 400.0)])));
        let expected = HashSet::from([ids[0]]);
        assert_eq!(collection_members(&graph, &ids, &captures, output), expected);
        assert!(collection_members(&graph, &ids, &captures, empty).is_empty());
        let group = graph.group_nodes(&[filter], "filter").unwrap();
        assert_eq!(collection_members(&graph, &ids, &captures, group), expected);
    }

    #[test]
    fn collection_key_ignores_resume_selection() {
        let mut project = rawgraph_project::Project::new();
        let original = key(&project, None);
        project.resume_image = Some(ImageId(17));
        project.resume_node = Some(NodeId(1));
        assert_eq!(key(&project, None), original);
    }

    #[test]
    fn membership_key_ignores_pixel_edits_but_not_filters() {
        let mut graph = Graph::new();
        let exposure = graph.add_node(NodeKind::Exposure, [1.0, 2.0]);
        let filter = graph.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        let original = membership_graph(&graph);
        graph.node_mut(exposure).unwrap().set_param("exposure", ImageId(0), 2.0);
        graph.node_mut(exposure).unwrap().pos = [50.0, 30.0];
        assert_eq!(membership_graph(&graph), original);
        graph.node_mut(filter).unwrap().set_param("measure", ImageId(0), 3.0);
        assert_ne!(membership_graph(&graph), original);
    }

    #[test]
    fn key_is_not_recomputed_without_edits() {
        let mut worker = Worker::new();
        let mut project = rawgraph_project::Project::new();
        let node = project.graph.children(None).first().copied();
        worker.update(Some(&project), node, 0);
        worker.update(Some(&project), node, 0);
        worker.update(Some(&project), node, 0);
        assert_eq!(worker.keys_computed, 1, "same token, node and image count: cached");
        worker.update(Some(&project), node, 1);
        assert_eq!(worker.keys_computed, 2, "an edit recomputes it");
        worker.update(Some(&project), None, 1);
        assert_eq!(worker.keys_computed, 3, "another node recomputes it");
        project.graph.add_node(NodeKind::Exposure, [0.0, 0.0]);
        worker.update(Some(&project), None, 2);
        assert_eq!(worker.keys_computed, 4);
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
