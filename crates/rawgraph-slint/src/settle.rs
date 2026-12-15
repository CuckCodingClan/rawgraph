//! Files still being written (a copy from a card or over the network, #149): such a file is listed at once
//! (a pending tile), but its header and content are read only once its size and modification time stayed
//! the same for [`Settle::quiet`] (1.5 s). A file whose modification time is that old when it is first seen
//! (the files of a folder that is not being copied into) is ready at once, so a scan of an existing folder
//! is not delayed. Explorer may set the full size before the data arrives, so the time decides as much as the
//! size; a copy that keeps the source's time sets it only at the end, which counts as one more change.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rawgraph_project::staged::FileStamp;

/// How long size and time must stay unchanged.
pub const QUIET: Duration = Duration::from_millis(1500);
/// Files seen changing but not looked at again for this long are forgotten.
const FORGET_AFTER: Duration = Duration::from_secs(3600);

/// Milliseconds since the Unix epoch, like the catalog's modification times.
pub fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}

/// Whether a file's stamp is older than `quiet` at `now_ms`. A time in the future (another machine's clock)
/// is not old; such a file waits until it was seen unchanged for `quiet`.
fn old(stamp: FileStamp, now_ms: i64, quiet: Duration) -> bool {
    let quiet_ms = i64::try_from(quiet.as_millis()).unwrap_or(i64::MAX);
    stamp.mtime_ms.is_none_or(|m| m <= now_ms.saturating_sub(quiet_ms))
}

/// The settle check (owned by the folder sync thread; see the module documentation).
pub struct Settle {
    quiet: Duration,
    /// Files seen with a recent or changing stamp: the stamp and since when it is unchanged.
    seen: HashMap<PathBuf, (FileStamp, Instant)>,
}

impl Default for Settle {
    fn default() -> Self {
        Self::with_quiet(QUIET)
    }
}

impl Settle {
    pub fn with_quiet(quiet: Duration) -> Self {
        Self { quiet, seen: HashMap::new() }
    }

    pub fn quiet(&self) -> Duration {
        self.quiet
    }

    /// Whether `path`, seen now with `stamp`, may be read. A file not ready is remembered: it is ready once a
    /// later look finds the same stamp `quiet` after the first look that found it.
    pub fn ready(&mut self, path: &Path, stamp: FileStamp, now: Instant, now_ms: i64) -> bool {
        if self.quiet.is_zero() {
            return true;
        }
        match self.seen.get(path).copied() {
            Some((s, since)) if s == stamp => {
                let ready = now.duration_since(since) >= self.quiet;
                if ready {
                    self.seen.remove(path);
                }
                ready
            }
            Some(_) => {
                self.seen.insert(path.to_path_buf(), (stamp, now));
                false
            }
            None if old(stamp, now_ms, self.quiet) => true,
            None => {
                self.seen.insert(path.to_path_buf(), (stamp, now));
                false
            }
        }
    }

    /// Forgets files not seen settle for a long time (deleted while being written).
    pub fn prune(&mut self, now: Instant) {
        self.seen.retain(|_, (_, since)| now.duration_since(*since) < FORGET_AFTER);
    }
}

/// Whether a file whose read just failed is still being written: its size or time differs from what the
/// listing saw (`listed`), or it was modified within `quiet` of now. A time far in the future (another
/// machine's clock) does not count: the settle check already saw such a file unchanged, so the failure stands
/// rather than being retried until that clock is reached. A file that is gone is not being written either.
pub fn still_written(path: &Path, listed: FileStamp, quiet: Duration) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    let mtime_ms = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).and_then(|d| i64::try_from(d.as_millis()).ok());
    let now = FileStamp { size: meta.len(), mtime_ms };
    let now_ms = now_ms();
    let quiet_ms = i64::try_from(quiet.as_millis()).unwrap_or(i64::MAX);
    // Written within `quiet` of now, in either direction (timestamps of a share may run a little ahead).
    let young = mtime_ms.is_some_and(|m| m.abs_diff(now_ms) < quiet_ms.unsigned_abs());
    now != listed || young
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(size: u64, mtime_ms: i64) -> FileStamp {
        FileStamp { size, mtime_ms: Some(mtime_ms) }
    }

    #[test]
    fn an_old_file_is_ready_at_once_and_a_fresh_one_after_staying_unchanged() {
        let mut s = Settle::default();
        let t0 = Instant::now();
        let now_ms = 10_000_000;
        assert!(s.ready(Path::new("old.cr3"), stamp(10, now_ms - 60_000), t0, now_ms), "untouched for a minute");
        let p = Path::new("copying.cr3");
        assert!(!s.ready(p, stamp(10, now_ms - 100), t0, now_ms), "written 0.1 s ago");
        assert!(!s.ready(p, stamp(10, now_ms - 100), t0 + Duration::from_millis(1000), now_ms + 1000), "unchanged for 1 s only");
        assert!(s.ready(p, stamp(10, now_ms - 100), t0 + Duration::from_millis(1500), now_ms + 1500), "unchanged for 1.5 s");
    }

    #[test]
    fn every_change_of_size_or_time_starts_the_wait_over() {
        let mut s = Settle::default();
        let t0 = Instant::now();
        let ms = 50_000_000;
        let p = Path::new("big.cr3");
        assert!(!s.ready(p, stamp(4_000, ms), t0, ms));
        assert!(!s.ready(p, stamp(8_000, ms + 900), t0 + Duration::from_millis(900), ms + 900), "grew");
        assert!(!s.ready(p, stamp(8_000, ms + 900), t0 + Duration::from_millis(2000), ms + 2000), "1.1 s since it grew");
        // Explorer pre-allocates the size and the copy sets the source's (old) time at the end: one more change.
        assert!(!s.ready(p, stamp(8_000, ms - 86_400_000), t0 + Duration::from_millis(2100), ms + 2100), "the time moved");
        assert!(s.ready(p, stamp(8_000, ms - 86_400_000), t0 + Duration::from_millis(3600), ms + 3600));
    }

    #[test]
    fn a_time_in_the_future_waits_like_a_fresh_file() {
        let mut s = Settle::default();
        let t0 = Instant::now();
        let p = Path::new("skewed.cr3");
        assert!(!s.ready(p, stamp(1, 20_000), t0, 10_000), "another clock ahead by 10 s");
        assert!(s.ready(p, stamp(1, 20_000), t0 + QUIET, 11_500));
        let mut off = Settle::with_quiet(Duration::ZERO);
        assert!(off.ready(p, stamp(1, 10_000), t0, 10_000), "no wait without a quiet time");
    }

    #[test]
    fn a_failed_read_of_a_file_that_changed_since_its_listing_counts_as_still_written() {
        let dir = tempfile::tempdir().expect("temp dir");
        let p = dir.path().join("a.cr3");
        std::fs::write(&p, b"half").expect("write");
        let meta = std::fs::metadata(&p).expect("meta");
        let mtime_ms = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).and_then(|d| i64::try_from(d.as_millis()).ok());
        let listed = FileStamp { size: meta.len(), mtime_ms };
        assert!(still_written(&p, listed, QUIET), "written just now");
        assert!(!still_written(&p, listed, Duration::ZERO), "unchanged and old enough: the failure stands");
        assert!(still_written(&p, FileStamp { size: 2, mtime_ms }, Duration::ZERO), "size changed since the listing");
        assert!(!still_written(&dir.path().join("gone.cr3"), listed, QUIET), "a missing file is not being written");
    }
}
