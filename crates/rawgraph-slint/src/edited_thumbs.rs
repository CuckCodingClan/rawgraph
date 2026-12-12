//! Background generation of EDITED gallery thumbnails (GitHub #87). The camera preview stays the
//! instant placeholder; this service renders every gallery row through the graph up to the viewed
//! node at thumbnail size, visible rows first, on low-priority workers, and keeps each result in its
//! own `ThumbCache` (`cache/thumbs/edited`, budget: Settings > Editable thumbnail cache, 0 = memory
//! only) under a key made from a signature of the graph (so reopening a project shows the edited
//! tiles at once). The cache holds the finished tile, not the linear base.
//!
//! Rules: nothing here touches the UI (results go out through `Deliver`; the glue in
//! `gallery_glue.rs` hops them to the UI thread and re-checks the project and plan generation);
//! graphs with ML nodes (Depth / Normal Map) or a Live Capture are never rendered speculatively;
//! workers wait while the viewer renders (`busy`); `submit`/`cancel` bump a generation counter that
//! stops running work at the next image.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;

use rawgraph_core::{Graph, ImageId, NodeId, NodeKind};
use rawgraph_project::ThumbCache;

use crate::thumbs::{self, Rgba};

/// Bump when the way an edited tile is rendered or stored changes.
const EDITED_VERSION: u32 = 1;
/// Cache keys of edited tiles have the top bit set; camera previews (`thumbs::CACHE_KEY`) and the
/// entries of the former egui frontend never do, so the two kinds of entry cannot meet.
const EDITED_FLAG: u32 = 1 << 31;
/// Images one worker takes at a time (one evaluator and query memo for the batch).
const BATCH: usize = 8;
/// How often a worker looks at the viewer's busy flag while it waits.
const BUSY_POLL: Duration = Duration::from_millis(40);
/// A viewer that stays busy this long (Live Capture frames, a very slow render) no longer holds the tiles back.
const BUSY_LIMIT: Duration = Duration::from_secs(20);
/// Cache entry written last per image id: `(content hash, size slot)`.
type LastKeys = Mutex<HashMap<u64, (String, u32)>>;

/// The disk cache of the edited tiles (Settings > Editable thumbnail cache); `None` until the
/// settings opened it. A budget of 0 keeps it empty: tiles then live only in the gallery's memory.
static DISK: RwLock<Option<Arc<ThumbCache>>> = RwLock::new(None);

/// Opens the edited-tile cache in `dir` or changes its budget (`bytes`, 0 = memory only: every
/// stored tile is removed and nothing new is written). Reads the disk: call it off the UI thread.
pub fn set_disk_budget(dir: &std::path::Path, bytes: u64) {
    let mut disk = DISK.write().unwrap_or_else(PoisonError::into_inner);
    match disk.as_ref() {
        Some(cache) => cache.set_budget(bytes),
        None => match ThumbCache::new(dir, bytes) {
            Ok(cache) => *disk = Some(Arc::new(cache)),
            Err(e) => eprintln!("edited thumbnail cache: {e}"),
        },
    }
}

fn disk_cache() -> Option<Arc<ThumbCache>> {
    DISK.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Why a graph is not rendered in the background.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// A Depth or Normal Map node upstream: ML inference never runs speculatively.
    Ml,
    /// A Live Capture upstream: its picture is a generated frame, not a file.
    LiveCapture,
    /// Nothing but Source nodes: the edited picture is the camera picture.
    Plain,
}

/// FNV-1a: a hash that is stable across runs and compiler versions (the signature is stored on disk).
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}

/// `node` and everything that feeds it (through edges and group members), sorted.
fn upstream(graph: &Graph, node: NodeId) -> Vec<NodeId> {
    let mut seen = HashSet::new();
    let mut stack = vec![node];
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(n) = graph.node(id) else { continue };
        stack.extend(graph.edges().iter().filter(|e| e.to == id).map(|e| e.from));
        if let Some(g) = n.group() {
            stack.extend(g.members.iter().copied());
        }
    }
    let mut ids: Vec<NodeId> = seen.into_iter().collect();
    ids.sort();
    ids
}

