//! File-backed image provider for the Slint app: ImageId -> path -> decoded proxy,
//! with a small cache. Decoding happens on the render worker, never on the UI thread.

use std::path::PathBuf;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use rawgraph_core::{CaptureInfo, ImageBuf, ImageId, LensProfile};
use rawgraph_engine::ImageProvider;
use rawgraph_project::ImageEntry;

/// Long edge of the decoded proxy the viewer renders from.
pub const PROXY: u32 = 2560;
const CACHED: usize = 4;

/// Separate provider identity and evaluator cache for the small first render.
pub struct PreviewProvider<'a>(pub &'a Provider);

impl ImageProvider for PreviewProvider<'_> {
    fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
        if let Some(frame) = self.0.live_frame(id) { return Ok(frame); }
        let path = self.0.entry(id, |e| e.1.clone()).ok_or_else(|| format!("image {} is not part of the project", id.0))?;
        Ok(Arc::new(rawgraph_io::load(&path, Some(1600)).map_err(|e| e.to_string())?.image))
    }
    fn revision(&self, id: ImageId) -> u64 { self.0.revision(id) }
    fn capture(&self, id: ImageId) -> Option<CaptureInfo> { self.0.capture(id) }
    fn images(&self) -> Vec<ImageId> { self.0.images() }
    fn full_size(&self, id: ImageId) -> Option<(u32, u32)> { self.0.full_size(id) }
    fn lens_profile(&self, id: ImageId) -> Option<LensProfile> { self.0.lens_profile(id) }
}


#[derive(Default)]
pub struct Provider {
    paths: RwLock<Vec<(ImageId, PathBuf, CaptureInfo)>>,
    cache: Mutex<Vec<(ImageId, Arc<ImageBuf>)>>,
    /// Newest frame of every Live Capture node (memory only); wins over the file lookup.
    live: RwLock<HashMap<ImageId, Arc<ImageBuf>>>,
    live_rev: AtomicU64,
    file_rev: AtomicU64,
    /// Lens data (DNG opcodes) read from the files: `Some(None)` = the file has none.
    lens: RwLock<HashMap<ImageId, Option<LensProfile>>>,
    lens_inflight: Mutex<HashSet<ImageId>>,
}

impl Provider {
    /// The lens profile of `id` if it has been read already: `Some(None)` means the file has none,
    /// `None` that nobody has looked yet. Never touches the disk, so the UI thread may call it.
    pub fn lens_known(&self, id: ImageId) -> Option<Option<LensProfile>> {
        self.lens.read().ok()?.get(&id).cloned()
    }

    /// Reads the lens profile of `id` (once). Blocks on the file: for worker threads only.
    fn lens_blocking(&self, id: ImageId) -> Option<LensProfile> {
        if let Some(known) = self.lens_known(id) {
            return known;
        }
        // An image the project does not know has no lens data either (cached, so nobody polls for it).
        let path = self.entry(id, |e| e.1.clone());
        let profile = path.filter(|p| p.is_file()).and_then(|p| rawgraph_io::read_lens_profile(&p));
        if let Ok(mut l) = self.lens.write() {
            l.insert(id, profile.clone());
        }
        profile
    }

    /// Reads the lens profile of `id` on a background thread (once); `lens_known` has it afterwards.
    pub fn request_lens(self: &Arc<Self>, id: ImageId) {
        if self.lens_known(id).is_some() {
            return;
        }
        let Ok(mut inflight) = self.lens_inflight.lock() else { return };
        if !inflight.insert(id) {
            return;
        }
        drop(inflight);
        let this = self.clone();
        let spawned = std::thread::Builder::new().name("rawgraph-lens".into()).spawn(move || {
            let _ = this.lens_blocking(id);
            if let Ok(mut inflight) = this.lens_inflight.lock() {
                inflight.remove(&id);
            }
        });
        if spawned.is_err() {
            if let Ok(mut inflight) = self.lens_inflight.lock() {
                inflight.remove(&id);
            }
        }
    }

