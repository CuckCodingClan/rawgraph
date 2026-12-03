//! Bounded, cancellable viewer-resolution previews made only after a frame rests.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rawgraph_core::{Graph, ImageId, NodeId, NodeKind};
use rawgraph_engine::{CancelToken, Evaluator, ImageProvider, Value};
use crate::provider::FileProvider;
use crate::session::ViewSettings;

const MAX_BYTES: usize = 64 << 20;
const MAX_IMAGES: usize = 24;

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
struct Job { key: Key, images: Vec<ImageId>, cancel: CancelToken }

pub struct IdlePreview {
    tx: mpsc::Sender<Job>,
    cache: Arc<Mutex<VecDeque<Entry>>>,
    cancel: Option<CancelToken>,
}

impl IdlePreview {
    pub fn new(provider: Arc<FileProvider>) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let cache = Arc::new(Mutex::new(VecDeque::<Entry>::new()));
        let store = cache.clone();
        let _ = std::thread::Builder::new().name("rawgraph-idle-preview".into()).spawn(move || {
            crate::live_thumbs::lower_priority();
            while let Ok(job) = rx.recv() {
                // Reject even disconnected ML nodes: never accidentally trigger inference via groups.
                if job.key.graph.nodes().any(|n| matches!(n.kind, NodeKind::DepthMap | NodeKind::NormalMap)) { continue; }
                for _ in 0..30 {
                    if job.cancel.is_cancelled() { break; }
                    std::thread::sleep(Duration::from_millis(10));
                }
                for image in job.images.into_iter().take(MAX_IMAGES) {
                    if job.cancel.is_cancelled() { break; }
                    provider.yield_to_foreground(|| job.cancel.is_cancelled());
                    if job.cancel.is_cancelled() || provider.foreground_busy() { break; }
                    let mut key = job.key.clone();
                    key.revision = provider.revision(image);
                    if store.lock().is_ok_and(|c| c.iter().any(|e| e.image == image && e.key == key)) { continue; }
                    provider.prefetch(image);
                    if job.cancel.is_cancelled() || provider.foreground_busy() || !provider.is_cached(image) { break; }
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
                        while c.iter().map(|e| e.pixels.rgba.len()).sum::<usize>() + rgba.len() > MAX_BYTES { c.pop_front(); }
                        c.push_back(Entry { key, image, pixels: Arc::new(Pixels { width, height, rgba }) });
                    }
                }
            }
        });
        Self { tx, cache, cancel: None }
    }

    pub fn cancel(&mut self) { if let Some(c) = self.cancel.take() { c.cancel(); } }
    pub fn request(&mut self, key: Key, images: Vec<ImageId>) {
        self.cancel();
        let cancel = CancelToken::new();
        self.cancel = Some(cancel.clone());
        let _ = self.tx.send(Job { key, images: images.into_iter().take(MAX_IMAGES).collect(), cancel });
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
