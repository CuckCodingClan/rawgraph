//! Bounded, cancellable viewer-resolution previews of the images the user is likely to open next,
//! made on a background thread only while the foreground renderer is idle.
//!
//! The pictures are made on the CPU at the proxy size (the GPU context belongs to the render
//! worker and is not shared): they are placeholders that `Renderer::request` shows at once when
//! the user steps to the image; the normal render then refines them. A picture is only used when
//! its [`Key`] (graph, node, tone, proxy size, file revision, LUT generation, display profiles)
//! equals the key of the request that wants it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::Duration;

use rawgraph_core::color::DisplayProfile;
use rawgraph_core::{Graph, ImageId, NodeId, NodeKind};
use rawgraph_engine::{CancelToken, Evaluator, ImageProvider};
use rawgraph_scopes::{DisplayTransform, ToneMap};

use crate::prefetch::{wait_while_busy, Busy};
use crate::provider::Provider;

/// Memory budget of the warmed viewer pictures (RGBA8). A 2560 px picture is ~17 MB.
pub const MAX_BYTES: usize = 384 << 20;
pub const MAX_IMAGES: usize = 48;

/// Quiet time (10 ms steps) after a request before the first picture is made.
const SETTLE_STEPS: usize = 30;

/// Images to warm, most likely to be opened first: the neighbours of the shown image, then the
/// gallery rows around the view (already ordered visible-first), then the rest of the list.
/// The shown image itself and repeats are left out; at most `max` are returned.
pub fn plan_order(current: ImageId, neighbours: &[ImageId], gallery: &[ImageId], listed: &[ImageId], max: usize) -> Vec<ImageId> {
    let mut out: Vec<ImageId> = Vec::new();
    for &id in neighbours.iter().chain(gallery).chain(listed) {
        if id != current && !out.contains(&id) {
            out.push(id);
        }
        if out.len() >= max {
            break;
        }
    }
    out
}

/// Makes room for `incoming` bytes by dropping the oldest entries; false when it can never fit.
pub fn make_room(sizes: &mut VecDeque<usize>, budget: usize, incoming: usize) -> bool {
    if incoming > budget {
        return false;
    }
    while sizes.iter().sum::<usize>() + incoming > budget {
        sizes.pop_front();
    }
    true
}

/// Graphs that must never be rendered speculatively: ML nodes (even disconnected ones: a group
/// could trigger inference) and Live Capture (the picture changes by itself).
pub fn skipped(graph: &Graph) -> bool {
    graph.nodes().any(|n| matches!(n.kind, NodeKind::DepthMap | NodeKind::NormalMap | NodeKind::AiMask | NodeKind::LiveCapture))
}

/// Everything a warmed picture depends on besides the image itself.
#[derive(Clone, PartialEq)]
pub struct Key {
    pub graph: Graph,
    pub node: NodeId,
    pub tone: ToneMap,
    /// Long edge of the decoded proxy (`provider::PROXY`).
    pub preview: u32,
    /// The provider's file revision of the image (moves with every scan / keyword change).
    pub revision: u64,
    pub lut: u64,
    pub profile: DisplayProfile,
    pub secondary: Option<DisplayProfile>,
}

impl Key {
    /// Same picture settings; the per-image revision may differ.
    pub fn same_view(&self, other: &Key) -> bool {
        self.node == other.node
            && self.tone == other.tone
            && self.preview == other.preview
            && self.lut == other.lut
            && self.profile == other.profile
            && self.secondary == other.secondary
            && self.graph == other.graph
    }
}

/// A warmed picture, already converted for the viewer's display profile.
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// The same picture for the clean feed / detached viewer (their own profile).
    pub feed: Option<Vec<u8>>,
}

impl Pixels {
    fn bytes(&self) -> usize {
        self.rgba.len() + self.feed.as_ref().map_or(0, Vec::len)
    }
}

struct Entry {
    key: Key,
    image: ImageId,
    pixels: Arc<Pixels>,
}