/// Whether the graph up to `node` must not be rendered in the background.
pub fn skip_reason(graph: &Graph, node: NodeId) -> Option<Skip> {
    let mut live = false;
    let mut plain = true;
    for id in upstream(graph, node) {
        let Some(n) = graph.node(id) else { continue };
        match n.kind {
            NodeKind::DepthMap | NodeKind::NormalMap | NodeKind::AiMask => return Some(Skip::Ml),
            NodeKind::LiveCapture => live = true,
            _ => {}
        }
        plain &= n.kind.is_source();
    }
    if live {
        Some(Skip::LiveCapture)
    } else {
        plain.then_some(Skip::Plain)
    }
}

/// Signature of the edited tile of `image`: the parameters (as this image sees them, so an
/// Individual edit of another image does not change it), node data, bypass state, edges and ids of
/// every node up to `node`, the viewed node, the image (id and content hash) and, with a LUT node
/// upstream, the LUT generation. Position, labels and nodes that do not feed `node` do not count.
/// `None` when `node` is not in the graph.
pub fn signature(graph: &Graph, node: NodeId, image: ImageId, content_hash: &str, lut_gen: u64) -> Option<u64> {
    graph.node(node)?;
    let ids = upstream(graph, node);
    let mut h = Fnv::new();
    EDITED_VERSION.hash(&mut h);
    thumbs::CACHE_KEY.hash(&mut h);
    node.0.hash(&mut h);
    image.0.hash(&mut h);
    content_hash.hash(&mut h);
    let mut lut = false;
    for &id in &ids {
        let n = graph.node(id)?;
        id.0.hash(&mut h);
        format!("{:?}", n.kind).hash(&mut h);
        n.is_bypassed().hash(&mut h);
        for spec in n.param_specs() {
            spec.name.hash(&mut h);
            n.param(spec.name, image).to_bits().hash(&mut h);
        }
        serde_json::to_string(&n.data(image)).unwrap_or_default().hash(&mut h);
        if let Some(t) = n.timelapse() {
            t.exposure_offset(image).to_bits().hash(&mut h);
        }
        lut |= n.kind == NodeKind::Lut;
    }
    if lut {
        lut_gen.hash(&mut h);
    }
    let mut edges: Vec<(u64, usize, u64, usize)> = graph
        .edges()
        .iter()
        .filter(|e| ids.binary_search(&e.to).is_ok())
        .map(|e| (e.from.0, e.from_port, e.to.0, e.to_port))
        .collect();
    edges.sort_unstable();
    edges.hash(&mut h);
    Some(h.finish())
}

/// The `ThumbCache` size slot of an edited tile with signature `sig` (the slot is 32 bits, the top
/// one marks "edited").
pub fn cache_key(sig: u64) -> u32 {
    EDITED_FLAG | (((sig ^ (sig >> 32)) as u32) & !EDITED_FLAG)
}

/// One gallery row to render.
#[derive(Clone, Debug)]
pub struct EditedJob {
    /// Row of the gallery model.
    pub index: usize,
    pub id: ImageId,
    /// Content hash of the file (cache key); empty = not cacheable.
    pub hash: String,
}

/// 0 for a visible row, else the number of rows to the visible range.
fn distance(visible: &Range<usize>, index: usize) -> usize {
    if index < visible.start {
        visible.start - index
    } else if index >= visible.end {
        index + 1 - visible.end
    } else {
        0
    }
}

/// Waiting rows; the ones closest to the visible rows come first (ties: lower row first).
#[derive(Default)]
pub struct EditedQueue {
    pending: Vec<EditedJob>,
    visible: Range<usize>,
}

impl EditedQueue {
    pub fn replace(&mut self, jobs: Vec<EditedJob>) {
        self.pending = jobs;
    }

    pub fn set_visible(&mut self, visible: Range<usize>) {
        self.visible = visible;
    }

    pub fn pop_batch(&mut self, n: usize) -> Vec<EditedJob> {
        let visible = self.visible.clone();
        let mut out = Vec::new();
        for _ in 0..n {
            let best = (0..self.pending.len()).min_by_key(|&i| (distance(&visible, self.pending[i].index), self.pending[i].index));
            let Some(best) = best else { break };
            out.push(self.pending.swap_remove(best));
        }
        out
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.pending.len()
    }
}

/// A finished edited tile.
pub struct Delivery {
    /// Row of the gallery at planning time (a hint: the UI checks the id).
    pub index: usize,
    pub id: ImageId,
    pub sig: u64,
    /// `Request::project` the tile was made for.
    pub project: u64,
    /// Plan generation the tile was made for (`Service` counter at that time).
    pub generation: u64,
    pub rgba: Rgba,
}

