//! File-backed image provider for the Slint app: ImageId -> path -> decoded proxy,
//! with a byte-bounded cache. Decoding happens on the render worker, never on the UI thread.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use rawgraph_core::{AiContent, CaptureInfo, ContentStats, ImageBuf, ImageId, LensProfile};
use rawgraph_engine::ImageProvider;
use rawgraph_project::ImageEntry;

/// Default long edge of the decoded proxy the viewer renders from (Settings > Preview size changes
/// it at run time, see [`Provider::preview_size`]). The warmed-picture key keeps this constant: a
/// size change moves the file revision instead, which every render and warm key includes.
pub const PROXY: u32 = 2560;
/// The long edges Settings > Preview size offers.
pub const PREVIEW_SIZES: [u32; 4] = [1280, 1920, 2560, 3840];
/// Memory budget of the decoded proxies (byte-bounded LRU).
const CACHE_BYTES: usize = 2 << 30;

/// LRU of decoded proxies bounded by bytes. An entry that is still referenced elsewhere
/// (`Arc::strong_count > 1`, e.g. by the evaluator) and the entry just inserted are never evicted.
struct LruBytes {
    budget: usize,
    used: usize,
    tick: u64,
    map: HashMap<ImageId, (Arc<ImageBuf>, usize, u64)>,
}

impl LruBytes {
    fn new(budget: usize) -> Self {
        Self { budget, used: 0, tick: 0, map: HashMap::new() }
    }

    fn get(&mut self, id: ImageId) -> Option<Arc<ImageBuf>> {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(&id).map(|s| {
            s.2 = tick;
            s.0.clone()
        })
    }

    fn peek(&self, id: ImageId) -> Option<&Arc<ImageBuf>> {
        self.map.get(&id).map(|s| &s.0)
    }

    fn insert(&mut self, id: ImageId, value: Arc<ImageBuf>) {
        self.tick += 1;
        let bytes = std::mem::size_of_val(value.data());
        if let Some(old) = self.map.insert(id, (value, bytes, self.tick)) {
            self.used -= old.1;
        }
        self.used += bytes;
        while self.used > self.budget {
            let victim = self
                .map
                .iter()
                .filter(|(k, s)| **k != id && Arc::strong_count(&s.0) == 1)
                .min_by_key(|(_, s)| s.2)
                .map(|(k, _)| *k);
            let Some(victim) = victim else { break };
            if let Some(s) = self.map.remove(&victim) {
                self.used -= s.1;
            }
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.used = 0;
    }

    /// (entries, bytes held, byte budget).
    fn stats(&self) -> (usize, usize, usize) {
        (self.map.len(), self.used, self.budget)
    }
}

/// Separate provider identity and evaluator cache for the small first render.
pub struct PreviewProvider<'a>(pub &'a Provider);

impl ImageProvider for PreviewProvider<'_> {
    fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
        if let Some(frame) = self.0.live_frame(id) { return Ok(frame); }
        let (path, generation) = self.0.path_and_generation(id).ok_or_else(|| format!("image {} is not part of the project", id.0))?;
        // A proxy the prefetcher (or an earlier render) decoded: reduce it instead of decoding the file again.
        let edge = self.0.first_stage_edge();
        if let Some(hit) = self.0.cached_proxy(id) {
            let small = if hit.width().max(hit.height()) > edge { Arc::new(hit.downscale_box(edge)) } else { hit };
            self.0.note_decoded_size(id, generation, edge, (small.width(), small.height()));
            return Ok(small);
        }
        if !path.is_file() {
            return Err(format!("File not found: {}", path.display()));
        }
        let loaded = self.0.decode(id, &path, generation, edge)?;
        self.0.note_full_size(id, generation, loaded.full_size);
        self.0.note_decoded_size(id, generation, edge, (loaded.image.width(), loaded.image.height()));
        Ok(Arc::new(loaded.image))
    }
    fn revision(&self, id: ImageId) -> u64 { self.0.revision(id) }
    fn capture(&self, id: ImageId) -> Option<CaptureInfo> { self.0.capture(id) }
    fn images(&self) -> Vec<ImageId> { self.0.images() }
    fn full_size(&self, id: ImageId) -> Option<(u32, u32)> { self.0.full_size(id) }
    fn lens_profile(&self, id: ImageId) -> Option<LensProfile> { self.0.lens_profile(id) }
    fn proxy_size(&self, id: ImageId) -> Option<(u32, u32)> {
        if let Some(f) = self.0.live_frame(id) { return Some((f.width(), f.height())); }
        self.0.decoded_size(id, self.0.first_stage_edge())
    }
}

/// A request-scoped detail source, distinct from the ordinary proxy cache.
pub struct SizedProvider<'a> {
    base: &'a Provider,
    size: u32,
    source: Mutex<Option<(ImageId, u64, Arc<ImageBuf>)>>,
    /// Time spent decoding files so far, in microseconds (diagnostics: decode vs graph eval).
    decode_us: AtomicU64,
}

impl<'a> SizedProvider<'a> {
    pub fn new(base: &'a Provider, size: u32) -> Self {
        Self { base, size, source: Mutex::new(None), decode_us: AtomicU64::new(0) }
    }

