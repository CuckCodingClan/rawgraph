//! Background measuring of the content values on the EDITED picture at the input of a Metadata Filter whose
//! "Measure on" is "Edited" (#143 part D).
//!
//! The collection query is synchronous and never renders: it reads `rawgraph_core::edited_content::global()`.
//! This module fills that store. One low-priority thread takes the newest request (the project graph after the
//! user stopped editing), and for every such filter and every image of its input collection:
//!
//! 1. the fingerprint of the filter's input node for that image (`Evaluator::fingerprint`, the same identity
//!    the render cache uses) decides whether the stored value is still fresh: only stale or missing images
//!    are rendered again (so an unrelated edit, a selection change or a restart costs only the fingerprints);
//! 2. the input is rendered with the normal evaluator (CPU path) from a source decoded at
//!    [`EDITED_LONG_EDGE`] (512 px, through `mem_guard`, so the memory budget is respected), run through
//!    `content::Small::from_image` + `content::analyse` and stored.
//!
//! Rules: the thread waits while the viewer renders (`Busy`); a new request cancels the running one; a filter
//! that was deleted or switched back to "Source picture" loses its values at the end of the next run; graphs
//! with ML nodes or a Live Capture upstream are never rendered here (the images stay pending); a filter whose
//! input is only Source nodes takes the stored source values (nothing to render). AI keys are not measured on
//! the edited picture (the option is hidden for them and ignored). While values are missing the images follow
//! the filter's "Missing metadata" rule; the collection is refreshed at most once a second as values arrive
//! (`published`), and the node box shows "Measuring 120 / 805".

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rawgraph_core::content::{analyse, ContentStats, Small};
use rawgraph_core::edited_content::{self, EditedStore, EDITED_LONG_EDGE, EDITED_VERSION};
use rawgraph_core::{Graph, ImageId, LensProfile, Mode, NodeId, NodeKind};
use rawgraph_engine::{CancelToken, Evaluator, ImageProvider, Value};

use crate::collection::Mailbox;
use crate::edited_thumbs::{skip_reason, Skip};
use crate::prefetch::{wait_while_busy, Busy};
use crate::provider::Provider;
use crate::{Ctx, MainWindow};

/// The collection and the node box are refreshed at most this often while values arrive.
const PUBLISH_EVERY: Duration = Duration::from_secs(1);

// ---------------------------------------------------------------------------------------------- shared state

/// Revision of the store the collection last saw (see [`published`]).
static PUBLISHED: AtomicU64 = AtomicU64::new(0);
/// Requests posted and not finished yet.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
/// (filter, measured, total) of the filters being measured right now.
static PROGRESS: Mutex<Vec<(NodeId, usize, usize)>> = Mutex::new(Vec::new());

/// The store revision the membership key of `collection.rs` includes: it moves at most once a second while
/// values arrive, so the gallery is queried again in coalesced steps, not for every image.
pub fn published() -> u64 {
    PUBLISHED.load(Ordering::Acquire)
}

/// (measured, total) of the filter while it is being measured.
pub fn progress(node: NodeId) -> Option<(usize, usize)> {
    PROGRESS.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|p| p.0 == node).map(|p| (p.1, p.2))
}

fn set_progress(node: NodeId, done: usize, total: usize) {
    let mut p = PROGRESS.lock().unwrap_or_else(PoisonError::into_inner);
    match p.iter_mut().find(|e| e.0 == node) {
        Some(e) => (e.1, e.2) = (done, total),
        None => p.push((node, done, total)),
    }
}

fn clear_progress() {
    PROGRESS.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// What the node box shows next to "Measuring".
pub fn progress_text(done: usize, total: usize) -> String {
    format!("{done} / {total}")
}

// ---------------------------------------------------------------------------------------------- pure parts

/// One image of a filter's input and the output it is rendered from.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub image: ImageId,
    pub from: NodeId,
    pub port: usize,
}

/// The identity a measured value is stored under: the render fingerprint of the filter's input, the output
/// port it comes from and the way the values are measured.
pub fn identity(input_fingerprint: u64, port: usize) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (input_fingerprint, port, EDITED_VERSION, EDITED_LONG_EDGE).hash(&mut h);
    h.finish()
}