/// The warmed pictures, oldest first, bounded by bytes and count.
#[derive(Default)]
struct Store {
    entries: VecDeque<Entry>,
}

impl Store {
    fn has(&self, key: &Key, image: ImageId) -> bool {
        self.entries.iter().any(|e| e.image == image && &e.key == key)
    }

    /// Stores a picture, dropping the oldest ones to fit `budget` and `MAX_IMAGES`; false when it can never fit.
    fn push(&mut self, key: Key, image: ImageId, pixels: Pixels, budget: usize) -> bool {
        self.entries.retain(|e| !(e.image == image && e.key == key));
        let mut sizes: VecDeque<usize> = self.entries.iter().map(|e| e.pixels.bytes()).collect();
        let before = sizes.len();
        if !make_room(&mut sizes, budget, pixels.bytes()) {
            return false;
        }
        for _ in 0..before - sizes.len() {
            self.entries.pop_front();
        }
        while self.entries.len() >= MAX_IMAGES {
            self.entries.pop_front();
        }
        self.entries.push_back(Entry { key, image, pixels: Arc::new(pixels) });
        true
    }

    /// The picture of `image` for `key` (it becomes the newest entry).
    fn get(&mut self, key: &Key, image: ImageId) -> Option<Arc<Pixels>> {
        let index = self.entries.iter().position(|e| e.image == image && &e.key == key)?;
        let entry = self.entries.remove(index)?;
        let pixels = entry.pixels.clone();
        self.entries.push_back(entry);
        Some(pixels)
    }

    /// Drops every picture made for other settings or another file revision than `key` (an edit, a LUT or
    /// view change, a rescan: such a picture can never match a request again).
    fn retain_view(&mut self, key: &Key) {
        self.entries.retain(|e| e.key.same_view(key) && e.key.revision == key.revision);
    }
}

struct Job {
    key: Key,
    images: Vec<ImageId>,
    cancel: CancelToken,
    jobs: Arc<AtomicUsize>,
}

/// Counts a job as finished when dropped (also on `continue` / `break`).
struct Done(Arc<AtomicUsize>);
impl Drop for Done {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct IdlePreview {
    tx: mpsc::Sender<Job>,
    store: Arc<Mutex<Store>>,
    cancel: Mutex<Option<CancelToken>>,
    /// Requested jobs that have not finished (or been skipped) yet.
    jobs: Arc<AtomicUsize>,
    /// The settings of the newest renderer request (see `retarget`).
    view: Mutex<Option<Key>>,
    /// The newest accepted request: the same one again does nothing.
    last: Mutex<Option<(Key, Vec<ImageId>)>>,
}

impl IdlePreview {
    pub fn new(provider: Arc<Provider>, busy: Busy) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let store = Arc::new(Mutex::new(Store::default()));
        let worker_store = store.clone();
        let _ = std::thread::Builder::new().name("rawgraph-idle-preview".into()).spawn(move || {
            lower_priority();
            while let Ok(job) = rx.recv() {
                let _done = Done(job.jobs.clone());
                run(&job, &provider, &busy, &worker_store);
            }
        });
        Self { tx, store, cancel: Mutex::new(None), jobs: Arc::new(AtomicUsize::new(0)), view: Mutex::new(None), last: Mutex::new(None) }
    }

