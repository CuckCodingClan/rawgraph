//! Latest-wins scheduler of the scope thread (pure, unit-tested).

use std::sync::Arc;
use std::time::{Duration, Instant};

/// Quiet time after the last frame before the full-resolution pass runs.
pub const IDLE: Duration = Duration::from_millis(250);
/// Pixel sampling step while frames keep arriving (without a frequency pane).
pub const FAST_STEP: usize = 2;

/// What the scope thread should do next.
#[derive(Debug, PartialEq)]
pub enum Poll<T> {
    /// Analyse `item` with this sampling step.
    Run { item: Arc<T>, step: usize },
    /// Nothing to do before this instant (the idle refinement is due then).
    WaitUntil(Instant),
    /// Nothing to do until the next submit.
    Idle,
}

/// Keeps only the newest item; each one is first run at the fast step, and once at step 1
/// after [`IDLE`] without a newer one (not when the fast step already is 1).
#[derive(Debug)]
pub struct Scheduler<T> {
    pending: Option<Arc<T>>,
    current: Option<Arc<T>>,
    refine_at: Option<Instant>,
}

impl<T> Default for Scheduler<T> {
    fn default() -> Self {
        Self { pending: None, current: None, refine_at: None }
    }
}

impl<T> Scheduler<T> {
    pub fn submit(&mut self, item: T) {
        self.pending = Some(Arc::new(item));
        self.refine_at = None;
    }

    /// Analyse the newest item again (settings changed). False when there is none yet.
    pub fn rerun(&mut self) -> bool {
        match self.current.clone() {
            Some(item) => {
                self.pending = Some(item);
                self.refine_at = None;
                true
            }
            None => false,
        }
    }

    /// The item analysed last (or being analysed).
    pub fn current(&self) -> Option<&Arc<T>> {
        self.current.as_ref()
    }

    /// `fast` is the sampling step of the first run of an item.
    pub fn poll(&mut self, now: Instant, fast: usize) -> Poll<T> {
        if let Some(item) = self.pending.take() {
            self.current = Some(item.clone());
            self.refine_at = (fast > 1).then_some(now + IDLE);
            return Poll::Run { item, step: fast.max(1) };
        }
        match (self.refine_at, &self.current) {
            (Some(at), Some(item)) if now >= at => {
                let item = item.clone();
                self.refine_at = None;
                Poll::Run { item, step: 1 }
            }
            (Some(at), Some(_)) => Poll::WaitUntil(at),
            _ => Poll::Idle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_wins_then_refines_when_idle() {
        let t0 = Instant::now();
        let mut s = Scheduler::<u32>::default();
        assert_eq!(s.poll(t0, FAST_STEP), Poll::Idle);
        s.submit(1);
        s.submit(2);
        s.submit(3);
        assert_eq!(s.poll(t0, FAST_STEP), Poll::Run { item: Arc::new(3), step: FAST_STEP });
        assert_eq!(s.poll(t0 + IDLE / 2, FAST_STEP), Poll::WaitUntil(t0 + IDLE));
        assert_eq!(s.poll(t0 + IDLE, FAST_STEP), Poll::Run { item: Arc::new(3), step: 1 });
        assert_eq!(s.poll(t0 + IDLE * 2, FAST_STEP), Poll::Idle);
    }

    #[test]
    fn new_frame_cancels_pending_refinement() {
        let t0 = Instant::now();
        let mut s = Scheduler::<u32>::default();
        s.submit(1);
        assert!(matches!(s.poll(t0, FAST_STEP), Poll::Run { step: FAST_STEP, .. }));
        s.submit(2);
        let t1 = t0 + IDLE / 2;
        assert_eq!(s.poll(t1, FAST_STEP), Poll::Run { item: Arc::new(2), step: FAST_STEP });
        assert_eq!(s.poll(t0 + IDLE, FAST_STEP), Poll::WaitUntil(t1 + IDLE));
        assert_eq!(s.poll(t1 + IDLE, FAST_STEP), Poll::Run { item: Arc::new(2), step: 1 });
    }

    #[test]
    fn rerun_repeats_the_newest_and_skips_refine_at_step_one() {
        let t0 = Instant::now();
        let mut s = Scheduler::<u32>::default();
        assert!(!s.rerun());
        s.submit(7);
        let _ = s.poll(t0, FAST_STEP);
        assert!(s.rerun());
        // Frequency visible: the fast step is already every pixel, nothing to refine.
        assert_eq!(s.poll(t0 + IDLE * 4, 1), Poll::Run { item: Arc::new(7), step: 1 });
        assert_eq!(s.poll(t0 + IDLE * 8, 1), Poll::Idle);
    }
}
