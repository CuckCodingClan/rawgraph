//! Live Save: when to write the open library project. A pure scheduler driven by an injected
//! clock: edits are coalesced (one write after the document has been quiet for `DEBOUNCE`, or
//! at the latest `MAX_WAIT` after the first unsaved edit), nothing is written while a gesture
//! (slider drag, brush stroke) is in progress, and a failed write is not retried until the
//! document changes again.

use std::time::{Duration, Instant};

/// A write follows this long after the last edit.
pub const DEBOUNCE: Duration = Duration::from_millis(1500);
/// Continuous editing is written at least this often.
pub const MAX_WAIT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub struct LiveSave {
    pub enabled: bool,
    /// The last write failed (text shown in the status bar); the document stays unsaved.
    pub error: Option<String>,
    /// The user cancelled the name question: not asked again until the document changes.
    pub declined: bool,
    seen: Option<u64>,
    first: Option<Instant>,
    last: Option<Instant>,
    failed_at: Option<u64>,
}

impl Default for LiveSave {
    fn default() -> Self {
        Self { enabled: true, error: None, declined: false, seen: None, first: None, last: None, failed_at: None }
    }
}

impl LiveSave {
    pub fn with_enabled(enabled: bool) -> Self {
        Self { enabled, ..Self::default() }
    }

    /// Called every frame. `token` changes with every edit. True when a write is due now.
    pub fn due(&mut self, now: Instant, dirty: bool, token: u64, gesture: bool) -> bool {
        if !self.enabled || !dirty {
            self.seen = None;
            self.first = None;
            self.last = None;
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
        let quiet = self.last.is_some_and(|t| now.duration_since(t) >= DEBOUNCE);
        let overdue = self.first.is_some_and(|t| now.duration_since(t) >= MAX_WAIT);
        quiet || overdue
    }

    /// How long until `due` can become true (for scheduling the next repaint).
    pub fn wake_in(&self, now: Instant) -> Option<Duration> {
        if self.failed_at == self.seen && self.failed_at.is_some() {
            return None;
        }
        let last = self.last?;
        let a = (last + DEBOUNCE).saturating_duration_since(now);
        let b = self.first.map_or(a, |f| (f + MAX_WAIT).saturating_duration_since(now));
        Some(a.min(b).max(Duration::from_millis(50)))
    }

    /// A write (live or manual) succeeded.
    pub fn saved(&mut self) {
        self.first = None;
        self.last = None;
        self.seen = None;
        self.failed_at = None;
        self.error = None;
    }

    /// A write failed: keep the edits, show `message`, retry only after the next edit.
    pub fn failed(&mut self, token: u64, message: String) {
        self.failed_at = Some(token);
        // The next edit starts a fresh quiet period instead of being overdue at once.
        self.first = None;
        self.error = Some(message);
    }

    /// A new document (switch, new project): forget everything about the old one.
    pub fn reset(&mut self) {
        self.saved();
        self.declined = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(base: Instant, n: u64) -> Instant {
        base + Duration::from_millis(n)
    }

    #[test]
    fn many_edits_become_one_write_after_the_quiet_time() {
        let t0 = Instant::now();
        let mut s = LiveSave::default();
        // 100 slider frames, 16 ms apart: never due while they continue.
        for i in 0..100u64 {
            assert!(!s.due(ms(t0, i * 16), true, i + 1, false), "frame {i}");
        }
        let end = 99 * 16;
        assert!(!s.due(ms(t0, end + 1000), true, 100, false));
        assert!(s.due(ms(t0, end + 1500), true, 100, false));
        s.saved();
        assert!(!s.due(ms(t0, end + 1600), false, 100, false));
    }

    #[test]
    fn nothing_is_written_during_a_gesture_and_continuous_editing_still_saves() {
        let t0 = Instant::now();
        let mut s = LiveSave::default();
        assert!(!s.due(t0, true, 1, true));
        assert!(!s.due(ms(t0, 5000), true, 1, true), "a held slider is never written");
        assert!(s.due(ms(t0, 5001), true, 1, false));
        s.saved();
        // Edits every 100 ms forever: written no later than MAX_WAIT after the first.
        let mut written = None;
        for i in 0..200u64 {
            if s.due(ms(t0, 10_000 + i * 100), true, 100 + i, false) {
                written = Some(i * 100);
                break;
            }
        }
        assert_eq!(written, Some(10_000));
    }

    #[test]
    fn a_failed_write_is_retried_only_after_a_new_edit() {
        let t0 = Instant::now();
        let mut s = LiveSave::default();
        assert!(!s.due(t0, true, 1, false));
        assert!(s.due(ms(t0, 2000), true, 1, false));
        s.failed(1, "disk full".into());
        assert!(!s.due(ms(t0, 60_000), true, 1, false), "no retry loop");
        assert_eq!(s.wake_in(ms(t0, 60_000)), None, "failure must not schedule perpetual repaints");
        assert_eq!(s.error.as_deref(), Some("disk full"));
        assert!(!s.due(ms(t0, 60_001), true, 2, false), "a new edit restarts the quiet time");
        assert!(s.wake_in(ms(t0, 60_001)).is_some());
        assert!(s.due(ms(t0, 61_600), true, 2, false));
    }

    #[test]
    fn disabled_never_writes() {
        let t0 = Instant::now();
        let mut s = LiveSave::with_enabled(false);
        assert!(!s.due(t0, true, 1, false));
        assert!(!s.due(ms(t0, 100_000), true, 1, false));
    }
}