    /// Total time this source spent decoding files (a cached picture costs nothing).
    pub fn decode_time(&self) -> std::time::Duration {
        std::time::Duration::from_micros(self.decode_us.load(Ordering::Relaxed))
    }
}

impl ImageProvider for SizedProvider<'_> {
    fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
        if let Some(frame) = self.base.live_frame(id) { return Ok(frame); }
        let revision = self.base.revision(id);
        let mut source = self.source.lock().map_err(|_| "detail cache unavailable".to_owned())?;
        if let Some((_, _, image)) = source.as_ref().filter(|(i, r, _)| *i == id && *r == revision) {
            return Ok(image.clone());
        }
        *source = None;
        let (path, generation) = self.base.path_and_generation(id).ok_or_else(|| format!("image {} is not part of the project", id.0))?;
        let started = std::time::Instant::now();
        let loaded = self.base.decode(id, &path, generation, self.size);
        self.decode_us.fetch_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64, Ordering::Relaxed);
        let loaded = loaded?;
        self.base.note_full_size(id, generation, loaded.full_size);
        self.base.note_decoded_size(id, generation, self.size, (loaded.image.width(), loaded.image.height()));
        let image = Arc::new(loaded.image);
        *source = Some((id, revision, image.clone()));
        Ok(image)
    }
    fn revision(&self, id: ImageId) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (self.base.revision(id), self.size).hash(&mut hash);
        hash.finish()
    }
    fn capture(&self, id: ImageId) -> Option<CaptureInfo> { self.base.capture(id) }
    fn images(&self) -> Vec<ImageId> { self.base.images() }
    fn full_size(&self, id: ImageId) -> Option<(u32, u32)> { self.base.full_size(id) }
    fn lens_profile(&self, id: ImageId) -> Option<LensProfile> { self.base.lens_profile(id) }
    fn proxy_size(&self, id: ImageId) -> Option<(u32, u32)> { self.base.decoded_size(id, self.size) }
}

/// Source of the background previews: a picture already in the proxy cache is used as is, any other
/// one is decoded straight from the file at the proxy size WITHOUT entering the cache (48 warmed
/// pictures would otherwise evict the neighbours the prefetcher decoded for the viewer).
pub struct BackgroundProvider<'a>(pub &'a Provider);

impl ImageProvider for BackgroundProvider<'_> {
    fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
        if let Some(f) = self.0.live_frame(id) {
            return Ok(f);
        }
        // Not counted as a cache hit: the status bar counts the viewer's own lookups only.
        if let Some(hit) = self.0.cached_proxy(id) {
            return Ok(hit);
        }
        let (path, generation) = self.0.path_and_generation(id).ok_or_else(|| format!("image {} is not part of the project", id.0))?;
        if !path.is_file() {
            return Err(format!("File not found: {}", path.display()));
        }
        let edge = self.0.preview_size();
        let loaded = self.0.decode(id, &path, generation, edge)?;
        self.0.note_full_size(id, generation, loaded.full_size);
        self.0.note_decoded_size(id, generation, edge, (loaded.image.width(), loaded.image.height()));
        Ok(Arc::new(loaded.image))
    }
    fn revision(&self, id: ImageId) -> u64 { self.0.revision(id) }
    fn capture(&self, id: ImageId) -> Option<CaptureInfo> { self.0.capture(id) }
    fn images(&self) -> Vec<ImageId> { self.0.images() }
    fn full_size(&self, id: ImageId) -> Option<(u32, u32)> { self.0.full_size(id) }
    fn lens_profile(&self, id: ImageId) -> Option<LensProfile> { self.0.lens_profile(id) }
    fn proxy_size(&self, id: ImageId) -> Option<(u32, u32)> {
        self.0.proxy_size(id).or_else(|| self.0.decoded_size(id, self.0.preview_size()))
    }
}

/// Long edge of the small first render's decode (never above the proxy size).
const PREVIEW_EDGE: u32 = 1600;

/// The allowed preview size nearest to `n` (ties: the smaller one).
pub fn snap_preview_size(n: u32) -> u32 {
    PREVIEW_SIZES.into_iter().min_by_key(|s| (s.abs_diff(n), *s)).unwrap_or(PROXY)
}

/// Long edge of the small first render for a proxy of `preview` px.
pub fn first_stage_edge(preview: u32) -> u32 {
    PREVIEW_EDGE.min(preview)
}

