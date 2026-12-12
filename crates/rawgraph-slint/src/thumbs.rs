//! Gallery thumbnails. A small worker pool decodes them in the background and hands raw RGBA to the UI.
//! JPEG disk cache in `<data dir>/cache/thumbs` (files of the former egui frontend stay valid): a hit is
//! decoded from the cache, a miss decodes the file's embedded preview (or a small proxy), then stores
//! it. Waiting jobs are taken visible-first: the rows on screen, then the nearest ones.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use rawgraph_project::ThumbCache;

pub const SIZE: u32 = 256;
/// Colour space of the cached and retained thumbnail pixels (8-bit). Rec. 2020 contains sRGB,
/// Display P3 and Adobe RGB, so no monitor's gamut is clipped in the cache; each tile is converted
/// to the monitor when it is shown.
pub const THUMB_SPACE: rawgraph_core::OutputSpace = rawgraph_core::OutputSpace::Rec2020;
/// Rec. 2020 cache entries use their own key (1 = the old sRGB entries, 2 = the short-lived P3 ones).
pub const CACHE_KEY: u32 = SIZE | (3 << 24);
/// JPEG quality of the thumbnails kept on disk.
pub const CACHE_QUALITY: u8 = 85;
/// Size budget of the thumbnail cache on disk (1 GiB).
pub const CACHE_BUDGET: u64 = 1 << 30;

pub type Rgba = (u32, u32, Vec<u8>);

thread_local! {
    static DISPLAY: std::cell::RefCell<rawgraph_core::color::DisplayProfile> = std::cell::RefCell::new(rawgraph_core::color::DisplayProfile::srgb());
    static TILES: std::cell::RefCell<std::collections::HashMap<u64, Rgba>> = std::cell::RefCell::new(std::collections::HashMap::new());
    /// Graph signature (`edited_thumbs::signature`) of the tiles that show an edited render, by image id.
    /// A camera-preview result of the pool never replaces such a tile.
    static EDITED: std::cell::RefCell<std::collections::HashMap<u64, u64>> = std::cell::RefCell::new(std::collections::HashMap::new());
    static RECOLOUR: slint::Timer = slint::Timer::default();
    static WINDOW: std::cell::RefCell<Option<slint::Weak<crate::MainWindow>>> = const { std::cell::RefCell::new(None) };
}

/// Bind thumbnail recolouring to the gallery window (UI thread only).
pub fn set_window(window: slint::Weak<crate::MainWindow>) {
    WINDOW.with(|w| *w.borrow_mut() = Some(window));
}

/// Tiles recoloured per timer tick (a few ms of work, the window stays responsive).
const RECOLOUR_CHUNK: usize = 16;

/// True when `new` differs from the profile the tiles were last coloured with.
fn profile_changed(current: &rawgraph_core::color::DisplayProfile, new: &rawgraph_core::color::DisplayProfile) -> bool {
    current != new
}

/// Replace the monitor transform and recolour retained gallery tiles from their original Rec. 2020
/// bytes. The same profile again (the watcher reports once at start) does nothing; a change is
/// applied a chunk of tiles per timer tick instead of freezing the UI for thousands of tiles. A
/// newer change restarts the pass.
pub fn set_display_profile(p: rawgraph_core::color::DisplayProfile) {
    let changed = DISPLAY.with(|v| {
        let changed = profile_changed(&v.borrow(), &p);
        if changed { *v.borrow_mut() = p; }
        changed
    });
    if !changed { return; }
    let Some(weak) = WINDOW.with(|w| w.borrow().clone()) else { return };
    let mut next = 0usize;
    RECOLOUR.with(|timer| {
        timer.stop();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(4), move || {
            let Some(ui) = weak.upgrade() else { RECOLOUR.with(slint::Timer::stop); return };
            use slint::Model;
            let gallery = ui.get_gallery();
            let end = (next + RECOLOUR_CHUNK).min(gallery.row_count());
            for i in next..end {
                if let Some(mut row) = gallery.row_data(i) {
                    if let Some(image) = TILES.with(|tiles| tiles.borrow().get(&(row.id as u64)).map(image)) {
                        row.thumb = image;
                        gallery.set_row_data(i, row);
                    }
                }
            }
            next = end;
            if next >= gallery.row_count() { RECOLOUR.with(slint::Timer::stop); }
        });
    });
}

fn image(rgba: &Rgba) -> slint::Image {
    let (w, h, bytes) = rgba;
    let mut converted = bytes.clone();
    DISPLAY.with(|p| p.borrow().convert_space8(&mut converted, THUMB_SPACE));
    slint::Image::from_rgba8(slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&converted, *w, *h))
}

/// A thumbnail as a Slint image in the current display profile (previews of the project manager).
pub fn display_image(rgba: &Rgba) -> slint::Image {
    image(rgba)
}

/// Keep source bytes so monitor changes never repeatedly quantise a converted tile.
pub fn tile_image(id: u64, rgba: &Rgba) -> slint::Image {
    TILES.with(|tiles| { tiles.borrow_mut().insert(id, rgba.clone()); });
    image(rgba)
}

/// Rebuild a retained tile in the current display profile without decoding it again.
pub fn retained_image(id: u64) -> Option<slint::Image> {
    TILES.with(|tiles| tiles.borrow().get(&id).map(image))
}