/// The Metadata Filters of the graph, also inside groups, that may measure on the edited picture (the option
/// is on, or the filter is Individual and decides per image).
pub fn edited_filters(graph: &Graph) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = graph.children(None);
    while let Some(id) = stack.pop() {
        let Some(n) = graph.node(id) else { continue };
        if n.group().is_some() {
            stack.extend(graph.children(Some(id)));
        } else if n.kind == NodeKind::MetadataSplit && (n.mode == Mode::Individual || edited_content::node_uses_edited(n, ImageId(0))) {
            out.push(id);
        }
    }
    out.sort();
    out
}

/// Which items still need a render: those whose stored value was not measured for the current identity.
/// `identity` is `None` for an image that cannot be measured (an upstream error, ML): it stays pending.
/// Returns (items to render with their identity, items already fresh, items that cannot be measured).
pub fn plan(node: NodeId, items: &[Item], identity: &dyn Fn(&Item) -> Option<u64>, store: &EditedStore) -> (Vec<(Item, u64)>, usize, usize) {
    let (mut todo, mut fresh, mut unmeasurable) = (Vec::new(), 0, 0);
    for it in items {
        match identity(it) {
            None => unmeasurable += 1,
            Some(id) if store.is_fresh(node, it.image, id) => fresh += 1,
            Some(id) => todo.push((it.clone(), id)),
        }
    }
    (todo, fresh, unmeasurable)
}

/// Measures every item of `todo` and stores the result; `report(done, total)` after each image (`done`
/// starts at `fresh`). Stops at once when `cancelled` says so (nothing is stored for the image in flight).
/// An image that cannot be measured keeps its old value (or stays pending) and still counts as done.
/// True when it ran to the end.
pub fn run_filter(
    node: NodeId,
    todo: &[(Item, u64)],
    fresh: usize,
    measure: &mut dyn FnMut(&Item) -> Option<ContentStats>,
    store: &EditedStore,
    cancelled: &dyn Fn() -> bool,
    report: &mut dyn FnMut(usize, usize),
) -> bool {
    let total = fresh + todo.len();
    report(fresh, total);
    for (n, (item, id)) in todo.iter().enumerate() {
        if cancelled() {
            return false;
        }
        let stats = measure(item);
        if cancelled() {
            return false;
        }
        if let Some(stats) = stats {
            store.put(node, item.image, *id, stats);
        }
        report(fresh + n + 1, total);
    }
    true
}

/// The images of a filter input in wire order, each with the first output that carries it.
pub fn items_of(edges: &[(NodeId, usize, Vec<ImageId>)]) -> Vec<Item> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (from, port, images) in edges {
        for &image in images {
            if seen.insert(image) {
                out.push(Item { image, from: *from, port: *port });
            }
        }
    }
    out
}

/// The state of the project a request is made for.
#[derive(Clone, Debug, PartialEq)]
pub struct Stamp {
    pub project: String,
    pub token: u64,
    pub images: usize,
}

/// What [`Scheduler::step`] decided.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Idle,
    /// Post a request; `new_project`: the stored values belong to another project and are dropped first.
    Post { new_project: bool },
}

/// Posts a request once the project has been quiet (no gesture, nothing changed) for `quiet`.
#[derive(Default)]
pub struct Scheduler {
    seen: Option<Stamp>,
    since: Option<Instant>,
    posted: Option<Stamp>,
}

impl Scheduler {
    pub fn step(&mut self, now: Instant, stamp: &Stamp, gesture: bool, quiet: Duration) -> Step {
        if self.seen.as_ref() != Some(stamp) || gesture {
            self.seen = Some(stamp.clone());
            self.since = Some(now);
        }
        if gesture || self.posted.as_ref() == Some(stamp) || self.since.is_some_and(|s| now.duration_since(s) < quiet) {
            return Step::Idle;
        }
        let new_project = self.posted.as_ref().is_none_or(|p| p.project != stamp.project);
        self.posted = Some(stamp.clone());
        Step::Post { new_project }
    }
}

/// Coalesces the store revision the collection sees: while a run is active it moves once per second at most,
/// when the run ends at once.
#[derive(Default)]
pub struct Publisher {
    last: Option<Instant>,
    published: u64,
}

impl Publisher {
    /// The revision to publish now, if any.
    pub fn step(&mut self, now: Instant, store_revision: u64, running: bool) -> Option<u64> {
        if store_revision == self.published {
            return None;
        }
        if running && self.last.is_some_and(|t| now.duration_since(t) < PUBLISH_EVERY) {
            return None;
        }
        self.published = store_revision;
        self.last = Some(now);
        Some(store_revision)
    }
}