pub struct Provider {
    paths: RwLock<Vec<(ImageId, PathBuf, CaptureInfo)>>,
    cache: Mutex<LruBytes>,
    /// Upright full-resolution size of every decoded file (the cache only keeps a proxy).
    full_sizes: RwLock<HashMap<ImageId, (u32, u32)>>,
    /// Size of the last uncached small decode per (image, long-edge limit): the decoders round the
    /// size, so it cannot be computed from the full size.
    decoded_sizes: RwLock<HashMap<(ImageId, u32), (u32, u32)>>,
    /// Lens profile per image once read (`None`: the file has none).
    lens: RwLock<HashMap<ImageId, Option<LensProfile>>>,
    /// Newest frame of every Live Capture node (memory only); wins over the file lookup.
    live: RwLock<HashMap<ImageId, Arc<ImageBuf>>>,
    live_rev: AtomicU64,
    file_rev: AtomicU64,
    /// Content values moving the file revision (see `set_content_bump`).
    content_bump: AtomicBool,
    /// Lens profiles being read by `request_lens` right now.
    lens_inflight: Mutex<HashSet<ImageId>>,
    /// Bumped by `set_images` (a project switch): a decode that started before it must not store
    /// its result under an id that now belongs to another project.
    generation: AtomicU64,
    /// Full metadata records a decode read on the side (#148): the image was still header-only (or an old
    /// record) when the viewer / an analysis decoded it. The UI thread stores them (`take_full_captures`).
    full_captures: Mutex<Vec<(ImageId, PathBuf, CaptureInfo)>>,
    /// Long edge of the proxies (Settings > Preview size).
    preview: AtomicU32,
    /// Lookups of the viewer's proxy cache: served from memory / decoded from the file (status bar).
    hits: AtomicU64,
    misses: AtomicU64,
}

impl Default for Provider {
    fn default() -> Self {
        Self::with_budget(CACHE_BYTES)
    }
}

impl Provider {
    fn with_budget(bytes: usize) -> Self {
        Self {
            paths: RwLock::default(),
            cache: Mutex::new(LruBytes::new(bytes)),
            full_sizes: RwLock::default(),
            decoded_sizes: RwLock::default(),
            lens: RwLock::default(),
            live: RwLock::default(),
            live_rev: AtomicU64::new(0),
            file_rev: AtomicU64::new(0),
            content_bump: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            full_captures: Mutex::default(),
            lens_inflight: Mutex::default(),
            preview: AtomicU32::new(PROXY),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// Long edge the proxies are decoded to (Settings > Preview size).
    pub fn preview_size(&self) -> u32 {
        self.preview.load(Ordering::Relaxed)
    }

    /// (decoded proxies in memory, their bytes, the byte budget): `RAWGRAPH_DEBUG_MEM`.
    pub fn cache_stats(&self) -> (usize, usize, usize) {
        self.cache.lock().map_or((0, 0, 0), |c| c.stats())
    }

    /// Changes the proxy size (snapped to [`PREVIEW_SIZES`]). A real change drops the decoded proxies
    /// and moves the file revision, so the viewer renders again, the prefetcher decodes the neighbours
    /// again and warmed pictures of the old size are not used. Returns whether the size changed.
    pub fn set_preview_size(&self, n: u32) -> bool {
        let n = snap_preview_size(n);
        if self.preview.swap(n, Ordering::SeqCst) == n {
            return false;
        }
        if let Ok(mut c) = self.cache.lock() {
            c.clear();
        }
        self.file_rev.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Drops the decoded proxies (benchmarks: the next lookup decodes from the file again). The
    /// sizes and metadata stay; a decode that is running meanwhile may fill the cache again.
    pub fn clear_cache(&self) {
        if let Ok(mut c) = self.cache.lock() {
            c.clear();
        }
    }

    /// Long edge of the small first render.
    fn first_stage_edge(&self) -> u32 {
        first_stage_edge(self.preview_size())
    }

    /// Running totals of the viewer's proxy cache lookups: (served from memory, decoded from the file).
    pub fn cache_counts(&self) -> (u64, u64) {
        (self.hits.load(Ordering::Relaxed), self.misses.load(Ordering::Relaxed))
    }

    /// The lens profile of `id` if it has been read already: `Some(None)` means the file has none,
    /// `None` that nobody has looked yet. Never touches the disk, so the UI thread may call it.
    pub fn lens_known(&self, id: ImageId) -> Option<Option<LensProfile>> {
        self.lens.read().ok()?.get(&id).cloned()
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
            let _ = this.lens_profile(id);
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
        if let Ok(mut p) = self.paths.write() {
            self.generation.fetch_add(1, Ordering::SeqCst);
            // Size and lens profile stay valid only for files that are still where they were.
            let old: HashMap<ImageId, &PathBuf> = p.iter().map(|o| (o.0, &o.1)).collect();
            let same: HashSet<ImageId> = images.iter().filter(|e| old.get(&e.id).is_some_and(|path| **path == e.path)).map(|e| e.id).collect();
            if let Ok(mut l) = self.lens.write() {
                l.retain(|id, _| same.contains(id));
            }
            if let Ok(mut f) = self.full_sizes.write() {
                f.retain(|id, _| same.contains(id));
            }
            if let Ok(mut d) = self.decoded_sizes.write() {
                d.retain(|(id, _), _| same.contains(id));
            }
            *p = images.iter().map(|e| (e.id, e.path.clone(), e.lookup_capture())).collect();
            // Records read for the old list may name ids of another project.
            if let Ok(mut h) = self.full_captures.lock() {
                h.clear();
            }
        }
        if let Ok(mut c) = self.cache.lock() {
            c.clear();
        }
    }

    /// New images of a running folder scan (their ids are new to the project): appended to the list
    /// without touching what is decoded or measured for the others, so a scan that streams thousands of
    /// files in small batches does not throw away the viewer's pictures with every batch.
    pub fn add_images<'a>(&self, images: impl IntoIterator<Item = &'a ImageEntry>) {
        if let Ok(mut p) = self.paths.write() {
            let known: HashSet<ImageId> = p.iter().map(|o| o.0).collect();
            let before = p.len();
            p.extend(images.into_iter().filter(|e| !known.contains(&e.id)).map(|e| (e.id, e.path.clone(), e.lookup_capture())));
            if p.len() != before {
                self.file_rev.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Capture metadata of these images arrived (a background scan read it): the graph's Metadata
    /// and filter nodes see the new values. Leaves decoded pictures, paths and sizes alone, so a
    /// scan that streams metadata does not throw away what the viewer has decoded.
    pub fn set_captures<'a>(&self, images: impl IntoIterator<Item = &'a ImageEntry>) {
        let fresh: HashMap<ImageId, &ImageEntry> = images.into_iter().map(|e| (e.id, e)).collect();
        if fresh.is_empty() {
            return;
        }
        self.file_rev.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut p) = self.paths.write() {
            for slot in p.iter_mut() {
                if let Some(e) = fresh.get(&slot.0) {
                    slot.2 = e.lookup_capture();
                }
            }
        }
    }

    /// Keywords of these images changed (the graph's Metadata nodes read them from the capture); their
    /// rating, flag and label are taken over too (an XMP import changes all of them at once).
    /// Bumps the revision so cached evaluations that read the keywords are recomputed.
    pub fn set_keywords<'a>(&self, images: impl IntoIterator<Item = &'a ImageEntry>) {
        self.file_rev.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut p) = self.paths.write() {
            for e in images {
                if let Some(slot) = p.iter_mut().find(|s| s.0 == e.id) {
                    slot.2.keywords = e.keywords.clone();
                    e.fill_library_state(&mut slot.2);
                }
            }
        }
    }

    /// Rating, flag or colour label of these images changed (a gallery edit): the lookup copy
    /// (`capture().rating / flag / color_label`) follows. Returns how many images really changed.
    /// The revision moves (cached evaluations that filter on the state are recomputed) only when
    /// `bump` is set and something changed: a project without any node that reads the state passes
    /// `false`, so culling with the number keys does not throw away the viewer's renders.
    pub fn set_library_state<'a>(&self, images: impl IntoIterator<Item = &'a ImageEntry>, bump: bool) -> usize {
        let mut changed = 0;
        if let Ok(mut p) = self.paths.write() {
            for e in images {
                let Some(slot) = p.iter_mut().find(|s| s.0 == e.id) else { continue };
                let before = (slot.2.rating, slot.2.flag, slot.2.color_label);
                e.fill_library_state(&mut slot.2);
                if before != (slot.2.rating, slot.2.flag, slot.2.color_label) {
                    changed += 1;
                }
            }
        }
        if bump && changed > 0 {
            self.file_rev.fetch_add(1, Ordering::Relaxed);
        }
        changed
    }