pub fn has_tile(id: u64) -> bool {
    TILES.with(|tiles| tiles.borrow().contains_key(&id))
}

/// (retained gallery tiles, their bytes): `RAWGRAPH_DEBUG_MEM`. UI thread only.
pub fn tile_stats() -> (usize, usize) {
    TILES.with(|tiles| {
        let tiles = tiles.borrow();
        (tiles.len(), tiles.values().map(|t| t.2.len()).sum())
    })
}

/// Keep an edited render (made for graph signature `sig`) as the tile of `id`.
pub fn edited_tile_image(id: u64, sig: u64, rgba: &Rgba) -> slint::Image {
    EDITED.with(|e| { e.borrow_mut().insert(id, sig); });
    tile_image(id, rgba)
}

/// True when the tile of `id` shows an edited render (the camera preview must not replace it).
pub fn is_edited(id: u64) -> bool {
    EDITED.with(|e| e.borrow().contains_key(&id))
}

/// Signature of every edited tile on screen (the truth the background service plans against).
pub fn edited_signatures() -> std::collections::HashMap<u64, u64> {
    EDITED.with(|e| e.borrow().clone())
}

/// Bound the retained bytes to the current gallery.
pub fn retain_tiles(ids: &std::collections::HashSet<u64>) {
    TILES.with(|tiles| tiles.borrow_mut().retain(|id, _| ids.contains(id)));
    EDITED.with(|e| e.borrow_mut().retain(|id, _| ids.contains(id)));
}

pub fn invalidate_tiles(ids: &[rawgraph_core::ImageId]) {
    TILES.with(|tiles| {
        let mut tiles = tiles.borrow_mut();
        for id in ids { tiles.remove(&id.0); }
    });
    EDITED.with(|e| {
        let mut e = e.borrow_mut();
        for id in ids { e.remove(&id.0); }
    });
}

pub fn clear_tiles() {
    TILES.with(|tiles| tiles.borrow_mut().clear());
    EDITED.with(|e| e.borrow_mut().clear());
}

#[derive(Clone, Debug)]
pub struct Job {
    /// Row of the gallery model.
    pub index: usize,
    /// `ImageId` of the row (checked on delivery: rows may have moved).
    pub id: u64,
    pub path: PathBuf,
    /// Content hash of the entry (the cache key); empty = not cacheable.
    pub hash: String,
    /// Project generation the job was made for (`main::Ctx::project_gen`); a result of another one is dropped.
    pub project: u64,
}

/// Whether a result made for `tag` may still be shown: nothing newer than `tag` happened (`now` is
/// the counter that was bumped by the newer event).
pub fn is_current(tag: u64, now: &AtomicU64) -> bool {
    now.load(Ordering::SeqCst) == tag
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
            fetch(cache.as_deref(), &job.hash, || crate::mem_guard::load_thumbnail(&job.path, SIZE, THUMB_SPACE).map_err(|e| e.to_string()))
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

    /// Jobs waiting for a worker (`RAWGRAPH_DEBUG_MEM`).
    pub fn queued(&self) -> usize {
        lock(&self.shared).sched.pending.len()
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
pub(crate) struct SmallProvider(pub(crate) Arc<crate::provider::Provider>);

impl rawgraph_engine::ImageProvider for SmallProvider {
    fn image(&self, id: rawgraph_core::ImageId) -> Result<Arc<rawgraph_core::ImageBuf>, String> {
        // A live frame is already in memory (revision is non-zero for it).
        if self.0.revision(id) & (1 << 63) != 0 {
            return self.0.image(id);
        }
        let (path, generation) = self.0.path_and_generation(id).ok_or_else(|| format!("image {} is not part of the project", id.0))?;
        let loaded = crate::mem_guard::load(&path, Some(SIZE)).map_err(|e| e.to_string())?;
        // The upright size of the file is known now (Source geometry, crops and lens math need it).
        self.0.note_full_size(id, generation, loaded.full_size);
        self.0.note_decoded_size(id, generation, SIZE, (loaded.image.width(), loaded.image.height()));
        Ok(Arc::new(loaded.image))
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
    fn lens_profile(&self, id: rawgraph_core::ImageId) -> Option<rawgraph_core::LensProfile> {
        self.0.lens_profile(id)
    }
    fn proxy_size(&self, id: rawgraph_core::ImageId) -> Option<(u32, u32)> {
        if self.0.revision(id) & (1 << 63) != 0 {
            return rawgraph_engine::ImageProvider::proxy_size(&*self.0, id);
        }
        self.0.decoded_size(id, SIZE)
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
    // One query memo for the whole run: sequence plans and captures are worked out once, not per image.
    let query = eval.shared_query(&small);
    for &id in images {
        if cancelled() {
            return;
        }
        let result = eval
            .eval_image_shared(graph, node, id, &small, &rawgraph_engine::CancelToken::new(), &query)
            .map(|img| {
                let (_, mut rgba) = DisplayTransform { exposure_ev: 0.0, tone_map: ToneMap::Aces2 }.apply_with_rgba8(&img);
                rawgraph_io::srgb8_to_space(&mut rgba, THUMB_SPACE);
                (img.width(), img.height(), rgba)
            })
            .map_err(|e| e.to_string());
        emit(id, result);
    }
}

#[cfg(test)]
mod tests;
