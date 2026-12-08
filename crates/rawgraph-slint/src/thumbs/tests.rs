use std::sync::mpsc::channel;
use std::time::Duration;

use super::*;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rawgraph-slint-thumbs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn job(index: usize) -> Job {
    Job { index, id: index as u64 + 1, path: PathBuf::from(format!("/x/{index}.nef")), hash: String::new(), project: 0 }
}

#[test]
fn retained_tiles_survive_reordering_and_drop_removed_ids() {
    clear_tiles();
    let _ = tile_image(1, &(1, 1, vec![10, 20, 30, 255]));
    let _ = tile_image(2, &(1, 1, vec![40, 50, 60, 255]));
    retain_tiles(&std::collections::HashSet::from([2, 3]));
    assert!(!has_tile(1));
    assert!(has_tile(2));
    assert!(retained_image(2).is_some());
    assert!(!has_tile(3));
    clear_tiles();
}

#[test]
fn rec2020_cache_never_reuses_older_entries() {
    assert_eq!(THUMB_SPACE, rawgraph_core::OutputSpace::Rec2020);
    assert_ne!(CACHE_KEY, SIZE | (1 << 24), "sRGB entries");
    assert_ne!(CACHE_KEY, SIZE | (2 << 24), "Display P3 entries");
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
fn cache_miss_generates_and_stores_then_hit_serves() {
    let dir = scratch("fetch");
    let cache = ThumbCache::new(&dir, CACHE_BUDGET).unwrap();
    let rgba = vec![90u8; 8 * 8 * 4];
    let first = fetch(Some(&cache), "abc123", || Ok((8, 8, rgba.clone()))).unwrap();
    assert_eq!((first.0, first.1), (8, 8));
    assert!(cache.get("abc123", CACHE_KEY).is_some(), "the miss was written to the shared cache");
    let second = fetch(Some(&cache), "abc123", || panic!("served from the cache")).unwrap();
    assert_eq!((second.0, second.1), (8, 8));
    // No hash: no cache involved, decoding errors pass through.
    assert!(fetch(Some(&cache), "", || Err("no".into())).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_corrupt_cache_entry_is_regenerated() {
    let dir = scratch("corrupt");
    let cache = ThumbCache::new(&dir, CACHE_BUDGET).unwrap();
    cache.put("beef01", CACHE_KEY, b"garbage").unwrap();
    let t = fetch(Some(&cache), "beef01", || Ok((4, 4, vec![200u8; 64]))).unwrap();
    assert_eq!((t.0, t.1), (4, 4));
    assert!(cache.get("beef01", CACHE_KEY).as_deref().and_then(decode_jpeg).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scheduler_takes_visible_rows_first_then_the_nearest() {
    let mut s = Scheduler::default();
    s.set_visible(10..13);
    s.replace((0..20).map(job).collect());
    let order: Vec<usize> = std::iter::from_fn(|| s.pop()).map(|j| j.index).take(7).collect();
    assert_eq!(order, vec![10, 11, 12, 9, 13, 8, 14]);
    assert_eq!(s.len(), 13);
}

#[test]
fn scheduler_follows_a_scroll() {
    let mut s = Scheduler::default();
    s.set_visible(0..2);
    s.replace((0..10).map(job).collect());
    assert_eq!(s.pop().unwrap().index, 0);
    s.set_visible(8..10);
    assert_eq!(s.pop().unwrap().index, 8);
    assert_eq!(s.pop().unwrap().index, 9);
    assert_eq!(s.pop().unwrap().index, 7);
}

#[test]
fn pool_generates_every_queued_job_visible_first() {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let decode: Decoder = Arc::new(|j| if j.index == 3 { Err("broken".into()) } else { Ok((2, 2, vec![j.index as u8; 16])) });
    let deliver: Deliver = Arc::new(move |j, o| {
        let _ = tx.lock().unwrap().send((j.index, matches!(o, Outcome::Ready(_))));
    });
    let pool = Pool::with_decoder(1, decode, deliver);
    pool.set_visible(4..6);
    pool.replace((0..6).map(job).collect());
    let mut got: Vec<(usize, bool)> = (0..6).map(|_| rx.recv_timeout(Duration::from_secs(5)).expect("a result")).collect();
    // One worker: strictly the scheduler's order.
    assert_eq!(got.iter().map(|g| g.0).take(3).collect::<Vec<_>>(), vec![4, 5, 3]);
    got.sort();
    assert_eq!(got, vec![(0, true), (1, true), (2, true), (3, false), (4, true), (5, true)]);
}

#[test]
fn a_replaced_queue_drops_stale_results() {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let g2 = gate.clone();
    let decode: Decoder = Arc::new(move |j| {
        if j.index == 0 {
            let (m, c) = &*g2;
            let mut open = m.lock().unwrap();
            while !*open {
                open = c.wait(open).unwrap();
            }
        }
        Ok((1, 1, vec![0; 4]))
    });
    let deliver: Deliver = Arc::new(move |j, _| {
        let _ = tx.lock().unwrap().send(j.index);
    });
    let pool = Pool::with_decoder(1, decode, deliver);
    pool.replace(vec![job(0)]);
    std::thread::sleep(Duration::from_millis(100));
    pool.replace(vec![job(7)]);
    {
        let (m, c) = &*gate;
        *m.lock().unwrap() = true;
        c.notify_all();
    }
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 7, "the result of the old generation is dropped");
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn only_a_different_display_profile_recolours_the_tiles() {
    use rawgraph_core::color::DisplayProfile;
    let srgb = DisplayProfile::srgb();
    assert!(!profile_changed(&srgb, &DisplayProfile::srgb()), "the watcher's first report of the same profile is a no-op");
    let mut p3 = DisplayProfile::srgb();
    p3.name = "P3".into();
    p3.matrix[0][1] = 0.1;
    assert!(profile_changed(&srgb, &p3));
}

#[test]
fn an_edited_tile_blocks_the_camera_preview_until_it_is_invalidated() {
    clear_tiles();
    assert!(!is_edited(5));
    let _ = edited_tile_image(5, 77, &(1, 1, vec![1, 2, 3, 255]));
    assert!(is_edited(5) && has_tile(5));
    assert_eq!(edited_signatures().get(&5), Some(&77));
    retain_tiles(&std::collections::HashSet::from([6]));
    assert!(!is_edited(5), "a row that left the gallery forgets its edited state");
    let _ = edited_tile_image(7, 1, &(1, 1, vec![1, 2, 3, 255]));
    invalidate_tiles(&[rawgraph_core::ImageId(7)]);
    assert!(!is_edited(7) && !has_tile(7));
    clear_tiles();
}

#[test]
fn a_result_of_an_older_epoch_or_project_is_not_current() {
    let now = AtomicU64::new(3);
    assert!(is_current(3, &now));
    now.fetch_add(1, Ordering::SeqCst);
    assert!(!is_current(3, &now), "a project switch or newer batch drops the late tile");
}