pub type Deliver = Arc<dyn Fn(Delivery) + Send + Sync>;
/// Renders `images` through the graph up to the node and emits each result (same contract as
/// `thumbs::render_graph_thumbs`, which is the real implementation).
pub type RenderFn = Arc<dyn Fn(&Graph, NodeId, &[ImageId], &dyn Fn() -> bool, &mut dyn FnMut(ImageId, Result<Rgba, String>)) + Send + Sync>;

/// What to render.
pub struct Request {
    pub graph: Arc<Graph>,
    pub node: NodeId,
    pub jobs: Vec<EditedJob>,
    /// Signature of the edited tile each image shows right now (`thumbs::edited_signatures`).
    pub shown: HashMap<u64, u64>,
    /// `main::Ctx::project_gen` at planning time.
    pub project: u64,
    pub lut: u64,
}

struct Plan {
    generation: u64,
    graph: Arc<Graph>,
    node: NodeId,
    queue: EditedQueue,
    /// Images taken by a worker in this plan (never queued twice, failures are not retried).
    done: HashSet<u64>,
    shown: Arc<HashMap<u64, u64>>,
    project: u64,
    lut: u64,
}

struct State {
    plan: Option<Plan>,
    visible: Range<usize>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    generation: Arc<AtomicU64>,
    shutdown: AtomicBool,
}

fn lock(s: &Shared) -> MutexGuard<'_, State> {
    s.state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a worker thread needs.
#[derive(Clone)]
struct Env {
    shared: Arc<Shared>,
    cache: Option<Arc<ThumbCache>>,
    render: RenderFn,
    busy: Arc<AtomicBool>,
    deliver: Deliver,
    /// Cache slot last written per image id (replaced, so edits do not pile up files).
    last: Arc<LastKeys>,
}

struct Work {
    batch: Vec<EditedJob>,
    generation: u64,
    graph: Arc<Graph>,
    node: NodeId,
    shown: Arc<HashMap<u64, u64>>,
    project: u64,
    lut: u64,
}

pub struct Service {
    shared: Arc<Shared>,
}

impl Service {
    /// `generation` is shared with the UI delivery check; it moves on every `submit` and `cancel`.
    pub fn new(workers: usize, generation: Arc<AtomicU64>, cache: Option<Arc<ThumbCache>>, render: RenderFn, busy: Arc<AtomicBool>, deliver: Deliver) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { plan: None, visible: 0..0 }),
            wake: Condvar::new(),
            generation,
            shutdown: AtomicBool::new(false),
        });
        let env = Env { shared: shared.clone(), cache, render, busy, deliver, last: Arc::new(Mutex::new(HashMap::new())) };
        for n in 0..workers.max(1) {
            let env = env.clone();
            let _ = std::thread::Builder::new().name(format!("rawgraph-edited-thumb-{n}")).spawn(move || {
                lower_priority();
                worker(&env);
            });
        }
        Self { shared }
    }

    /// The real service: `thumbs::render_graph_thumbs` on the project provider. The tiles go to the
    /// edited-tile cache of [`set_disk_budget`], not to `_shared` (the camera-preview cache): their
    /// budget is a setting of its own.
    pub fn real(generation: Arc<AtomicU64>, _shared: Option<Arc<ThumbCache>>, provider: Arc<crate::provider::Provider>, busy: Arc<AtomicBool>, deliver: Deliver) -> Self {
        let render: RenderFn = Arc::new(move |graph, node, ids, cancelled, emit| {
            thumbs::render_graph_thumbs(graph, node, ids, provider.clone(), cancelled, emit);
        });
        Self::new(thumbs::worker_count(), generation, None, render, busy, deliver)
    }

    /// Replaces the plan (running work stops at the next image). `Err` when the graph is not
    /// rendered in the background: the old plan is dropped and nothing is queued.
    pub fn submit(&self, req: Request) -> Result<u64, Skip> {
        let mut s = lock(&self.shared);
        let generation = self.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(skip) = skip_reason(&req.graph, req.node) {
            s.plan = None;
            return Err(skip);
        }
        let mut queue = EditedQueue::default();
        queue.set_visible(s.visible.clone());
        queue.replace(req.jobs);
        s.plan = Some(Plan { generation, graph: req.graph, node: req.node, queue, done: HashSet::new(), shown: Arc::new(req.shown), project: req.project, lut: req.lut });
        self.shared.wake.notify_all();
        Ok(generation)
    }

    /// The rows changed but the graph did not: queue the rows not taken yet, keep running work.
    pub fn update_rows(&self, jobs: Vec<EditedJob>, shown: HashMap<u64, u64>) {
        let mut s = lock(&self.shared);
        if let Some(plan) = s.plan.as_mut() {
            let fresh: Vec<EditedJob> = jobs.into_iter().filter(|j| !plan.done.contains(&j.id.0)).collect();
            plan.queue.replace(fresh);
            plan.shown = Arc::new(shown);
            self.shared.wake.notify_all();
        }
    }

    /// Forgets the plan and stops running work (edit in progress, project switch).
    pub fn cancel(&self) {
        let mut s = lock(&self.shared);
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        s.plan = None;
    }

    /// The rows on screen changed: waiting rows are re-prioritised.
    pub fn set_visible(&self, visible: Range<usize>) {
        let mut s = lock(&self.shared);
        s.visible = visible.clone();
        if let Some(plan) = s.plan.as_mut() {
            plan.queue.set_visible(visible);
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
    }
}

