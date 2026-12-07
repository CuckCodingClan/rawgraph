//! Bounded, cancellable viewer-resolution previews made only after a frame rests.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rawgraph_core::{Graph, ImageId, NodeId, NodeKind};
use rawgraph_engine::{CancelToken, Evaluator, ImageProvider, Value};
use crate::provider::FileProvider;
use crate::session::ViewSettings;

/// Memory budget of the warmed viewer pictures (RGBA8). A 2560 px picture is ~17 MB, so the old
/// 64 MB held three of them and the rest of a gallery was evicted before it was ever opened.
pub const MAX_BYTES: usize = 384 << 20;
pub const MAX_IMAGES: usize = 48;

/// Images to warm, most likely to be opened first: the neighbours of the shown image, then the
/// gallery rows around the view (already ordered visible-first), then the rest of the list.
/// The shown image itself and repeats are left out; at most `max` are returned.
pub fn plan_order(current: ImageId, neighbours: &[ImageId], gallery: &[ImageId], listed: &[ImageId], max: usize) -> Vec<ImageId> {
    let mut out: Vec<ImageId> = Vec::new();
    for &id in neighbours.iter().chain(gallery).chain(listed) {
        if id != current && !out.contains(&id) { out.push(id); }
        if out.len() >= max { break; }
    }
    out
}

/// Makes room for `incoming` bytes by dropping the oldest entries; false when it can never fit.
pub fn make_room(sizes: &mut VecDeque<usize>, budget: usize, incoming: usize) -> bool {
    if incoming > budget { return false; }
    while sizes.iter().sum::<usize>() + incoming > budget { sizes.pop_front(); }
    true
}

#[derive(Clone, PartialEq)]
pub struct Key {
    pub graph: Graph,
    pub node: NodeId,
    pub port: Option<usize>,
    pub view: ViewSettings,
    pub preview: u32,
    pub revision: u64,
    pub lut: u64,
}

pub struct Pixels { pub width: u32, pub height: u32, pub rgba: Vec<u8> }
struct Entry { key: Key, image: ImageId, pixels: Arc<Pixels> }
struct Job { key: Key, images: Vec<ImageId>, cancel: CancelToken, jobs: Arc<AtomicUsize> }

pub struct IdlePreview {
    tx: mpsc::Sender<Job>,
    cache: Arc<Mutex<VecDeque<Entry>>>,
    cancel: Option<CancelToken>,
    /// Requested jobs that have not finished (or been skipped) yet.
    jobs: Arc<AtomicUsize>,
}

