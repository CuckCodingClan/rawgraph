//! A byte budget for picture decodes that run at the same time (#142).
//!
//! The thumbnail pool (up to 6 threads), the render worker, the neighbour prefetch, the idle preview
//! and the edited-tile service all decode pictures on their own threads. A decode of a big file needs
//! many times the file size (a 100 MP TIFF is 1.6 GB as float RGBA, a RAW without an embedded preview
//! about 20 bytes per pixel while it is developed), so a folder of big files made every thread hold
//! such a picture at once: on a machine whose GPU shares system memory that is tens of GB within
//! seconds. Every decode now asks the budget for an estimate of its need first and waits while the
//! decodes already running hold that much; a decode is always admitted when none is running, so one
//! huge picture still opens, alone.

use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

/// Bytes the decodes running together may need (estimated), unless `RAWGRAPH_DECODE_BUDGET_MB` says otherwise.
pub const DEFAULT_BUDGET: usize = 3 << 30;
/// No decode counts for less than this (small files still need working buffers).
const MIN_ESTIMATE: usize = 48 << 20;
/// Working bytes per file byte of a full decode (JPEG / RAW to float RGBA with its intermediates).
pub const LOAD_FACTOR: u64 = 24;
/// Working bytes per file byte of a thumbnail decode (usually only the embedded preview is read).
pub const THUMB_FACTOR: u64 = 8;

/// Estimated bytes of a decode of a `file_size` file at `factor` bytes per file byte, kept between
/// [`MIN_ESTIMATE`] and `limit` (a decode bigger than the budget is admitted alone, see [`Budget::acquire`]).
pub fn decode_estimate(file_size: u64, factor: u64, limit: usize) -> usize {
    let wanted = usize::try_from(file_size.saturating_mul(factor)).unwrap_or(usize::MAX);
    wanted.clamp(MIN_ESTIMATE, limit.max(MIN_ESTIMATE))
}

/// The budget in bytes from the text of `RAWGRAPH_DECODE_BUDGET_MB`: a number of at least 64, else the default.
pub fn budget_from_env(value: Option<&str>) -> usize {
    value.and_then(|s| s.trim().parse::<usize>().ok()).filter(|mb| *mb >= 64).map_or(DEFAULT_BUDGET, |mb| mb.saturating_mul(1 << 20))
}

/// Bytes and number of the decodes holding a permit.
type Held = (usize, usize);

pub struct Budget {
    limit: usize,
    held: Mutex<Held>,
    freed: Condvar,
}

/// Holds part of the budget until it is dropped.
pub struct Permit<'a> {
    budget: &'a Budget,
    bytes: usize,
}

impl Budget {
    pub fn new(limit: usize) -> Self {
        Self { limit, held: Mutex::new((0, 0)), freed: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Waits until `bytes` fit next to the permits held (at once when none is held), then takes them.
    pub fn acquire(&self, bytes: usize) -> Permit<'_> {
        let bytes = bytes.min(self.limit);
        let mut held = self.lock();
        while held.1 > 0 && held.0.saturating_add(bytes) > self.limit {
            held = self.freed.wait(held).unwrap_or_else(PoisonError::into_inner);
        }
        held.0 += bytes;
        held.1 += 1;
        Permit { budget: self, bytes }
    }

    /// (bytes, decodes) holding a permit right now.
    pub fn in_flight(&self) -> (usize, usize) {
        *self.lock()
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut held = self.budget.lock();
        held.0 = held.0.saturating_sub(self.bytes);
        held.1 = held.1.saturating_sub(1);
        drop(held);
        self.budget.freed.notify_all();
    }
}

/// The budget of the process.
pub fn global() -> &'static Budget {
    static BUDGET: OnceLock<Budget> = OnceLock::new();
    BUDGET.get_or_init(|| Budget::new(budget_from_env(std::env::var("RAWGRAPH_DECODE_BUDGET_MB").ok().as_deref())))
}

/// A permit of the process budget for a decode of `path` at `factor` (see [`LOAD_FACTOR`]).
pub fn permit_for(path: &Path, factor: u64) -> Permit<'static> {
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    global().acquire(decode_estimate(size, factor, global().limit()))
}