fn worker(env: &Env) {
    let shared = &*env.shared;
    loop {
        let work = {
            let mut s = lock(shared);
            loop {
                if shared.shutdown.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(plan) = s.plan.as_mut() {
                    let batch = plan.queue.pop_batch(BATCH);
                    if !batch.is_empty() {
                        for j in &batch {
                            plan.done.insert(j.id.0);
                        }
                        break Work { batch, generation: plan.generation, graph: plan.graph.clone(), node: plan.node, shown: plan.shown.clone(), project: plan.project, lut: plan.lut };
                    }
                }
                s = shared.wake.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
        };
        run(env, &work);
    }
}

/// Failed renders reported on the console (an image outside the node's collection is normal).
static FAILURES: AtomicU64 = AtomicU64::new(0);

fn cached(cache: Option<&ThumbCache>, hash: &str, sig: u64) -> Option<Rgba> {
    let cache = cache.filter(|_| !hash.is_empty())?;
    cache.get(hash, cache_key(sig)).as_deref().and_then(thumbs::decode_jpeg)
}

fn store(cache: Option<&ThumbCache>, job: &EditedJob, sig: u64, tile: &Rgba, last: &LastKeys) {
    let Some(cache) = cache.filter(|_| !job.hash.is_empty()) else { return };
    let key = cache_key(sig);
    let Some(bytes) = thumbs::encode_jpeg(tile.0, tile.1, &tile.2) else { return };
    // A full disk or a locked file only means the next start renders again.
    if cache.put(&job.hash, key, &bytes).is_err() {
        return;
    }
    let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((old_hash, old_key)) = last.insert(job.id.0, (job.hash.clone(), key)) {
        if old_hash != job.hash || old_key != key {
            cache.remove(&old_hash, Some(old_key));
        }
    }
}

fn run(env: &Env, w: &Work) {
    let cancelled = || env.shared.generation.load(Ordering::SeqCst) != w.generation || env.shared.shutdown.load(Ordering::SeqCst);
    // A cache given to the service (tests) wins; else the edited-tile cache once the settings opened it.
    let disk = env.cache.clone().or_else(disk_cache);
    let cache = disk.as_deref();
    let mut misses: Vec<(EditedJob, u64)> = Vec::new();
    for job in &w.batch {
        if cancelled() {
            return;
        }
        let Some(sig) = signature(&w.graph, w.node, job.id, &job.hash, w.lut) else { continue };
        if w.shown.get(&job.id.0) == Some(&sig) {
            continue;
        }
        // A tile of the disk cache is cheap: served even while the viewer renders.
        if let Some(rgba) = cached(cache, &job.hash, sig) {
            (env.deliver)(Delivery { index: job.index, id: job.id, sig, project: w.project, generation: w.generation, rgba });
            continue;
        }
        misses.push((job.clone(), sig));
    }
    if misses.is_empty() {
        return;
    }
    // Rendering waits for the viewer (for a bounded time).
    let waiting = std::time::Instant::now();
    while env.busy.load(Ordering::Relaxed) && !cancelled() && waiting.elapsed() < BUSY_LIMIT {
        std::thread::sleep(BUSY_POLL);
    }
    if cancelled() {
        return;
    }
    let ids: Vec<ImageId> = misses.iter().map(|m| m.0.id).collect();
    let mut emit = |id: ImageId, result: Result<Rgba, String>| {
        let Some((job, sig)) = misses.iter().find(|m| m.0.id == id) else { return };
        let rgba = match result {
            Ok(t) => t,
            Err(e) => {
                // The tile keeps the camera preview.
                if FAILURES.fetch_add(1, Ordering::Relaxed) < 5 {
                    eprintln!("edited thumbnail {}: {e}", id.0);
                }
                return;
            }
        };
        if cancelled() {
            return;
        }
        store(cache, job, *sig, &rgba, &env.last);
        (env.deliver)(Delivery { index: job.index, id, sig: *sig, project: w.project, generation: w.generation, rgba });
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (env.render)(&w.graph, w.node, &ids, &cancelled, &mut emit)));
}