// ---------------------------------------------------------------------------------------------- the provider

/// The project provider with sources decoded at [`EDITED_LONG_EDGE`]; everything else (membership, metadata,
/// live frames) is answered by the real provider. Decodes go through `mem_guard` and bypass the viewer cache.
struct MeasureProvider(Arc<Provider>);

impl ImageProvider for MeasureProvider {
    fn image(&self, id: ImageId) -> Result<Arc<rawgraph_core::ImageBuf>, String> {
        if self.0.revision(id) & (1 << 63) != 0 {
            return self.0.image(id);
        }
        let (path, generation) = self.0.path_and_generation(id).ok_or_else(|| format!("image {} is not part of the project", id.0))?;
        let loaded = crate::mem_guard::load(&path, Some(EDITED_LONG_EDGE)).map_err(|e| e.to_string())?;
        self.0.note_full_size(id, generation, loaded.full_size);
        self.0.note_decoded_size(id, generation, EDITED_LONG_EDGE, (loaded.image.width(), loaded.image.height()));
        Ok(Arc::new(loaded.image))
    }
    fn revision(&self, id: ImageId) -> u64 {
        self.0.revision(id)
    }
    fn capture(&self, id: ImageId) -> Option<rawgraph_core::CaptureInfo> {
        self.0.capture(id)
    }
    fn images(&self) -> Vec<ImageId> {
        self.0.images()
    }
    fn full_size(&self, id: ImageId) -> Option<(u32, u32)> {
        self.0.full_size(id)
    }
    fn lens_profile(&self, id: ImageId) -> Option<LensProfile> {
        self.0.lens_profile(id)
    }
    fn proxy_size(&self, id: ImageId) -> Option<(u32, u32)> {
        if self.0.revision(id) & (1 << 63) != 0 {
            return ImageProvider::proxy_size(&*self.0, id);
        }
        self.0.decoded_size(id, EDITED_LONG_EDGE)
    }
}

// ---------------------------------------------------------------------------------------------- the thread

struct Request {
    graph: Graph,
    cancel: CancelToken,
}

/// Counts a request (added by `Job::post`) as finished when dropped.
struct Active;
impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

fn run(req: &Request, provider: &Arc<Provider>, busy: &Busy) {
    let store = edited_content::global();
    let graph = &req.graph;
    let source = MeasureProvider(provider.clone());
    let cancelled = || req.cancel.is_cancelled();
    let mut wanted: HashSet<(NodeId, ImageId)> = HashSet::new();
    let mut skips: HashMap<NodeId, Option<Skip>> = HashMap::new();
    let members = Evaluator::new();
    for f in edited_filters(graph) {
        let Some(node) = graph.node(f) else { continue };
        let edges: Vec<(NodeId, usize, Vec<ImageId>)> =
            graph.input_edges(f, 0).map(|e| (e.from, e.from_port, members.members(graph, e.from, e.from_port, &source))).collect();
        let items: Vec<Item> = items_of(&edges).into_iter().filter(|it| edited_content::node_uses_edited(node, it.image)).collect();
        wanted.extend(items.iter().map(|it| (f, it.image)));
        for it in &items {
            skips.entry(it.from).or_insert_with(|| skip_reason(graph, it.from));
        }
        let skips = &skips;
        let identity_of = |it: &Item| -> Option<u64> {
            if cancelled() || matches!(skips.get(&it.from), Some(Some(Skip::Ml | Skip::LiveCapture))) {
                return None;
            }
            let fp = Evaluator::new().fingerprint(graph, it.from, it.image, &source).ok()?;
            Some(identity(fp, it.port))
        };
        let (todo, fresh, _unmeasurable) = plan(f, &items, &identity_of, store);
        let mut measure = |it: &Item| -> Option<ContentStats> {
            wait_while_busy(busy, cancelled);
            if cancelled() {
                return None;
            }
            // Only Sources upstream: the edited picture is the source picture, its stored values are the answer.
            if matches!(skips.get(&it.from), Some(Some(Skip::Plain))) {
                if let Some(stats) = source.capture(it.image).and_then(|c| c.content()) {
                    return Some(stats);
                }
            }
            let Value::Images(img) = Evaluator::new().eval_output(graph, it.from, it.port, it.image, &source, &req.cancel).ok()?;
            Some(analyse(&Small::from_image(&img)))
        };
        if !run_filter(f, &todo, fresh, &mut measure, store, &cancelled, &mut |done, total| set_progress(f, done, total)) {
            clear_progress();
            return;
        }
    }
    clear_progress();
    if !cancelled() {
        // Filters that are gone or measure on the source picture again, and images that left the input.
        store.retain(|n, i| wanted.contains(&(n, i)));
    }
}

