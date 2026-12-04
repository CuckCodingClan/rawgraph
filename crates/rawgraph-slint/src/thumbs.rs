//! Gallery thumbnails: produced on one background thread, delivered to the UI as raw RGBA.
//! The JPEG disk cache is shared with the egui app (same folder, key and codec settings): a hit is
//! decoded from the cache, a miss decodes the file's embedded preview (or a small proxy) and
//! stores it.

use std::path::PathBuf;
use std::sync::Arc;

use rawgraph_project::ThumbCache;

pub const SIZE: u32 = 256;
/// Same as the egui app's `THUMB_CACHE_KEY`: size plus a version of the colour handling.
pub const CACHE_KEY: u32 = SIZE | (1 << 24);
/// JPEG quality of the thumbnails kept on disk.
pub const CACHE_QUALITY: u8 = 85;
/// Size budget of the thumbnail cache on disk (1 GiB).
pub const CACHE_BUDGET: u64 = 1 << 30;

pub struct Job {
    pub index: usize,
    pub path: PathBuf,
    /// Content hash of the entry (the cache key); empty = not cacheable.
    pub hash: String,
}

pub fn open_cache(dir: &std::path::Path) -> Option<Arc<ThumbCache>> {
    ThumbCache::new(dir, CACHE_BUDGET).map_err(|e| eprintln!("thumbnail cache: {e}")).ok().map(Arc::new)
}

type Rgba = (u32, u32, Vec<u8>);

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
pub fn fetch(cache: Option<&ThumbCache>, hash: &str, decode: impl FnOnce() -> Option<Rgba>) -> Option<Rgba> {
    let Some(cache) = cache.filter(|_| !hash.is_empty()) else { return decode() };
    if let Some(t) = cache.get(hash, CACHE_KEY).as_deref().and_then(decode_jpeg) {
        return Some(t);
    }
    let t = decode()?;
    if let Some(bytes) = encode_jpeg(t.0, t.1, &t.2) {
        // A full disk or a locked file only means the next start decodes again.
        let _ = cache.put(hash, CACHE_KEY, &bytes);
    }
    Some(t)
}

/// Runs the jobs in order; `done` gets (index, width, height, rgba) per photo.
/// `stale` is polled before each job so a project switch or a new filter stops the old queue.
pub fn load(jobs: Vec<Job>, cache: Option<Arc<ThumbCache>>, stale: impl Fn() -> bool + Send + 'static, done: impl Fn(usize, u32, u32, Vec<u8>) + Send + 'static) {
    std::thread::Builder::new()
        .name("rawgraph-thumbs".into())
        .spawn(move || {
            for job in jobs {
                if stale() {
                    return;
                }
                let t = fetch(cache.as_deref(), &job.hash, || rawgraph_io::load_thumbnail(&job.path, SIZE).ok());
                if let Some((w, h, rgba)) = t {
                    done(job.index, w, h, rgba);
                }
            }
        })
        .expect("spawn thumbnail thread");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rawgraph-slint-thumbs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn jpeg_round_trip_keeps_size() {
        let rgba: Vec<u8> = (0..16 * 8).flat_map(|i| [(i % 256) as u8, 100, 50, 255]).collect();
        let bytes = encode_jpeg(16, 8, &rgba).unwrap();
        let (w, h, back) = decode_jpeg(&bytes).unwrap();
        assert_eq!((w, h, back.len()), (16, 8, 16 * 8 * 4));
        assert!(encode_jpeg(16, 8, &rgba[..10]).is_none());
        assert!(decode_jpeg(b"not a jpeg").is_none());
    }

    #[test]
    fn fetch_stores_on_miss_and_serves_the_hit() {
        let dir = scratch("fetch");
        let cache = ThumbCache::new(&dir, CACHE_BUDGET).unwrap();
        let rgba = vec![90u8; 8 * 8 * 4];
        let first = fetch(Some(&cache), "abc123", || Some((8, 8, rgba.clone()))).unwrap();
        assert_eq!((first.0, first.1), (8, 8));
        // Second call must not decode.
        let second = fetch(Some(&cache), "abc123", || panic!("served from the cache")).unwrap();
        assert_eq!((second.0, second.1), (8, 8));
        // No hash: no cache involved.
        assert!(fetch(Some(&cache), "", || None).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