    /// Whether a change of content values moves the file revision: only a graph with a Metadata Filter (or
    /// a Group, which may hold one) reads them, so otherwise the viewer's renders stay valid while the
    /// background pass measures (#143). Set by the pass before it stores results.
    pub fn set_content_bump(&self, on: bool) {
        self.content_bump.store(on, Ordering::Relaxed);
    }

    /// Content values of `id` arrived (the background pass measured them): the lookup copy follows.
    pub fn set_content(&self, id: ImageId, stats: &ContentStats) {
        self.update_lookup(id, |c| c.set_content(stats));
    }

    /// The full metadata record of `e` arrived (#148: the content analysis or a decode read it): the lookup
    /// copy follows. The Develop node's result depends on it through its own fingerprint (as-shot white
    /// balance, baseline), so the file revision moves only when the graph reads library values (see
    /// `set_content_bump`), like for content values: the viewer is not re-rendered for every image read.
    pub fn set_full_capture(&self, e: &ImageEntry) {
        let next = e.lookup_capture();
        self.update_lookup(e.id, |c| *c = next);
    }

    /// The full metadata records decodes read on the side since the last call (UI thread, every tick).
    pub fn take_full_captures(&self) -> Vec<(ImageId, PathBuf, CaptureInfo)> {
        self.full_captures.lock().map(|mut h| std::mem::take(&mut *h)).unwrap_or_default()
    }

    /// Decodes `path` (image `id`) at `edge`. When the image still lacks its full metadata (a header-only
    /// record, or one saved before every field was read), the decode reads it from the same file open and
    /// keeps it for the UI thread (`take_full_captures`): a picture opened before the content analysis
    /// reached it gets its white balance etc. without a second read (#148).
    pub(crate) fn decode(&self, id: ImageId, path: &Path, generation: u64, edge: u32) -> Result<rawgraph_io::Loaded, String> {
        let full = self.entry(id, |e| !e.2.scan_pending && rawgraph_project::staged::needs_full_read(&e.2)).unwrap_or(false);
        if !full {
            return crate::mem_guard::load(path, Some(edge)).map_err(|e| e.to_string());
        }
        let loaded = crate::mem_guard::load_with_capture(path, Some(edge)).map_err(|e| e.to_string())?;
        let capture = loaded.capture.clone();
        self.if_current(generation, || {
            if let Ok(mut h) = self.full_captures.lock() {
                h.push((id, path.to_path_buf(), capture));
            }
        });
        Ok(loaded)
    }