/// What a new look at the gallery must do about the running plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Nothing changed.
    None,
    /// Only the rows changed (folder scan, filter): queue the new ones, keep running work.
    Rows,
    /// Graph, viewed node, project or LUT generation changed: new plan.
    Full,
}

struct Submitted {
    graph: Arc<Graph>,
    node: NodeId,
    rows: Vec<ImageId>,
    project: u64,
    lut: u64,
}

/// The plan the service works on, as seen from the UI thread.
pub struct Edited {
    pub service: Service,
    /// Set from the UI timer while the viewer renders; workers wait on it.
    pub busy: Arc<AtomicBool>,
    submitted: Option<Submitted>,
    /// The project graph of the last look and when it was first seen unchanged (quiet time).
    seen: Option<(Graph, std::time::Instant)>,
}

impl Edited {
    pub fn new(service: Service, busy: Arc<AtomicBool>) -> Self {
        Self { service, busy, submitted: None, seen: None }
    }

    /// Cancels the plan and forgets it (edit in progress, project switch). Cheap when idle.
    pub fn reset(&mut self) {
        if self.submitted.take().is_some() {
            self.service.cancel();
        }
    }

    /// True once `graph` has stayed the same for `quiet` (any change restarts the wait).
    pub fn settled(&mut self, graph: &Graph, quiet: Duration) -> bool {
        match &self.seen {
            Some((g, since)) if g == graph => since.elapsed() >= quiet,
            _ => {
                self.seen = Some((graph.clone(), std::time::Instant::now()));
                false
            }
        }
    }

    pub fn change(&self, graph: &Graph, node: NodeId, rows: &[ImageId], project: u64, lut: u64) -> Change {
        let Some(s) = &self.submitted else { return Change::Full };
        if s.node != node || s.project != project || s.lut != lut || *s.graph != *graph {
            Change::Full
        } else if s.rows != rows {
            Change::Rows
        } else {
            Change::None
        }
    }

    /// Starts a new plan. A skipped graph is remembered too (no retry on every tick).
    pub fn submit(&mut self, req: Request, rows: &[ImageId]) -> Result<u64, Skip> {
        self.submitted = Some(Submitted { graph: req.graph.clone(), node: req.node, rows: rows.to_vec(), project: req.project, lut: req.lut });
        self.service.submit(req)
    }

    pub fn update_rows(&mut self, jobs: Vec<EditedJob>, shown: HashMap<u64, u64>, rows: &[ImageId]) {
        if let Some(s) = self.submitted.as_mut() {
            s.rows = rows.to_vec();
        }
        self.service.update_rows(jobs, shown);
    }
}

