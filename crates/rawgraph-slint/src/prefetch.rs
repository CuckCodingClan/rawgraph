//! Background prefetch of the neighbours of the shown image: their proxies are decoded into the
//! provider cache, so stepping with the arrow keys finds the decode done. The newest request
//! replaces an older one between two decodes, and the thread waits while the foreground render
//! is busy (it must never slow down the picture the user is waiting for).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rawgraph_core::ImageId;

use crate::provider::Provider;

/// True while the foreground renderer is making a picture (see `Renderer::busy_probe`).
pub type Busy = Arc<dyn Fn() -> bool + Send + Sync>;

/// How many images on each side of the shown one are decoded ahead.
pub const RADIUS: usize = 2;

/// Longest a background thread waits for the foreground to finish (a stuck render must not starve it forever).
const MAX_WAIT: Duration = Duration::from_secs(20);

/// The `radius` images on each side of `current` in gallery order, nearest first, next before previous:
/// `[+1, -1, +2, -2]`. Empty when `current` is not in `rows`.
pub fn neighbours(rows: &[ImageId], current: ImageId, radius: usize) -> Vec<ImageId> {
    let Some(at) = rows.iter().position(|id| *id == current) else { return Vec::new() };
    let mut out = Vec::new();
    for d in 1..=radius {
        if let Some(next) = rows.get(at + d) {
            out.push(*next);
        }
        if let Some(prev) = at.checked_sub(d).and_then(|i| rows.get(i)) {
            out.push(*prev);
        }
    }
    out
}

/// Sleeps while `busy()` holds, at most `MAX_WAIT`; `stop` ends the wait early.
pub fn wait_while_busy(busy: &Busy, stop: impl Fn() -> bool) {
    let started = Instant::now();
    while busy() && !stop() && started.elapsed() < MAX_WAIT {
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub struct Prefetcher {
    tx: Sender<(u64, Vec<ImageId>)>,
    generation: Arc<AtomicU64>,
    /// Epoch and list of the newest request (the same pair again does nothing).
    last: Mutex<(u64, Vec<ImageId>)>,
}

impl Prefetcher {
    pub fn new(provider: Arc<Provider>, busy: Busy) -> Self {
        let (tx, rx) = channel::<(u64, Vec<ImageId>)>();
        let generation = Arc::new(AtomicU64::new(0));
        let g = generation.clone();
        let _ = std::thread::Builder::new().name("rawgraph-prefetch".into()).spawn(move || {
            crate::idle_preview::lower_priority();
            while let Ok(mut job) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    job = newer;
                }
                let (mine, ids) = job;
                for id in ids {
                    // A newer request replaces this one between decodes.
                    wait_while_busy(&busy, || g.load(Ordering::SeqCst) != mine);
                    if g.load(Ordering::SeqCst) != mine {
                        break;
                    }
                    provider.prefetch(id);
                }
            }
        });
        Self { tx, generation, last: Mutex::new((0, Vec::new())) }
    }

    /// Asks for `ids` (most useful first) to be decoded into the cache. The same `epoch` and list again
    /// does nothing; a new `epoch` (the provider's revision moved: its cache was cleared) goes through.
    pub fn request(&self, epoch: u64, ids: Vec<ImageId>) {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if last.0 == epoch && last.1 == ids {
            return;
        }
        *last = (epoch, ids.clone());
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.tx.send((generation, ids));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn ids(v: &[u64]) -> Vec<ImageId> {
        v.iter().map(|n| ImageId(*n)).collect()
    }

    fn jpeg(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        image::RgbImage::from_pixel(64, 48, image::Rgb([90, 120, 150])).save_with_format(&path, image::ImageFormat::Jpeg).unwrap();
        path
    }

    fn wait_for(what: impl Fn() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) && !what() {
            std::thread::sleep(Duration::from_millis(20));
        }
        what()
    }

    #[test]
    fn neighbours_are_next_then_previous_nearest_first() {
        let rows = ids(&[1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(neighbours(&rows, ImageId(4), 2), ids(&[5, 3, 6, 2]));
        assert_eq!(neighbours(&rows, ImageId(1), 2), ids(&[2, 3]), "no previous at the start");
        assert_eq!(neighbours(&rows, ImageId(7), 2), ids(&[6, 5]), "no next at the end");
        assert!(neighbours(&rows, ImageId(99), 2).is_empty(), "the shown image is not in the list");
        assert!(neighbours(&[], ImageId(1), 2).is_empty());
    }

    #[test]
    fn prefetch_fills_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(Provider::default());
        provider.add_path_for_test(ImageId(1), jpeg(dir.path(), "a.jpg"));
        provider.add_path_for_test(ImageId(2), jpeg(dir.path(), "b.jpg"));
        let p = Prefetcher::new(provider.clone(), Arc::new(|| false));
        p.request(0, ids(&[2, 1]));
        assert!(wait_for(|| provider.is_cached(ImageId(1)) && provider.is_cached(ImageId(2))));
    }

    #[test]
    fn prefetch_waits_while_the_foreground_is_busy() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(Provider::default());
        provider.add_path_for_test(ImageId(1), jpeg(dir.path(), "a.jpg"));
        let busy = Arc::new(AtomicBool::new(true));
        let flag = busy.clone();
        let p = Prefetcher::new(provider.clone(), Arc::new(move || flag.load(Ordering::SeqCst)));
        p.request(0, ids(&[1]));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!provider.is_cached(ImageId(1)), "nothing is decoded while the viewer renders");
        busy.store(false, Ordering::SeqCst);
        assert!(wait_for(|| provider.is_cached(ImageId(1))));
    }

    #[test]
    fn a_newer_request_replaces_the_waiting_one() {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(Provider::default());
        provider.add_path_for_test(ImageId(1), jpeg(dir.path(), "a.jpg"));
        provider.add_path_for_test(ImageId(2), jpeg(dir.path(), "b.jpg"));
        let busy = Arc::new(AtomicBool::new(true));
        let flag = busy.clone();
        let p = Prefetcher::new(provider.clone(), Arc::new(move || flag.load(Ordering::SeqCst)));
        p.request(0, ids(&[1]));
        std::thread::sleep(Duration::from_millis(100));
        p.request(0, ids(&[2]));
        p.request(0, ids(&[2])); // the same request again is dropped
        busy.store(false, Ordering::SeqCst);
        assert!(wait_for(|| provider.is_cached(ImageId(2))));
        assert!(!provider.is_cached(ImageId(1)), "the replaced request never ran");
    }
}