/// The job: UI-thread handle of the measuring thread.
pub struct Job {
    mail: Arc<Mailbox<Request>>,
    cancel: Option<CancelToken>,
    scheduler: Scheduler,
    publisher: Publisher,
    /// The graph of the last request: an edit that did not change it (a selection) posts nothing.
    graph: Option<Graph>,
    /// When the node boxes were last redrawn for the progress.
    shown: Option<Shown>,
}

/// When the progress was last drawn and what it was: (filter node, measured, total) per filter.
type Shown = (Instant, Vec<(NodeId, usize, usize)>);

impl Job {
    fn new(provider: Arc<Provider>, busy: Busy) -> Self {
        let mail: Arc<Mailbox<Request>> = Arc::new(Mailbox::new());
        let inbox = mail.clone();
        let _ = std::thread::Builder::new().name("rawgraph-edited-measure".into()).spawn(move || {
            crate::idle_preview::lower_priority();
            while let Some(req) = inbox.take() {
                let _active = Active;
                run(&req, &provider, &busy);
            }
        });
        Self { mail, cancel: None, scheduler: Scheduler::default(), publisher: Publisher::default(), graph: None, shown: None }
    }

    fn cancel_running(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.cancel();
        }
    }

    fn post(&mut self, graph: &Graph) {
        self.cancel_running();
        let cancel = CancelToken::new();
        self.cancel = Some(cancel.clone());
        self.graph = Some(graph.clone());
        // Counted from now, not when the thread takes it, so the collection sees "running" without a gap.
        ACTIVE.fetch_add(1, Ordering::AcqRel);
        if self.mail.post(Request { graph: graph.clone(), cancel }) {
            // A request nobody had taken was replaced: its count goes with it.
            ACTIVE.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

thread_local! {
    static JOB: RefCell<Option<Job>> = const { RefCell::new(None) };
}

/// Called from the 250 ms UI timer: plans the measuring when the project has settled, publishes the store
/// revision to the collection and redraws the node boxes while a run reports progress (all coalesced to 1 s).
/// Never renders.
pub fn tick(ui: &MainWindow, c: &mut Ctx) {
    let now = Instant::now();
    let redraw = JOB.with(|slot| {
        let mut slot = slot.borrow_mut();
        let job = slot.get_or_insert_with(|| {
            let flag = c.edited.busy.clone();
            Job::new(c.provider.clone(), Arc::new(move || flag.load(Ordering::Relaxed)))
        });
        let Some(p) = c.app.project.as_ref() else {
            job.cancel_running();
            job.scheduler = Scheduler::default();
            job.graph = None;
            return false;
        };
        let stamp = Stamp { project: p.uuid().to_owned(), token: c.app.token, images: p.images().len() };
        if let Step::Post { new_project } = job.scheduler.step(now, &stamp, c.app.gesture, crate::THUMB_QUIET) {
            if new_project {
                job.cancel_running();
                job.graph = None;
                edited_content::global().clear();
            }
            if job.graph.as_ref() != Some(&p.graph) {
                job.post(&p.graph);
            }
        }
        let running = ACTIVE.load(Ordering::Acquire) > 0;
        if let Some(rev) = job.publisher.step(now, edited_content::global().revision(), running) {
            PUBLISHED.store(rev, Ordering::Release);
        }
        let current = PROGRESS.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let changed = job.shown.as_ref().map_or(!current.is_empty(), |(_, last)| *last != current);
        let due = job.shown.as_ref().is_none_or(|(at, _)| now.duration_since(*at) >= PUBLISH_EVERY);
        if changed && due {
            job.shown = Some((now, current));
            true
        } else {
            false
        }
    });
    if redraw {
        crate::graph_glue::refresh_graph(ui, c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const F: NodeId = NodeId(5);

    fn item(image: u64) -> Item {
        Item { image: ImageId(image), from: NodeId(1), port: 0 }
    }

    fn stats(v: f32) -> ContentStats {
        ContentStats { brightness: v, ..Default::default() }
    }

    #[test]
    fn identity_follows_fingerprint_port_and_version() {
        assert_eq!(identity(1, 0), identity(1, 0));
        assert_ne!(identity(1, 0), identity(2, 0), "an edit upstream");
        assert_ne!(identity(1, 0), identity(1, 3), "another output of the input node");
    }

    #[test]
    fn items_are_in_wire_order_without_repeats() {
        let edges = vec![(NodeId(1), 0, vec![ImageId(1), ImageId(2)]), (NodeId(2), 4, vec![ImageId(2), ImageId(3)])];
        let items = items_of(&edges);
        assert_eq!(items.iter().map(|i| i.image.0).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!((items[1].from, items[1].port), (NodeId(1), 0), "the first wire that carries an image wins");
        assert_eq!((items[2].from, items[2].port), (NodeId(2), 4));
    }

    #[test]
    fn plan_renders_only_what_is_not_fresh_and_skips_what_cannot_be_measured() {
        let store = EditedStore::new();
        store.put(F, ImageId(1), 100, stats(10.0));
        store.put(F, ImageId(2), 100, stats(20.0));
        let items = [item(1), item(2), item(3), item(4)];
        // Image 2 was edited upstream (new identity), 3 has none yet, 4 cannot be measured.
        let identity = |it: &Item| match it.image.0 {
            1 => Some(100),
            2 => Some(101),
            3 => Some(100),
            _ => None,
        };
        let (todo, fresh, unmeasurable) = plan(F, &items, &identity, &store);
        assert_eq!(todo.iter().map(|(i, id)| (i.image.0, *id)).collect::<Vec<_>>(), [(2, 101), (3, 100)]);
        assert_eq!((fresh, unmeasurable), (1, 1));
        // Nothing upstream changed: nothing to do at all (a restart is cheap).
        store.put(F, ImageId(2), 101, stats(20.0));
        store.put(F, ImageId(3), 100, stats(30.0));
        let (todo, fresh, _) = plan(F, &items[..3], &identity, &store);
        assert!(todo.is_empty());
        assert_eq!(fresh, 3);
    }

    #[test]
    fn run_filter_stores_values_and_reports_progress() {
        let store = EditedStore::new();
        let todo = vec![(item(1), 7), (item(2), 7), (item(3), 7)];
        let mut seen = Vec::new();
        let done = run_filter(F, &todo, 2, &mut |it| Some(stats(it.image.0 as f32 * 10.0)), &store, &|| false, &mut |d, t| seen.push((d, t)));
        assert!(done);
        assert_eq!(seen, [(2, 5), (3, 5), (4, 5), (5, 5)], "the images that were fresh already count");
        assert_eq!(store.value(F, ImageId(2), rawgraph_core::Measure::Brightness), Some(20.0));
        assert!(store.is_fresh(F, ImageId(3), 7));
    }

    #[test]
    fn run_filter_stops_when_cancelled_and_stores_nothing_for_the_image_in_flight() {
        let store = EditedStore::new();
        let todo = vec![(item(1), 7), (item(2), 7), (item(3), 7)];
        let measured = Cell::new(0);
        let cancelled = || measured.get() >= 2;
        let done = run_filter(
            F,
            &todo,
            0,
            &mut |_| {
                measured.set(measured.get() + 1);
                Some(stats(1.0))
            },
            &store,
            &cancelled,
            &mut |_, _| {},
        );
        assert!(!done);
        assert_eq!(store.len(), 1, "the second image finished after the cancel: dropped");
        assert!(store.is_fresh(F, ImageId(1), 7));
    }

    #[test]
    fn an_image_that_cannot_be_rendered_stays_pending_but_does_not_stall_the_progress() {
        let store = EditedStore::new();
        let todo = vec![(item(1), 7), (item(2), 7)];
        let mut last = (0, 0);
        run_filter(F, &todo, 0, &mut |it| (it.image.0 == 2).then(|| stats(5.0)), &store, &|| false, &mut |d, t| last = (d, t));
        assert_eq!(last, (2, 2));
        assert_eq!(store.value(F, ImageId(1), rawgraph_core::Measure::Brightness), None);
        assert_eq!(store.value(F, ImageId(2), rawgraph_core::Measure::Brightness), Some(5.0));
    }

    fn stamp(token: u64) -> Stamp {
        Stamp { project: "p".into(), token, images: 3 }
    }

    #[test]
    fn the_scheduler_waits_for_quiet_and_posts_once_per_state() {
        let quiet = Duration::from_millis(400);
        let t0 = Instant::now();
        let mut s = Scheduler::default();
        assert_eq!(s.step(t0, &stamp(1), false, quiet), Step::Idle, "just changed");
        assert_eq!(s.step(t0 + Duration::from_millis(500), &stamp(1), false, quiet), Step::Post { new_project: true });
        assert_eq!(s.step(t0 + Duration::from_millis(900), &stamp(1), false, quiet), Step::Idle, "the same state is not posted twice");
        // An edit, then quiet: posted again, same project.
        assert_eq!(s.step(t0 + Duration::from_secs(2), &stamp(2), false, quiet), Step::Idle);
        assert_eq!(s.step(t0 + Duration::from_secs(3), &stamp(2), false, quiet), Step::Post { new_project: false });
        // A drag in progress never posts.
        assert_eq!(s.step(t0 + Duration::from_secs(4), &stamp(3), true, quiet), Step::Idle);
        assert_eq!(s.step(t0 + Duration::from_secs(5), &stamp(3), true, quiet), Step::Idle);
        assert_eq!(s.step(t0 + Duration::from_millis(5100), &stamp(3), false, quiet), Step::Idle, "quiet time counts from the release");
        assert_eq!(s.step(t0 + Duration::from_secs(7), &stamp(3), false, quiet), Step::Post { new_project: false });
        // Another project.
        let other = Stamp { project: "q".into(), token: 0, images: 3 };
        assert_eq!(s.step(t0 + Duration::from_secs(8), &other, false, quiet), Step::Idle);
        assert_eq!(s.step(t0 + Duration::from_secs(9), &other, false, quiet), Step::Post { new_project: true });
    }

    #[test]
    fn the_publisher_coalesces_to_one_second_while_running_and_flushes_at_the_end() {
        let t0 = Instant::now();
        let mut p = Publisher::default();
        assert_eq!(p.step(t0, 0, true), None, "nothing changed");
        assert_eq!(p.step(t0, 1, true), Some(1), "the first change is published at once");
        assert_eq!(p.step(t0 + Duration::from_millis(300), 5, true), None, "within the second");
        assert_eq!(p.step(t0 + Duration::from_millis(900), 9, true), None);
        assert_eq!(p.step(t0 + Duration::from_millis(1100), 9, true), Some(9));
        assert_eq!(p.step(t0 + Duration::from_millis(1200), 12, true), None);
        assert_eq!(p.step(t0 + Duration::from_millis(1250), 12, false), Some(12), "the run ended: the rest at once");
        assert_eq!(p.step(t0 + Duration::from_secs(5), 12, false), None);
    }

    #[test]
    fn filters_are_found_inside_groups_and_only_when_they_may_measure_on_the_edited_picture() {
        use rawgraph_core::Measure;
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0; 2]);
        let plain = g.add_node(NodeKind::MetadataSplit, [0.0; 2]);
        let edited = g.add_node(NodeKind::MetadataSplit, [0.0; 2]);
        let ai = g.add_node(NodeKind::MetadataSplit, [0.0; 2]);
        g.connect(src, plain, 0).unwrap();
        g.connect(src, edited, 0).unwrap();
        g.connect(src, ai, 0).unwrap();
        for (id, key, on) in [(plain, Measure::Brightness, 0.0), (edited, Measure::Brightness, 1.0), (ai, Measure::Persons, 1.0)] {
            let n = g.node_mut(id).unwrap();
            n.set_param("measure", ImageId(0), key as usize as f32);
            n.set_param("measure_on", ImageId(0), on);
        }
        assert_eq!(edited_filters(&g), [edited], "AI keys and the source picture are not measured here");
        let group = g.group_nodes(&[edited], "inner").unwrap();
        assert!(g.node(group).is_some());
        assert_eq!(edited_filters(&g), [edited], "found inside the group too");
    }

    #[test]
    fn progress_is_kept_per_filter_and_cleared() {
        set_progress(NodeId(901), 120, 805);
        assert_eq!(progress(NodeId(901)), Some((120, 805)));
        assert_eq!(progress(NodeId(902)), None);
        assert_eq!(progress_text(120, 805), "120 / 805");
        set_progress(NodeId(901), 121, 805);
        assert_eq!(progress(NodeId(901)), Some((121, 805)));
        clear_progress();
        assert_eq!(progress(NodeId(901)), None);
    }
}