/// `rawgraph_io::load` under the process budget: every decode of the viewer, the prefetch, the idle
/// preview and the edited tiles goes through here.
pub fn load(path: &Path, max_dim: Option<u32>) -> Result<rawgraph_io::Loaded, rawgraph_io::IoError> {
    let _permit = permit_for(path, LOAD_FACTOR);
    rawgraph_io::load(path, max_dim)
}

/// `rawgraph_io::load_with_capture` under the process budget: the decode whose `capture` is the complete
/// metadata record (white balance, baseline, camera angles, size) from the same file open (#148). Used by
/// the viewer's proxy decodes and the content analysis, so neither needs a second metadata read.
pub fn load_with_capture(path: &Path, max_dim: Option<u32>) -> Result<rawgraph_io::Loaded, rawgraph_io::IoError> {
    let _permit = permit_for(path, LOAD_FACTOR);
    rawgraph_io::load_with_capture(path, max_dim)
}

/// `rawgraph_io::load_thumbnail_in` under the process budget. A RAW file normally only has its embedded
/// preview read ([`THUMB_FACTOR`]); a JPEG / PNG / TIFF is decoded in full before it is shrunk.
pub fn load_thumbnail(path: &Path, max_dim: u32, space: rawgraph_core::OutputSpace) -> Result<(u32, u32, Vec<u8>), rawgraph_io::IoError> {
    let factor = if rawgraph_io::source_kind(path) == Some(rawgraph_io::SourceKind::Raw) { THUMB_FACTOR } else { LOAD_FACTOR };
    let _permit = permit_for(path, factor);
    rawgraph_io::load_thumbnail_in(path, max_dim, space)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn estimates_are_bounded_and_never_overflow() {
        let limit = 1 << 30;
        assert_eq!(decode_estimate(0, LOAD_FACTOR, limit), MIN_ESTIMATE, "tiny and unknown files still count");
        assert_eq!(decode_estimate(10 << 20, 8, limit), 80 << 20);
        assert_eq!(decode_estimate(u64::MAX, u64::MAX, limit), limit, "capped at the budget");
        assert_eq!(decode_estimate(1 << 40, 24, usize::MAX), 24 << 40, "a big estimate under a huge limit is kept");
        assert_eq!(decode_estimate(5, 8, 0), MIN_ESTIMATE, "a zero limit does not panic the clamp");
    }

    #[test]
    fn the_budget_setting_is_parsed_with_a_floor() {
        assert_eq!(budget_from_env(None), DEFAULT_BUDGET);
        assert_eq!(budget_from_env(Some("512")), 512 << 20);
        assert_eq!(budget_from_env(Some(" 2048 ")), 2048 << 20);
        for bad in ["", "abc", "-1", "10", "0"] {
            assert_eq!(budget_from_env(Some(bad)), DEFAULT_BUDGET, "{bad:?}");
        }
    }

    #[test]
    fn an_oversized_decode_runs_alone_and_others_wait_for_it() {
        let budget = Arc::new(Budget::new(100));
        let big = budget.acquire(1000);
        assert_eq!(budget.in_flight(), (100, 1), "admitted although it is bigger than the budget, counted as the whole budget");
        let (tx, rx) = channel();
        let other = {
            let budget = budget.clone();
            std::thread::spawn(move || {
                let _p = budget.acquire(10);
                tx.send(()).unwrap();
            })
        };
        assert!(rx.recv_timeout(Duration::from_millis(150)).is_err(), "no room while the big one runs");
        drop(big);
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "admitted once it is gone");
        other.join().unwrap();
        assert_eq!(budget.in_flight(), (0, 0));
    }

    #[test]
    fn small_decodes_share_the_budget() {
        let budget = Budget::new(100);
        let a = budget.acquire(40);
        let b = budget.acquire(40);
        assert_eq!(budget.in_flight(), (80, 2));
        drop(a);
        let c = budget.acquire(60);
        assert_eq!(budget.in_flight(), (100, 2));
        drop((b, c));
        assert_eq!(budget.in_flight(), (0, 0));
    }
}