impl IdlePreview {
    pub fn new(provider: Arc<FileProvider>) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let cache = Arc::new(Mutex::new(VecDeque::<Entry>::new()));
        let store = cache.clone();
        let _ = std::thread::Builder::new().name("rawgraph-idle-preview".into()).spawn(move || {
            crate::live_thumbs::lower_priority();
            while let Ok(job) = rx.recv() {
                let _done = Done(job.jobs.clone());
                // Reject even disconnected ML nodes: never accidentally trigger inference via groups.
                if job.key.graph.nodes().any(|n| matches!(n.kind, NodeKind::DepthMap | NodeKind::NormalMap)) { continue; }
                for _ in 0..30 {
                    if job.cancel.is_cancelled() { break; }
                    std::thread::sleep(Duration::from_millis(10));
                }
                for image in job.images.into_iter().take(MAX_IMAGES) {
                    if job.cancel.is_cancelled() { break; }
                    provider.yield_to_foreground(|| job.cancel.is_cancelled());
                    if job.cancel.is_cancelled() { break; }
                    if provider.foreground_busy() { continue; }
                    let mut key = job.key.clone();
                    key.revision = provider.revision(image);
                    if store.lock().is_ok_and(|c| c.iter().any(|e| e.image == image && e.key == key)) { continue; }
                    provider.prefetch(image);
                    if job.cancel.is_cancelled() { break; }
                    if provider.foreground_busy() || !provider.is_cached(image) { continue; }
                    let mut evaluator = Evaluator::new();
                    evaluator.set_view_tone(key.view.tone.tone_map());
                    let value = match key.port {
                        Some(port) => evaluator.eval_output(&key.graph, key.node, port, image, provider.as_ref(), &job.cancel),
                        None => evaluator.eval(&key.graph, key.node, image, provider.as_ref(), &job.cancel),
                    };
                    let Ok(Value::Images(buf)) = value else { continue };
                    if job.cancel.is_cancelled() { break; }
                    let (width, height, rgba) = if let Some(node) = key.graph.node(key.node).filter(|n| n.kind == NodeKind::Export) {
                        let Ok(Some(p)) = crate::render::codec_preview(&buf, &rawgraph_core::export_spec(node, image), key.view.transform()) else { continue };
                        (p.image.width, p.image.height, p.image.to_rgba8())
                    } else {
                        let (display, rgba) = key.view.transform().apply_with_rgba8(&buf);
                        (display.width, display.height, rgba)
                    };
                    if job.cancel.is_cancelled() || provider.revision(image) != key.revision || rawgraph_core::lut::generation() != key.lut || provider.preview_size() != key.preview || rgba.len() > MAX_BYTES { continue; }
                    if let Ok(mut c) = store.lock() {
                        if job.cancel.is_cancelled() { break; }
                        let mut sizes: VecDeque<usize> = c.iter().map(|e| e.pixels.rgba.len()).collect();
                        let before = sizes.len();
                        make_room(&mut sizes, MAX_BYTES, rgba.len());
                        for _ in 0..before - sizes.len() { c.pop_front(); }
                        c.push_back(Entry { key, image, pixels: Arc::new(Pixels { width, height, rgba }) });
                    }
                }
            }
        });
        Self { tx, cache, cancel: None, jobs: Arc::new(AtomicUsize::new(0)) }
    }

    pub fn cancel(&mut self) { if let Some(c) = self.cancel.take() { c.cancel(); } }
    pub fn request(&mut self, key: Key, images: Vec<ImageId>) {
        self.cancel();
        let cancel = CancelToken::new();
        self.cancel = Some(cancel.clone());
        self.jobs.fetch_add(1, Ordering::AcqRel);
        let _ = self.tx.send(Job { key, images: images.into_iter().take(MAX_IMAGES).collect(), cancel, jobs: self.jobs.clone() });
    }
    /// No job is queued or running.
    pub fn idle(&self) -> bool { self.jobs.load(Ordering::Acquire) == 0 }
    /// Whether the picture of `image` for `key` is already stored (does not touch the LRU order).
    #[cfg(test)]
    pub fn has(&self, key: &Key, image: ImageId) -> bool {
        self.cache.lock().is_ok_and(|c| c.iter().any(|e| e.image == image && &e.key == key))
    }
    pub fn get(&self, key: &Key, image: ImageId) -> Option<Arc<Pixels>> {
        let mut c = self.cache.lock().ok()?;
        let index = c.iter().position(|e| e.image == image && &e.key == key)?;
        let entry = c.remove(index)?;
        let pixels = entry.pixels.clone();
        c.push_back(entry);
        Some(pixels)
    }
}

struct Done(Arc<AtomicUsize>);
impl Drop for Done { fn drop(&mut self) { self.0.fetch_sub(1, Ordering::AcqRel); } }

#[cfg(test)]
mod tests {
    use super::*;
    fn ids(v: &[u64]) -> Vec<ImageId> { v.iter().map(|n| ImageId(*n)).collect() }

    #[test]
    fn order_is_neighbours_then_gallery_then_list_without_repeats_or_current() {
        let plan = plan_order(ImageId(5), &ids(&[6, 4]), &ids(&[5, 4, 7, 8]), &ids(&[1, 2, 6, 7, 9]), 100);
        assert_eq!(plan, ids(&[6, 4, 7, 8, 1, 2, 9]));
    }

    #[test]
    fn order_is_bounded() {
        let all: Vec<u64> = (1..100).collect();
        assert_eq!(plan_order(ImageId(1), &[], &[], &ids(&all), 3), ids(&[2, 3, 4]));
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
    fn at_least_a_gallery_page_fits_the_budget() {
        const { assert!(MAX_BYTES / (2560 * 1707 * 4) >= 20) };
    }
}