    /// Stops the running job; the next `request` starts over even for the same list.
    pub fn cancel(&self) {
        if let Some(c) = self.cancel.lock().unwrap_or_else(PoisonError::into_inner).take() {
            c.cancel();
        }
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Cancels and forgets every picture (no target, project switch).
    pub fn clear(&self) {
        self.cancel();
        self.store.lock().unwrap_or_else(PoisonError::into_inner).entries.clear();
        *self.view.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The foreground asks for a picture with `key`: when its settings differ from the previous
    /// request's (an edit, LUT, tone, profile or node change) the running job is cancelled and the
    /// pictures made for the old settings are dropped. Stepping to another image keeps them.
    pub fn retarget(&self, key: &Key) {
        let mut view = self.view.lock().unwrap_or_else(PoisonError::into_inner);
        if view.as_ref().is_some_and(|old| old.same_view(key) && old.revision == key.revision) {
            return;
        }
        *view = Some(key.clone());
        drop(view);
        self.cancel();
        self.store.lock().unwrap_or_else(PoisonError::into_inner).retain_view(key);
    }

    /// Warms `images` (most likely first) for `key`. Replaces a running job; a repeated request is dropped.
    pub fn request(&self, key: Key, images: Vec<ImageId>) {
        let images: Vec<ImageId> = images.into_iter().take(MAX_IMAGES).collect();
        {
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            if last.as_ref().is_some_and(|(k, i)| *k == key && *i == images) {
                return;
            }
            *last = Some((key.clone(), images.clone()));
        }
        if let Some(old) = self.cancel.lock().unwrap_or_else(PoisonError::into_inner).take() {
            old.cancel();
        }
        let cancel = CancelToken::new();
        *self.cancel.lock().unwrap_or_else(PoisonError::into_inner) = Some(cancel.clone());
        self.jobs.fetch_add(1, Ordering::AcqRel);
        let _ = self.tx.send(Job { key, images, cancel, jobs: self.jobs.clone() });
    }

    /// No job is queued or running.
    #[cfg(test)]
    pub fn idle(&self) -> bool {
        self.jobs.load(Ordering::Acquire) == 0
    }

    /// (warmed pictures, their bytes): `RAWGRAPH_DEBUG_MEM`.
    pub fn stats(&self) -> (usize, usize) {
        self.store.lock().map_or((0, 0), |s| (s.entries.len(), s.entries.iter().map(|e| e.pixels.bytes()).sum()))
    }

    /// The warmed picture of `image` for `key`, if there is one (called on the UI thread).
    pub fn get(&self, key: &Key, image: ImageId) -> Option<Arc<Pixels>> {
        self.store.lock().ok()?.get(key, image)
    }

    #[cfg(test)]
    fn has(&self, key: &Key, image: ImageId) -> bool {
        self.store.lock().is_ok_and(|s| s.has(key, image))
    }
}

/// One job on the background thread.
fn run(job: &Job, provider: &Arc<Provider>, busy: &Busy, store: &Mutex<Store>) {
    if skipped(&job.key.graph) {
        return;
    }
    for _ in 0..SETTLE_STEPS {
        if job.cancel.is_cancelled() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let cancelled = || job.cancel.is_cancelled();
    let source = crate::provider::BackgroundProvider(provider.as_ref());
    for &image in &job.images {
        if cancelled() {
            return;
        }
        wait_while_busy(busy, cancelled);
        if cancelled() {
            return;
        }
        if busy() {
            continue;
        }
        let mut key = job.key.clone();
        key.revision = provider.revision(image);
        // A Live Capture frame changes by itself.
        if key.revision & (1 << 63) != 0 {
            continue;
        }
        if store.lock().is_ok_and(|s| s.has(&key, image)) {
            continue;
        }
        let mut evaluator = Evaluator::new();
        let Ok(img) = evaluator.eval_image(&key.graph, key.node, image, &source, &job.cancel) else { continue };
        if cancelled() {
            return;
        }
        let transform = DisplayTransform { exposure_ev: 0.0, tone_map: key.tone };
        let (width, height, mut rgba) = match crate::render::export_frame(&key.graph, key.node, image, &img, transform) {
            Ok(Some(f)) => (f.display.width, f.display.height, f.rgba),
            Ok(None) => {
                let (display, rgba) = transform.apply_with_rgba8(&img);
                (display.width, display.height, rgba)
            }
            Err(_) => continue,
        };
        let secondary = key.secondary.as_ref().map(crate::display_profile::effective);
        let feed = crate::render::secondary_pixels(secondary.as_ref(), &rgba);
        key.profile.convert_srgb8(&mut rgba);
        // Whatever moved while the picture was made makes it stale.
        if cancelled() || provider.revision(image) != key.revision || rawgraph_core::lut::generation() != key.lut {
            continue;
        }
        if let Ok(mut s) = store.lock() {
            if cancelled() {
                return;
            }
            s.push(key, image, Pixels { width, height, rgba, feed }, MAX_BYTES);
        }
    }
}

/// Below-normal priority: the render and UI threads always win (also used by `edited_thumbs`).
pub(crate) fn lower_priority() {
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

/// Lowest priority short of idle: the workers of the scope-frame pool (`scope_frame`), whose
/// full-resolution renders must never take time from the UI, the viewer or the thumbnails.
pub(crate) fn lowest_priority() {
    #[cfg(windows)]
    // The pseudo-handle identifies only this background thread.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            fn nice(increment: std::ffi::c_int) -> std::ffi::c_int;
        }
        // Linux nice is per-thread, and raising the nice value requires no privilege.
        unsafe {
            nice(15);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[u64]) -> Vec<ImageId> {
        v.iter().map(|n| ImageId(*n)).collect()
    }

    fn key_of(graph: Graph, node: NodeId) -> Key {
        Key { graph, node, tone: ToneMap::Aces2, preview: 2560, revision: 0, lut: 0, profile: DisplayProfile::srgb(), secondary: None }
    }

    fn pixels(bytes: usize) -> Pixels {
        Pixels { width: 1, height: 1, rgba: vec![0; bytes], feed: None }
    }

    #[test]
    fn order_is_neighbours_then_gallery_then_list_without_repeats_or_current() {
        let plan = plan_order(ImageId(5), &ids(&[6, 4]), &ids(&[5, 4, 7, 8]), &ids(&[1, 2, 6, 7, 9]), 100);
        assert_eq!(plan, ids(&[6, 4, 7, 8, 1, 2, 9]));
    }

    #[test]
    fn no_current_image_means_everything_is_planned() {
        assert_eq!(plan_order(ImageId(0), &[], &ids(&[3, 1]), &ids(&[1, 2]), 10), ids(&[3, 1, 2]));
    }

    #[test]
    fn order_is_bounded() {
        let all: Vec<u64> = (1..100).collect();
        assert_eq!(plan_order(ImageId(1), &[], &[], &ids(&all), 3), ids(&[2, 3, 4]));
        assert_eq!(plan_order(ImageId(1), &[], &[], &ids(&all), MAX_IMAGES).len(), MAX_IMAGES);
    }

    #[test]
    fn budget_drops_oldest_and_refuses_oversized() {
        let mut sizes: VecDeque<usize> = [40, 40, 20].into();
        assert!(make_room(&mut sizes, 100, 30));
        assert_eq!(sizes, VecDeque::from([40, 20]));
        assert!(!make_room(&mut sizes, 100, 101));
        assert_eq!(sizes.len(), 2);
    }

    #[test]
    fn the_store_stays_within_its_byte_budget_and_keeps_the_newest() {
        let mut g = Graph::default();
        let node = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let key = key_of(g, node);
        let mut store = Store::default();
        assert!(store.push(key.clone(), ImageId(1), pixels(40), 100));
        assert!(store.push(key.clone(), ImageId(2), pixels(40), 100));
        assert!(store.push(key.clone(), ImageId(3), pixels(40), 100));
        assert!(!store.has(&key, ImageId(1)), "the oldest went to make room");
        assert!(store.has(&key, ImageId(2)) && store.has(&key, ImageId(3)));
        assert!(!store.push(key.clone(), ImageId(4), pixels(101), 100), "never fits");
        assert!(store.has(&key, ImageId(2)), "a refused picture drops nothing");
        // Reading makes an entry the newest.
        assert!(store.get(&key, ImageId(2)).is_some());
        assert!(store.push(key.clone(), ImageId(5), pixels(40), 100));
        assert!(store.has(&key, ImageId(2)) && !store.has(&key, ImageId(3)));
    }

    #[test]
    fn the_store_holds_at_most_max_images() {
        let mut g = Graph::default();
        let node = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let key = key_of(g, node);
        let mut store = Store::default();
        for n in 0..(MAX_IMAGES as u64 + 10) {
            store.push(key.clone(), ImageId(n), pixels(1), MAX_BYTES);
        }
        assert_eq!(store.entries.len(), MAX_IMAGES);
        assert!(!store.has(&key, ImageId(0)) && store.has(&key, ImageId(MAX_IMAGES as u64 + 9)));
    }

    #[test]
    fn a_picture_made_for_other_settings_is_never_returned_and_is_dropped() {
        let mut g = Graph::default();
        let node = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let key = key_of(g.clone(), node);
        let mut store = Store::default();
        store.push(key.clone(), ImageId(1), pixels(8), MAX_BYTES);
        let mut edited = g;
        edited.node_mut(node).unwrap().set_param("ev", ImageId(1), 1.0);
        let after_edit = key_of(edited, node);
        assert!(store.get(&after_edit, ImageId(1)).is_none(), "an edit changes the key");
        let mut other_lut = key.clone();
        other_lut.lut = 4;
        assert!(store.get(&other_lut, ImageId(1)).is_none(), "a loaded LUT changes the key");
        let mut other_revision = key.clone();
        other_revision.revision = 9;
        assert!(store.get(&other_revision, ImageId(1)).is_none(), "a file revision changes the key");
        assert!(key.same_view(&other_revision), "the revision alone is a per-image detail");
        assert!(!key.same_view(&after_edit));
        store.retain_view(&key);
        assert!(store.entries.len() == 1, "same view and revision: kept");
        store.retain_view(&other_revision);
        assert!(store.entries.is_empty(), "another file revision: discarded");
        store.push(key.clone(), ImageId(1), pixels(8), MAX_BYTES);
        store.retain_view(&after_edit);
        assert!(store.entries.is_empty(), "other settings: discarded");
    }

    #[test]
    fn ml_and_live_graphs_are_never_warmed() {
        let mut g = Graph::default();
        g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        assert!(!skipped(&g));
        let mut depth = g.clone();
        depth.add_node(NodeKind::DepthMap, [0.0, 0.0]);
        assert!(skipped(&depth), "even a disconnected ML node blocks it");
        let mut normal = g.clone();
        normal.add_node(NodeKind::NormalMap, [0.0, 0.0]);
        assert!(skipped(&normal));
        let mut live = g;
        live.add_node(NodeKind::LiveCapture, [0.0, 0.0]);
        assert!(skipped(&live));
    }

    #[test]
    fn a_job_for_an_ml_graph_makes_nothing_and_finishes() {
        let mut g = Graph::default();
        let node = g.add_node(NodeKind::DepthMap, [0.0, 0.0]);
        let key = key_of(g, node);
        let warm = IdlePreview::new(Arc::new(Provider::default()), Arc::new(|| false));
        warm.request(key.clone(), ids(&[1, 2]));
        let start = std::time::Instant::now();
        while !warm.idle() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(warm.idle());
        assert!(!warm.has(&key, ImageId(1)));
    }

    #[test]
    fn retarget_clears_pictures_of_old_settings_but_not_when_only_the_image_changes() {
        let mut g = Graph::default();
        let node = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let key = key_of(g.clone(), node);
        let warm = IdlePreview::new(Arc::new(Provider::default()), Arc::new(|| false));
        warm.retarget(&key);
        warm.store.lock().unwrap().push(key.clone(), ImageId(7), pixels(8), MAX_BYTES);
        warm.retarget(&key);
        assert!(warm.has(&key, ImageId(7)), "the same settings keep what was made");
        let mut edited = g;
        edited.node_mut(node).unwrap().set_param("ev", ImageId(1), 1.0);
        warm.retarget(&key_of(edited, node));
        assert!(!warm.has(&key, ImageId(7)), "an edit throws the old pictures away");
    }
}