    /// AI values of `id` arrived (always measured on the source picture): the lookup copy follows.
    pub fn set_ai_content(&self, id: ImageId, ai: &AiContent) {
        self.update_lookup(id, |c| c.set_ai_content(ai));
    }

    fn update_lookup(&self, id: ImageId, edit: impl FnOnce(&mut CaptureInfo)) {
        let mut changed = false;
        if let Ok(mut p) = self.paths.write() {
            if let Some(slot) = p.iter_mut().find(|s| s.0 == id) {
                let before = slot.2.clone();
                edit(&mut slot.2);
                changed = before != slot.2;
            }
        }
        if changed && self.content_bump.load(Ordering::Relaxed) {
            self.file_rev.fetch_add(1, Ordering::Relaxed);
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

    /// True when the decoded proxy of `id` is in memory (or it is a live frame). Does not touch the LRU order.
    pub fn is_cached(&self, id: ImageId) -> bool {
        self.live_frame(id).is_some() || self.cache.lock().is_ok_and(|c| c.peek(id).is_some())
    }

    /// The decoded proxy of `id` when it is in the cache (a file decode never happens here).
    pub fn cached_proxy(&self, id: ImageId) -> Option<Arc<ImageBuf>> {
        self.cache.lock().ok()?.get(id)
    }

    /// Moves whenever the cache was cleared or the files changed (`set_images`, scans, keywords).
    pub fn file_revision(&self) -> u64 {
        self.file_rev.load(Ordering::Relaxed)
    }

    /// Decodes `id` into the proxy cache unless it is there already (speculative work for a
    /// background thread; a missing or broken file is ignored, the viewer reports it when opened).
    pub fn prefetch(&self, id: ImageId) {
        if !self.is_cached(id) {
            let _ = self.load(id, false);
        }
    }

    /// Registers a file for tests outside this module.
    #[cfg(test)]
    pub(crate) fn add_path_for_test(&self, id: ImageId, path: PathBuf) {
        if let Ok(mut p) = self.paths.write() {
            p.push((id, path, CaptureInfo::default()));
        }
    }

    /// The project generation (tests; production code uses `path_and_generation`).
    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Runs `store` only while no `set_images` happened since `generation` was taken. The path list
    /// is read-locked meanwhile, so a project switch cannot interleave with the store.
    fn if_current<R>(&self, generation: u64, store: impl FnOnce() -> R) -> Option<R> {
        let _paths = self.paths.read().ok()?;
        (self.generation.load(Ordering::SeqCst) == generation).then(store)
    }

    /// Remembers the upright full-resolution size of a decoded file (dropped when the project changed
    /// since `generation`).
    pub(crate) fn note_full_size(&self, id: ImageId, generation: u64, size: (u32, u32)) {
        self.if_current(generation, || {
            if let Ok(mut m) = self.full_sizes.write() {
                m.insert(id, size);
            }
        });
    }

    /// Records the size of an uncached decode of `id` limited to `edge` (see `decoded_size`).
    pub(crate) fn note_decoded_size(&self, id: ImageId, generation: u64, edge: u32, size: (u32, u32)) {
        self.if_current(generation, || {
            if let Ok(mut m) = self.decoded_sizes.write() {
                m.insert((id, edge), size);
            }
        });
    }

    /// The size an uncached decode of `id` limited to `edge` delivered, once one has run.
    pub(crate) fn decoded_size(&self, id: ImageId, edge: u32) -> Option<(u32, u32)> {
        self.decoded_sizes.read().ok()?.get(&(id, edge)).copied()
    }

    fn entry<T>(&self, id: ImageId, f: impl FnOnce(&(ImageId, PathBuf, CaptureInfo)) -> T) -> Option<T> {
        self.paths.read().ok()?.iter().find(|e| e.0 == id).map(f)
    }

    /// The file of `id` and the generation it belongs to, read under one `paths` lock (`set_images`
    /// bumps the generation under the write lock), so a decode can never pair an old path with a
    /// new generation.
    pub(crate) fn path_and_generation(&self, id: ImageId) -> Option<(PathBuf, u64)> {
        let paths = self.paths.read().ok()?;
        let path = paths.iter().find(|e| e.0 == id)?.1.clone();
        Some((path, self.generation.load(Ordering::SeqCst)))
    }
}

impl Provider {
    /// The proxy of `id` from the cache or decoded into it; `count`: a lookup of the viewer (status bar).
    fn load(&self, id: ImageId, count: bool) -> Result<Arc<ImageBuf>, String> {
        if let Some(f) = self.live_frame(id) {
            return Ok(f);
        }
        if let Some(hit) = self.cache.lock().map_err(|_| "image cache unavailable".to_owned())?.get(id) {
            if count {
                self.hits.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(hit);
        }
        if count {
            self.misses.fetch_add(1, Ordering::Relaxed);
        }
        let (path, generation) = self.path_and_generation(id).ok_or_else(|| format!("image {} is not part of the project", id.0))?;
        if !path.is_file() {
            return Err(format!("File not found: {}", path.display()));
        }
        let edge = self.preview_size();
        let loaded = self.decode(id, &path, generation, edge)?;
        self.note_full_size(id, generation, loaded.full_size);
        let image = Arc::new(loaded.image);
        // Lock order: `paths` (inside if_current) before `cache`; nothing takes them the other way.
        // A decode of the old size (the preview size changed meanwhile) is not kept.
        self.if_current(generation, || {
            if let Ok(mut cache) = self.cache.lock() {
                if self.preview_size() == edge {
                    cache.insert(id, image.clone());
                }
            }
        });
        Ok(image)
    }
}

impl ImageProvider for Provider {
    fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
        self.load(id, true)
    }

    /// Analysis jobs: decoded small, straight from the file, without touching the viewer cache (so the same file
    /// gives the same picture whatever the cache holds, and a long sequence does not evict what the viewer needs).
    fn image_at_most(&self, id: ImageId, max_edge: u32) -> Result<Arc<ImageBuf>, String> {
        let reduce = |img: Arc<ImageBuf>| if img.width().max(img.height()) > max_edge { Arc::new(img.downscale_box(max_edge)) } else { img };
        if let Some(f) = self.live_frame(id) {
            return Ok(reduce(f));
        }
        let (path, generation) = self.path_and_generation(id).ok_or_else(|| format!("image {} is not part of the project", id.0))?;
        if !path.is_file() {
            return Err(format!("File not found: {}", path.display()));
        }
        let loaded = self.decode(id, &path, generation, max_edge)?;
        self.note_full_size(id, generation, loaded.full_size);
        Ok(reduce(Arc::new(loaded.image)))
    }

    fn revision(&self, id: ImageId) -> u64 {
        if self.live_frame(id).is_some() { (1 << 63) | self.live_rev.load(Ordering::Relaxed) } else { self.file_rev.load(Ordering::Relaxed) }
    }

    fn full_size(&self, id: ImageId) -> Option<(u32, u32)> {
        if let Some(f) = self.live_frame(id) {
            return Some((f.width(), f.height()));
        }
        self.full_sizes.read().ok()?.get(&id).copied()
    }

    fn lens_profile(&self, id: ImageId) -> Option<LensProfile> {
        if let Some(known) = self.lens.read().ok()?.get(&id) {
            return known.clone();
        }
        let (path, generation) = self.path_and_generation(id)?;
        let profile = if path.is_file() { rawgraph_io::read_lens_profile(&path) } else { None };
        self.if_current(generation, || {
            if let Ok(mut l) = self.lens.write() {
                l.insert(id, profile.clone());
            }
        });
        profile
    }

    fn capture(&self, id: ImageId) -> Option<CaptureInfo> {
        self.entry(id, |e| e.2.clone())
    }

    fn images(&self) -> Vec<ImageId> {
        self.paths.read().map(|p| p.iter().map(|e| e.0).collect()).unwrap_or_default()
    }

    fn proxy_size(&self, id: ImageId) -> Option<(u32, u32)> {
        if let Some(f) = self.live_frame(id) {
            return Some((f.width(), f.height()));
        }
        self.cache.lock().ok()?.peek(id).map(|i| (i.width(), i.height()))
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
        Provider::preview_size(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(w: u32, h: u32) -> Arc<ImageBuf> {
        Arc::new(ImageBuf::new(w, h))
    }

    #[test]
    fn lru_is_bounded_by_bytes_and_spares_referenced_entries() {
        let one = std::mem::size_of_val(buf(10, 10).data());
        let mut lru = LruBytes::new(one * 2);
        let keep = buf(10, 10);
        lru.insert(ImageId(1), keep.clone()); // still referenced here: never evicted
        lru.insert(ImageId(2), buf(10, 10));
        lru.insert(ImageId(3), buf(10, 10));
        assert!(lru.get(ImageId(1)).is_some());
        assert!(lru.get(ImageId(2)).is_none(), "oldest unreferenced entry goes first");
        assert!(lru.get(ImageId(3)).is_some(), "the entry just inserted stays");
        assert!(lru.used <= one * 3);
        drop(keep);
        lru.insert(ImageId(4), buf(10, 10));
        assert!(lru.used <= one * 2 + one, "back within the budget once nothing else holds entries");
    }

    #[test]
    fn decodes_a_proxy_but_remembers_the_full_size() {
        let dir = std::env::temp_dir().join(format!("rawgraph-provider-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wide.jpg");
        image::RgbImage::from_pixel(3200, 40, image::Rgb([90, 120, 150])).save_with_format(&path, image::ImageFormat::Jpeg).unwrap();
        let provider = Provider::default();
        provider.paths.write().unwrap().push((ImageId(7), path.clone(), CaptureInfo::default()));
        assert_eq!(provider.full_size(ImageId(7)), None, "unknown before the first decode");
        let img = provider.image(ImageId(7)).unwrap();
        assert!(img.width() <= PROXY, "decoded at proxy size, got {}", img.width());
        assert_eq!(provider.full_size(ImageId(7)), Some((3200, 40)));
        assert_eq!(provider.proxy_size(ImageId(7)), Some((img.width(), img.height())));
        assert!(provider.lens_profile(ImageId(7)).is_none());
        assert!(provider.lens.read().unwrap().contains_key(&ImageId(7)), "the lens answer is remembered");
        // The small first-render path records the size too.
        let small = Provider::default();
        small.paths.write().unwrap().push((ImageId(7), path, CaptureInfo::default()));
        let pp = PreviewProvider(&small);
        assert_eq!(pp.proxy_size(ImageId(7)), None, "no size before the first small decode");
        let first = pp.image(ImageId(7)).unwrap();
        assert_eq!(small.full_size(ImageId(7)), Some((3200, 40)));
        // The size the decoder actually delivered (it rounds), not one computed from the full size.
        assert_eq!(pp.proxy_size(ImageId(7)), Some((first.width(), first.height())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_decode_of_a_header_only_image_keeps_the_full_record_for_the_ui() {
        // #148: the viewer opens an image the background analysis has not reached: its decode reads the full
        // metadata from the same open; a complete record is decoded plainly and nothing is kept.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        image::RgbImage::from_pixel(64, 48, image::Rgb([90, 120, 150])).save_with_format(&path, image::ImageFormat::Jpeg).unwrap();
        let provider = Provider::default();
        let header = CaptureInfo { header_only: true, focal_read: true, angles_read: true, extra_read: true, layout_read: true, ..Default::default() };
        provider.paths.write().unwrap().push((ImageId(1), path.clone(), header));
        provider.image(ImageId(1)).unwrap();
        let kept = provider.take_full_captures();
        assert_eq!(kept.len(), 1);
        let (id, at, c) = &kept[0];
        assert_eq!((*id, at), (ImageId(1), &path));
        assert!(!c.header_only && c.layout_read && c.width == Some(64), "the complete record of the file");
        assert!(provider.take_full_captures().is_empty(), "taken once");
        let complete = CaptureInfo { header_only: false, ..c.clone() };
        let other = Provider::default();
        other.paths.write().unwrap().push((ImageId(2), path, complete));
        other.image(ImageId(2)).unwrap();
        assert!(other.take_full_captures().is_empty(), "nothing to read for a complete record");
    }

    #[test]
    fn a_decode_that_started_before_a_project_switch_is_not_stored() {
        let provider = Provider::default();
        let started = provider.generation();
        provider.note_full_size(ImageId(1), started, (10, 10));
        assert_eq!(provider.full_size(ImageId(1)), Some((10, 10)), "same project: stored");
        provider.set_images(&[]);
        provider.note_full_size(ImageId(2), started, (20, 20));
        assert_eq!(provider.full_size(ImageId(2)), None, "old project's size is dropped");
        assert_eq!(provider.if_current(started, || 1), None);
        assert_eq!(provider.if_current(provider.generation(), || 1), Some(1));
    }

    #[test]
    fn preview_sizes_snap_and_a_change_drops_the_proxies() {
        assert_eq!(PREVIEW_SIZES.map(snap_preview_size), PREVIEW_SIZES);
        assert_eq!((snap_preview_size(0), snap_preview_size(2000), snap_preview_size(100_000)), (1280, 1920, 3840));
        assert_eq!(snap_preview_size(2240), 1920, "a tie takes the smaller size");
        assert_eq!((first_stage_edge(1280), first_stage_edge(3840)), (1280, PREVIEW_EDGE), "the first stage is never larger than the proxy");
        let provider = Provider::default();
        assert_eq!(provider.preview_size(), PROXY);
        provider.cache.lock().unwrap().insert(ImageId(1), buf(4, 4));
        let rev = provider.file_revision();
        assert!(!provider.set_preview_size(PROXY), "the same size changes nothing");
        assert!(provider.is_cached(ImageId(1)) && provider.file_revision() == rev);
        assert!(provider.set_preview_size(1300));
        assert_eq!(provider.preview_size(), 1280);
        assert!(!provider.is_cached(ImageId(1)), "proxies of the old size are dropped");
        assert_ne!(provider.file_revision(), rev, "the viewer renders again and warm pictures are not reused");
        assert_eq!(rawgraph_capture::LiveSink::preview_size(&provider), 1280);
    }

    #[test]
    fn the_proxy_follows_the_preview_size_and_lookups_are_counted() {
        let dir = std::env::temp_dir().join(format!("rawgraph-provider-size-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wide.jpg");
        image::RgbImage::from_pixel(3000, 30, image::Rgb([90, 120, 150])).save_with_format(&path, image::ImageFormat::Jpeg).unwrap();
        let provider = Provider::default();
        provider.paths.write().unwrap().push((ImageId(7), path, CaptureInfo::default()));
        provider.set_preview_size(1280);
        let img = provider.image(ImageId(7)).unwrap();
        assert!(img.width() <= 1280, "decoded at the chosen size, got {}", img.width());
        assert_eq!(provider.cache_counts(), (0, 1));
        provider.image(ImageId(7)).unwrap();
        assert_eq!(provider.cache_counts(), (1, 1));
        provider.prefetch(ImageId(7));
        let _ = BackgroundProvider(&provider).image(ImageId(7));
        assert_eq!(provider.cache_counts(), (1, 1), "background lookups are not the viewer's");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn entry(id: u64) -> ImageEntry {
        ImageEntry {
            id: ImageId(id),
            uuid: format!("{id:032x}"),
            path: PathBuf::from(format!("/photos/{id}.jpg")),
            content_hash: String::new(),
            file_size: 0,
            modified_unix_ms: None,
            capture: CaptureInfo::default(),
            rating: 0,
            flag: rawgraph_project::Flag::None,
            color_label: None,
            keywords: Vec::new(),
            missing: false,
        }
    }

    #[test]
    fn scanned_images_are_appended_without_dropping_decoded_pictures() {
        let provider = Provider::default();
        provider.set_images(&[entry(1)]);
        let generation = provider.generation();
        provider.note_full_size(ImageId(1), generation, (6000, 4000));
        let rev = provider.file_revision();
        provider.add_images(&[entry(1), entry(2), entry(3)]);
        assert_eq!(provider.image_count(), 3, "known ids are not added twice");
        assert_eq!(provider.full_size(ImageId(1)), Some((6000, 4000)), "what is known of the others stays");
        assert_eq!(provider.generation(), generation, "not a project switch");
        assert_ne!(provider.file_revision(), rev, "filters see the new images");
        let rev = provider.file_revision();
        provider.add_images(&[entry(2)]);
        assert_eq!(provider.file_revision(), rev, "nothing new, nothing moves");
    }

    #[test]
    fn library_state_is_in_the_capture_and_follows_edits() {
        use rawgraph_project::{ColorLabel, Flag};
        let mut images = vec![entry(1), entry(2)];
        images[0].rating = 4;
        images[0].flag = Flag::Pick;
        images[0].color_label = Some(ColorLabel::Blue);
        let provider = Provider::default();
        provider.set_images(&images);
        let state = |id: u64| provider.capture(ImageId(id)).map(|c| (c.rating, c.flag, c.color_label));
        assert_eq!((state(1), state(2)), (Some((4, 1, 4)), Some((0, 0, 0))));
        // A gallery edit: the copy follows, the revision moves only when asked and something changed.
        images[1].rating = 5;
        images[1].flag = Flag::Reject;
        images[1].color_label = Some(ColorLabel::Purple);
        let rev = provider.file_revision();
        assert_eq!(provider.set_library_state(images.iter().skip(1), false), 1);
        assert_eq!(state(2), Some((5, 2, 5)));
        assert_eq!(provider.file_revision(), rev, "no filter reads it: the renders stay valid");
        assert_eq!(provider.set_library_state(images.iter(), true), 0, "nothing changed");
        assert_eq!(provider.file_revision(), rev);
        images[0].rating = 0;
        assert_eq!(provider.set_library_state(images.iter(), true), 1);
        assert_eq!(state(1), Some((0, 1, 4)));
        assert_ne!(provider.file_revision(), rev, "evaluations that filter on it are recomputed");
        // Scanned metadata and keyword edits keep the state too.
        images[0].capture.iso = Some(100.0);
        provider.set_captures(images.iter());
        assert_eq!(provider.capture(ImageId(1)).and_then(|c| c.iso), Some(100.0));
        assert_eq!(state(1), Some((0, 1, 4)));
        images[1].rating = 1;
        provider.set_keywords(images.iter().skip(1));
        assert_eq!(state(2), Some((1, 2, 5)));
    }

    #[test]
    fn content_values_reach_the_lookup_copy_and_move_the_revision_only_when_read() {
        let provider = Provider::default();
        provider.set_images(&[entry(1), entry(2)]);
        let stats = ContentStats { brightness: 33.0, ..Default::default() };
        let rev = provider.file_revision();
        provider.set_content(ImageId(1), &stats);
        assert_eq!(provider.capture(ImageId(1)).and_then(|c| c.brightness), Some(33.0));
        assert_eq!(provider.capture(ImageId(2)).and_then(|c| c.brightness), None);
        assert_eq!(provider.file_revision(), rev, "no filter reads the values");
        provider.set_content_bump(true);
        provider.set_content(ImageId(1), &stats);
        assert_eq!(provider.file_revision(), rev, "nothing changed");
        provider.set_content(ImageId(2), &stats);
        assert_ne!(provider.file_revision(), rev, "a filter reads them");
        let rev = provider.file_revision();
        provider.set_ai_content(ImageId(2), &AiContent { faces: 2, eyes_closed: 1, ..Default::default() });
        assert_eq!(provider.capture(ImageId(2)).map(|c| (c.faces, c.eyes_closed)), Some((Some(2), Some(1))));
        assert_ne!(provider.file_revision(), rev);
        provider.set_content(ImageId(99), &stats);
    }

    #[test]
    fn keyword_changes_move_the_revision() {
        let provider = Provider::default();
        let before = provider.revision(ImageId(1));
        provider.set_keywords(std::iter::empty());
        assert_ne!(provider.revision(ImageId(1)), before);
    }
}