/// Below-normal priority for the calling thread: the viewer keeps the cores and wins ties.
fn lower_priority() {
    #[cfg(windows)]
    // The pseudo-handle identifies only this background thread.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            fn nice(increment: std::ffi::c_int) -> std::ffi::c_int;
        }
        // Linux nice is per-thread, and raising the nice value requires no privilege.
        unsafe {
            nice(8);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    fn job(i: usize) -> EditedJob {
        EditedJob { index: i, id: ImageId(i as u64 + 1), hash: String::new() }
    }

    /// Source -> Grain -> Dehaze.
    fn chain() -> (Graph, NodeId, NodeId, NodeId) {
        let mut g = Graph::new();
        let s = g.add_node(NodeKind::Source, [0.0; 2]);
        let a = g.add_node(NodeKind::Contrast, [0.0; 2]);
        let b = g.add_node(NodeKind::Dehaze, [0.0; 2]);
        g.connect(s, a, 0).unwrap();
        g.connect(a, b, 0).unwrap();
        (g, s, a, b)
    }

    /// Moves the first parameter of `node` to a value it does not have for `image`.
    fn edit(g: &mut Graph, node: NodeId, image: ImageId) {
        let n = g.node(node).unwrap();
        let spec = *n.param_specs().first().expect("the test node has parameters");
        let now = n.param(spec.name, image);
        let to = if (spec.max - now).abs() > f32::EPSILON { spec.max } else { spec.min };
        assert!(g.node_mut(node).unwrap().set_param(spec.name, image, to));
    }

    fn sig(g: &Graph, node: NodeId, image: u64) -> u64 {
        signature(g, node, ImageId(image), "abc123", 0).unwrap()
    }

    #[test]
    fn queue_takes_visible_rows_first_then_the_nearest() {
        let mut q = EditedQueue::default();
        q.set_visible(10..13);
        q.replace((0..20).map(job).collect());
        let order: Vec<usize> = q.pop_batch(7).iter().map(|j| j.index).collect();
        assert_eq!(order, vec![10, 11, 12, 9, 13, 8, 14]);
        assert_eq!(q.len(), 13);
        q.set_visible(0..1);
        assert_eq!(q.pop_batch(1)[0].index, 0, "a scroll re-prioritises the waiting rows");
    }

    #[test]
    fn signature_changes_with_an_edit_upstream_and_not_with_unrelated_changes() {
        let (mut g, _s, grain, dehaze) = chain();
        let before = sig(&g, dehaze, 1);
        assert_eq!(before, sig(&g, dehaze, 1), "deterministic");
        // Unrelated: the position of a node, a node that feeds nothing, an edit below the viewed node.
        g.node_mut(grain).unwrap().pos = [50.0, 80.0];
        g.add_node(NodeKind::Contrast, [9.0, 9.0]);
        assert_eq!(before, sig(&g, dehaze, 1), "position and unconnected nodes do not matter");
        let grain_before = sig(&g, grain, 1);
        edit(&mut g, dehaze, ImageId(1));
        assert_eq!(grain_before, sig(&g, grain, 1), "a node below the viewed one does not matter");
        // An edit at or above the viewed node.
        assert_ne!(before, sig(&g, dehaze, 1));
        let mid = sig(&g, dehaze, 1);
        edit(&mut g, grain, ImageId(1));
        assert_ne!(mid, sig(&g, dehaze, 1), "an upstream edit changes the signature");
        // The image and its file take part.
        assert_ne!(sig(&g, dehaze, 1), sig(&g, dehaze, 2));
        assert_ne!(signature(&g, dehaze, ImageId(1), "abc123", 0), signature(&g, dehaze, ImageId(1), "def456", 0));
        assert!(signature(&g, NodeId(9999), ImageId(1), "abc123", 0).is_none());
    }

    #[test]
    fn an_individual_edit_changes_only_its_own_image() {
        let (mut g, _s, grain, _d) = chain();
        g.node_mut(grain).unwrap().mode = rawgraph_core::Mode::Individual;
        let (one, two) = (sig(&g, grain, 1), sig(&g, grain, 2));
        edit(&mut g, grain, ImageId(1));
        assert_ne!(one, sig(&g, grain, 1));
        assert_eq!(two, sig(&g, grain, 2), "the other image keeps its edited tile");
    }

    #[test]
    fn lut_generation_only_counts_with_a_lut_upstream() {
        let (g, _s, _a, dehaze) = chain();
        assert_eq!(signature(&g, dehaze, ImageId(1), "abc123", 1), signature(&g, dehaze, ImageId(1), "abc123", 2));
        let mut l = Graph::new();
        let s = l.add_node(NodeKind::Source, [0.0; 2]);
        let lut = l.add_node(NodeKind::Lut, [0.0; 2]);
        l.connect(s, lut, 0).unwrap();
        assert_ne!(signature(&l, lut, ImageId(1), "abc123", 1), signature(&l, lut, ImageId(1), "abc123", 2));
    }

    #[test]
    fn edited_cache_keys_never_meet_camera_previews() {
        for sig in [0u64, 1, u64::MAX, 0xdead_beef_cafe_f00d] {
            let key = cache_key(sig);
            assert_ne!(key & EDITED_FLAG, 0);
            assert_ne!(key, thumbs::CACHE_KEY);
        }
        assert_ne!(cache_key(1), cache_key(2));
    }

    #[test]
    fn an_edited_tile_survives_a_restart_through_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ThumbCache::new(dir.path(), thumbs::CACHE_BUDGET).unwrap();
        let tile: Rgba = (4, 4, vec![120u8; 4 * 4 * 4]);
        let last = Mutex::new(HashMap::new());
        let j = EditedJob { index: 0, id: ImageId(1), hash: "abc123".into() };
        assert!(cached(Some(&cache), "abc123", 7).is_none());
        store(Some(&cache), &j, 7, &tile, &last);
        let back = cached(Some(&cache), "abc123", 7).expect("served from the cache");
        assert_eq!((back.0, back.1), (4, 4));
        assert!(cached(Some(&cache), "abc123", 8).is_none(), "another signature is another entry");
        // A newer edit replaces the old entry of the image.
        store(Some(&cache), &j, 8, &tile, &last);
        assert!(cached(Some(&cache), "abc123", 7).is_none());
        assert!(cached(Some(&cache), "abc123", 8).is_some());
        // No hash: never stored.
        let nameless = EditedJob { hash: String::new(), ..j };
        store(Some(&cache), &nameless, 9, &tile, &last);
        assert!(cached(Some(&cache), "", 9).is_none());
    }

    #[test]
    fn the_edited_cache_budget_evicts_the_oldest_and_zero_keeps_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let tile: Rgba = (16, 16, (0..16 * 16 * 4).map(|i| (i * 7 % 251) as u8).collect());
        let one = thumbs::encode_jpeg(16, 16, &tile.2).unwrap().len() as u64;
        let cache = ThumbCache::new(dir.path(), one * 2 + one / 2).unwrap();
        let last = Mutex::new(HashMap::new());
        for (n, hash) in ["aa01", "aa02", "aa03"].iter().enumerate() {
            let j = EditedJob { index: n, id: ImageId(n as u64 + 1), hash: (*hash).into() };
            store(Some(&cache), &j, 5, &tile, &last);
            // Distinct modification times: the oldest is the first one written.
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(cached(Some(&cache), "aa01", 5).is_none(), "over the budget: the least recently used goes");
        assert!(cached(Some(&cache), "aa03", 5).is_some());
        cache.set_budget(0);
        assert_eq!(cache.total_bytes(), 0, "0 = memory only: the stored tiles are removed");
        let j = EditedJob { index: 0, id: ImageId(9), hash: "bb01".into() };
        store(Some(&cache), &j, 5, &tile, &last);
        assert!(cached(Some(&cache), "bb01", 5).is_none(), "and nothing new is written");
    }

    #[test]
    fn ml_and_live_capture_graphs_are_skipped() {
        let (g, s, a, _b) = chain();
        assert_eq!(skip_reason(&g, a), None);
        let mut m = Graph::new();
        let src = m.add_node(NodeKind::Source, [0.0; 2]);
        let depth = m.add_node(NodeKind::DepthMap, [0.0; 2]);
        let grain = m.add_node(NodeKind::Contrast, [0.0; 2]);
        m.connect(src, depth, 0).unwrap();
        m.connect(depth, grain, 0).unwrap();
        assert_eq!(skip_reason(&m, grain), Some(Skip::Ml));
        assert_eq!(skip_reason(&m, src), Some(Skip::Plain), "only what feeds the viewed node counts; a lone Source is the camera picture");
        let mut l = Graph::new();
        let live = l.add_node(NodeKind::LiveCapture, [0.0; 2]);
        let after = l.add_node(NodeKind::Contrast, [0.0; 2]);
        l.connect(live, after, 0).unwrap();
        assert_eq!(skip_reason(&l, after), Some(Skip::LiveCapture));
        let _ = s;
    }

    fn service(render: RenderFn) -> (Service, std::sync::mpsc::Receiver<(usize, u64)>) {
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let deliver: Deliver = Arc::new(move |d| {
            let _ = tx.lock().unwrap().send((d.index, d.generation));
        });
        (Service::new(1, Arc::new(AtomicU64::new(0)), None, render, Arc::new(AtomicBool::new(false)), deliver), rx)
    }

    fn request(g: Graph, node: NodeId, rows: usize) -> Request {
        Request { graph: Arc::new(g), node, jobs: (0..rows).map(job).collect(), shown: HashMap::new(), project: 0, lut: 0 }
    }

    #[test]
    fn an_ml_graph_is_never_rendered() {
        let renders = Arc::new(AtomicU64::new(0));
        let counted = renders.clone();
        let render: RenderFn = Arc::new(move |_g, _n, ids, _c, emit| {
            counted.fetch_add(1, Ordering::SeqCst);
            for &id in ids {
                emit(id, Ok((1, 1, vec![0; 4])));
            }
        });
        let (svc, rx) = service(render);
        let mut m = Graph::new();
        let src = m.add_node(NodeKind::Source, [0.0; 2]);
        let depth = m.add_node(NodeKind::DepthMap, [0.0; 2]);
        m.connect(src, depth, 0).unwrap();
        assert_eq!(svc.submit(request(m, depth, 3)).unwrap_err(), Skip::Ml);
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(renders.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn rows_are_rendered_visible_first_and_delivered() {
        let render: RenderFn = Arc::new(|_g, _n, ids, _c, emit| {
            for &id in ids {
                emit(id, Ok((1, 1, vec![0; 4])));
            }
        });
        let (svc, rx) = service(render);
        svc.set_visible(5..6);
        let (g, _s, _a, b) = chain();
        svc.submit(request(g, b, 8)).unwrap();
        let mut got: Vec<usize> = (0..8).map(|_| rx.recv_timeout(Duration::from_secs(5)).expect("a tile").0).collect();
        assert_eq!(got[0], 5, "the visible row comes first");
        got.sort_unstable();
        assert_eq!(got, (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn a_generation_bump_cancels_running_work_and_drops_its_tiles() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (started_tx, started_rx) = channel();
        let started_tx = Mutex::new(started_tx);
        let saw_cancel = Arc::new(AtomicBool::new(false));
        let (gate2, saw2) = (gate.clone(), saw_cancel.clone());
        let render: RenderFn = Arc::new(move |_g, _n, ids, cancelled, emit| {
            let _ = started_tx.lock().unwrap().send(());
            let (m, c) = &*gate2;
            let mut open = m.lock().unwrap();
            while !*open {
                open = c.wait(open).unwrap();
            }
            drop(open);
            saw2.store(cancelled(), Ordering::SeqCst);
            for &id in ids {
                emit(id, Ok((1, 1, vec![0; 4])));
            }
        });
        let (svc, rx) = service(render);
        let (g, _s, _a, b) = chain();
        svc.submit(request(g, b, 3)).unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).expect("the render started");
        svc.cancel();
        {
            let (m, c) = &*gate;
            *m.lock().unwrap() = true;
            c.notify_all();
        }
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "the cancelled plan delivers nothing");
        assert!(saw_cancel.load(Ordering::SeqCst), "the renderer saw `cancelled()`");
    }

    #[test]
    fn rows_that_change_keep_running_work_and_skip_what_was_taken() {
        let (g, _s, _a, b) = chain();
        let mut edited = Edited::new(service(Arc::new(|_g, _n, ids, _c, emit| {
            for &id in ids {
                emit(id, Ok((1, 1, vec![0; 4])));
            }
        })).0, Arc::new(AtomicBool::new(false)));
        let rows: Vec<ImageId> = (0..3).map(|i| ImageId(i + 1)).collect();
        assert_eq!(edited.change(&g, b, &rows, 0, 0), Change::Full, "nothing submitted yet");
        let _ = edited.submit(request(g.clone(), b, 3), &rows);
        assert_eq!(edited.change(&g, b, &rows, 0, 0), Change::None);
        let more: Vec<ImageId> = (0..5).map(|i| ImageId(i + 1)).collect();
        assert_eq!(edited.change(&g, b, &more, 0, 0), Change::Rows);
        assert_eq!(edited.change(&g, b, &rows, 1, 0), Change::Full, "another project");
        assert_eq!(edited.change(&g, b, &rows, 0, 1), Change::Full, "another LUT generation");
        let mut edited_graph = g.clone();
        edit(&mut edited_graph, b, ImageId(1));
        assert_eq!(edited.change(&edited_graph, b, &rows, 0, 0), Change::Full, "an edit");
        edited.reset();
        assert_eq!(edited.change(&g, b, &rows, 0, 0), Change::Full, "reset forgets the plan");
    }
}
