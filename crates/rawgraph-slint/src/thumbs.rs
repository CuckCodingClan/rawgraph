//! Gallery thumbnails. A small worker pool decodes them in the background and hands raw RGBA to the UI.
//! The JPEG disk cache is shared with the egui app (same folder, key and codec settings): a hit is
//! decoded from the cache, a miss decodes the file's embedded preview (or a small proxy), then stores
//! it. Waiting jobs are taken visible-first: the rows on screen, then the nearest ones.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use rawgraph_engine::ImageProvider as _;
use rawgraph_project::ThumbCache;

pub const SIZE: u32 = 256;
/// Same as the egui app's `THUMB_CACHE_KEY`: size plus a version of the colour handling.
pub const CACHE_KEY: u32 = SIZE | (1 << 24);
/// JPEG quality of the thumbnails kept on disk.
pub const CACHE_QUALITY: u8 = 85;
/// Size budget of the thumbnail cache on disk (1 GiB).
pub const CACHE_BUDGET: u64 = 1 << 30;

pub type Rgba = (u32, u32, Vec<u8>);

#[derive(Clone, Debug)]
pub struct Job {
    /// Row of the gallery model.
    pub index: usize,
    /// `ImageId` of the row (checked on delivery: rows may have moved).
    pub id: u64,
    pub path: PathBuf,
    /// Content hash of the entry (the cache key); empty = not cacheable.
    pub hash: String,
}

pub enum Outcome {
    Ready(Rgba),
    Failed(String),
}

pub fn open_cache(dir: &std::path::Path) -> Option<Arc<ThumbCache>> {
    ThumbCache::new(dir, CACHE_BUDGET).map_err(|e| eprintln!("thumbnail cache: {e}")).ok().map(Arc::new)
}

/// JPEG bytes of an RGBA thumbnail; alpha is dropped.
pub fn encode_jpeg(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || rgba.len() != w as usize * h as usize * 4 {
        return None;
    }
    let rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, CACHE_QUALITY);
    enc.encode(&rgb, w, h, image::ExtendedColorType::Rgb8).ok()?;
    Some(out)
}

/// Decodes cached JPEG bytes; `None` for anything that is not a sane picture.
pub fn decode_jpeg(bytes: &[u8]) -> Option<Rgba> {
    let decoded = std::panic::catch_unwind(|| image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).ok()).ok().flatten()?;
    let rgba = decoded.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    (w > 0 && h > 0).then(|| (w, h, rgba.into_raw()))
}

/// The cache in front of `decode`: a usable hit wins, otherwise decode and store.
pub fn fetch(cache: Option<&ThumbCache>, hash: &str, decode: impl FnOnce() -> Result<Rgba, String>) -> Result<Rgba, String> {
    let Some(cache) = cache.filter(|_| !hash.is_empty()) else { return decode() };
    if let Some(t) = cache.get(hash, CACHE_KEY).as_deref().and_then(decode_jpeg) {
        return Ok(t);
    }
    let t = decode()?;
    if let Some(bytes) = encode_jpeg(t.0, t.1, &t.2) {
        // A full disk or a locked file only means the next start decodes again.
        let _ = cache.put(hash, CACHE_KEY, &bytes);
    }
    Ok(t)
}

/// Waiting jobs; `pop` returns the one closest to the visible rows (ties: lower row first).
#[derive(Default)]
pub struct Scheduler {
    pending: Vec<Job>,
    visible: Range<usize>,
}

impl Scheduler {
    /// Replaces the waiting jobs; the visible range is kept.
    pub fn replace(&mut self, jobs: Vec<Job>) {
        self.pending = jobs;
    }

    pub fn set_visible(&mut self, visible: Range<usize>) {
        self.visible = visible;
    }

    /// 0 for a visible row, else the number of rows to the visible range.
    fn distance(&self, index: usize) -> usize {
        if index < self.visible.start {
            self.visible.start - index
        } else if index >= self.visible.end {
            index + 1 - self.visible.end
        } else {
            0
        }
    }

    pub fn pop(&mut self) -> Option<Job> {
        let best = (0..self.pending.len()).min_by_key(|&i| (self.distance(self.pending[i].index), self.pending[i].index))?;
        Some(self.pending.swap_remove(best))
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.pending.len()
    }
}

struct State {
    sched: Scheduler,
    /// Bumped by `replace`; results of an older generation are dropped.
    epoch: u64,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

fn lock(s: &Shared) -> MutexGuard<'_, State> {
    s.state.lock().unwrap_or_else(PoisonError::into_inner)
}

pub type Decoder = Arc<dyn Fn(&Job) -> Result<Rgba, String> + Send + Sync>;
pub type Deliver = Arc<dyn Fn(Job, Outcome) + Send + Sync>;

pub struct Pool {
    shared: Arc<Shared>,
}

/// Half the cores (2..=6): the viewer keeps the rest.
pub fn worker_count() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(2, 6)
}