    pub fn set_images(&self, images: &[ImageEntry]) {
        self.file_rev.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut l) = self.lens.write() {
            l.clear();
        }
        if let Ok(mut p) = self.paths.write() {
            *p = images
                .iter()
                .map(|e| {
                    let mut c = e.capture.clone();
                    c.keywords = e.keywords.clone();
                    c.path = Some(e.path.to_string_lossy().into_owned());
                    (e.id, e.path.clone(), c)
                })
                .collect();
        }
        if let Ok(mut c) = self.cache.lock() {
            c.clear();
        }
    }

    /// Keywords of these images changed (the graph's Metadata nodes read them from the capture).
    pub fn set_keywords<'a>(&self, images: impl IntoIterator<Item = &'a ImageEntry>) {
        if let Ok(mut p) = self.paths.write() {
            for e in images {
                if let Some(slot) = p.iter_mut().find(|s| s.0 == e.id) {
                    slot.2.keywords = e.keywords.clone();
                }
            }
        }
    }

    /// How many project images the renderer knows (a mismatch with the project means a stale list).
    pub fn image_count(&self) -> usize {
        self.paths.read().map(|p| p.len()).unwrap_or(0)
    }

    /// Changes whenever any live frame is published or dropped.
    pub fn live_revision(&self) -> u64 {
        self.live_rev.load(Ordering::Relaxed)
    }

    fn live_frame(&self, id: ImageId) -> Option<Arc<ImageBuf>> {
        self.live.read().ok()?.get(&id).cloned()
    }

    fn entry<T>(&self, id: ImageId, f: impl FnOnce(&(ImageId, PathBuf, CaptureInfo)) -> T) -> Option<T> {
        self.paths.read().ok()?.iter().find(|e| e.0 == id).map(f)
    }
}

impl ImageProvider for Provider {
    fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
        if let Some(f) = self.live_frame(id) {
            return Ok(f);
        }
        if let Some(hit) = self.cache.lock().map_err(|_| "image cache unavailable".to_owned())?.iter().find(|e| e.0 == id) {
            return Ok(hit.1.clone());
        }
        let path = self.entry(id, |e| e.1.clone()).ok_or_else(|| format!("image {} is not part of the project", id.0))?;
        if !path.is_file() {
            return Err(format!("File not found: {}", path.display()));
        }
        let image = Arc::new(rawgraph_io::load(&path, None).map_err(|e| e.to_string())?.image);
        let mut cache = self.cache.lock().map_err(|_| "image cache unavailable".to_owned())?;
        if cache.len() >= CACHED {
            cache.remove(0);
        }
        cache.push((id, image.clone()));
        Ok(image)
    }

    fn revision(&self, id: ImageId) -> u64 {
        if self.live_frame(id).is_some() { (1 << 63) | self.live_rev.load(Ordering::Relaxed) } else { self.file_rev.load(Ordering::Relaxed) }
    }

    fn full_size(&self, id: ImageId) -> Option<(u32, u32)> {
        self.live_frame(id).map(|f| (f.width(), f.height()))
    }

    fn capture(&self, id: ImageId) -> Option<CaptureInfo> {
        self.entry(id, |e| e.2.clone())
    }

    fn lens_profile(&self, id: ImageId) -> Option<LensProfile> {
        self.lens_blocking(id)
    }

    fn images(&self) -> Vec<ImageId> {
        self.paths.read().map(|p| p.iter().map(|e| e.0).collect()).unwrap_or_default()
    }

    fn proxy_size(&self, id: ImageId) -> Option<(u32, u32)> {
        if let Some(f) = self.live_frame(id) {
            return Some((f.width(), f.height()));
        }
        self.cache.lock().ok()?.iter().find(|e| e.0 == id).map(|e| (e.1.width(), e.1.height()))
    }
}


impl rawgraph_capture::LiveSink for Provider {
    fn set_live(&self, id: ImageId, frame: Arc<ImageBuf>) {
        self.live_rev.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut m) = self.live.write() {
            m.insert(id, frame);
        }
    }

    fn clear_live(&self, id: ImageId) {
        self.live_rev.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut m) = self.live.write() {
            m.remove(&id);
        }
    }

    fn preview_size(&self) -> u32 {
        PROXY
    }
}
