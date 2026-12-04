//! Live Save scheduler: same semantics as the egui app's `live_save.rs` (a write follows
//! `DEBOUNCE` after the last edit, at the latest `MAX_WAIT` after the first unsaved edit,
//! never during a slider drag; a failed write is not retried until the next edit).
//! To be extracted into a shared crate with the egui copy (see docs/slint-migration.md).

use std::time::{Duration, Instant};

pub const DEBOUNCE: Duration = Duration::from_millis(1500);
pub const MAX_WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct LiveSave {
    seen: Option<u64>,
    first: Option<Instant>,
    last: Option<Instant>,
    failed_at: Option<u64>,
}

impl LiveSave {
    /// Called periodically. `token` changes with every edit. True when a write is due now.
    pub fn due(&mut self, now: Instant, dirty: bool, token: u64, gesture: bool) -> bool {
        if !dirty {
            *self = Self::default();
            return false;
        }
        if self.seen != Some(token) {
            self.seen = Some(token);
            self.last = Some(now);
            self.first.get_or_insert(now);
        }
        if gesture || self.failed_at == Some(token) {
            return false;
        }
        self.last.is_some_and(|t| now.duration_since(t) >= DEBOUNCE) || self.first.is_some_and(|t| now.duration_since(t) >= MAX_WAIT)
    }

    pub fn saved(&mut self) {
        *self = Self::default();
    }

    pub fn failed(&mut self, token: u64) {
        self.failed_at = Some(token);
        self.first = None;
    }
}