impl Pool {
    /// The real pool: files decoded by `rawgraph_io::load_thumbnail` behind the disk cache.
    pub fn new(cache: Option<Arc<ThumbCache>>, deliver: Deliver) -> Self {
        let decoder: Decoder = Arc::new(move |job| {
            fetch(cache.as_deref(), &job.hash, || rawgraph_io::load_thumbnail(&job.path, SIZE).map_err(|e| e.to_string()))
        });
        Self::with_decoder(worker_count(), decoder, deliver)
    }

    pub fn with_decoder(workers: usize, decode: Decoder, deliver: Deliver) -> Self {
        let shared = Arc::new(Shared { state: Mutex::new(State { sched: Scheduler::default(), epoch: 0, shutdown: false }), wake: Condvar::new() });
        for n in 0..workers.max(1) {
            let (shared, decode, deliver) = (shared.clone(), decode.clone(), deliver.clone());
            let _ = std::thread::Builder::new().name(format!("rawgraph-thumb-{n}")).spawn(move || worker(&shared, &*decode, &*deliver));
        }
        Self { shared }
    }

    /// Forgets everything queued (and ignores jobs in flight), queues `jobs`.
    pub fn replace(&self, jobs: Vec<Job>) {
        let mut s = lock(&self.shared);
        s.epoch += 1;
        s.sched.replace(jobs);
        self.shared.wake.notify_all();
    }

    /// The rows on screen changed: waiting jobs are re-prioritised.
    pub fn set_visible(&self, visible: Range<usize>) {
        lock(&self.shared).sched.set_visible(visible);
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        lock(&self.shared).shutdown = true;
        self.shared.wake.notify_all();
    }
}

fn worker(shared: &Shared, decode: &(dyn Fn(&Job) -> Result<Rgba, String> + Send + Sync), deliver: &(dyn Fn(Job, Outcome) + Send + Sync)) {
    loop {
        let (job, epoch) = {
            let mut s = lock(shared);
            loop {
                if s.shutdown {
                    return;
                }
                if let Some(job) = s.sched.pop() {
                    break (job, s.epoch);
                }
                s = shared.wake.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode(&job))) {
            Ok(Ok(t)) => Outcome::Ready(t),
            Ok(Err(e)) => Outcome::Failed(e),
            Err(_) => Outcome::Failed("decoder panicked".into()),
        };
        if lock(shared).epoch == epoch {
            deliver(job, outcome);
        }
    }
}

/// The project provider with small pictures: Source nodes decode at thumbnail size, everything else
/// (membership, metadata, live frames) is answered by the real provider.
struct SmallProvider(Arc<crate::provider::Provider>);

impl rawgraph_engine::ImageProvider for SmallProvider {
    fn image(&self, id: rawgraph_core::ImageId) -> Result<Arc<rawgraph_core::ImageBuf>, String> {
        // A live frame is already in memory (revision is non-zero for it).
        if self.0.revision(id) != 0 {
            return self.0.image(id);
        }
        let path = self.0.capture(id).and_then(|c| c.path).ok_or_else(|| format!("image {} is not part of the project", id.0))?;
        rawgraph_io::load(std::path::Path::new(&path), Some(SIZE)).map(|l| Arc::new(l.image)).map_err(|e| e.to_string())
    }
    fn revision(&self, id: rawgraph_core::ImageId) -> u64 {
        self.0.revision(id)
    }
    fn capture(&self, id: rawgraph_core::ImageId) -> Option<rawgraph_core::CaptureInfo> {
        self.0.capture(id)
    }
    fn images(&self) -> Vec<rawgraph_core::ImageId> {
        self.0.images()
    }
    fn full_size(&self, id: rawgraph_core::ImageId) -> Option<(u32, u32)> {
        self.0.full_size(id)
    }
}

/// Renders `images` through `graph` up to `node` at thumbnail size (CPU, small input) and hands
/// each result to `emit`. Stops early when `cancelled` says so. An image the node does not carry
/// (filtered out) is reported as an error: the tile then keeps the picture it has.
pub fn render_graph_thumbs(
    graph: &rawgraph_core::Graph,
    node: rawgraph_core::NodeId,
    images: &[rawgraph_core::ImageId],
    provider: Arc<crate::provider::Provider>,
    cancelled: &dyn Fn() -> bool,
    emit: &mut dyn FnMut(rawgraph_core::ImageId, Result<Rgba, String>),
) {
    use rawgraph_scopes::{DisplayTransform, ToneMap};
    let small = SmallProvider(provider);
    let mut eval = rawgraph_engine::Evaluator::new();
    for &id in images {
        if cancelled() {
            return;
        }
        let result = eval
            .eval_image(graph, node, id, &small, &rawgraph_engine::CancelToken::new())
            .map(|img| {
                let (_, rgba) = DisplayTransform { exposure_ev: 0.0, tone_map: ToneMap::Aces2 }.apply_with_rgba8(&img);
                (img.width(), img.height(), rgba)
            })
            .map_err(|e| e.to_string());
        emit(id, result);
    }
}

#[cfg(test)]
mod tests;
