//! Latest-wins scheduler of the scope thread (pure, unit-tested).
//!
//! There is no idle refinement: the working resolution chosen in the panel menu is what is shown,
//! while frames arrive and at rest.

use std::sync::Arc;

/// What the scope thread should do next.
#[derive(Debug, PartialEq)]
pub enum Poll<T> {
    /// Analyse `item`.
    Run { item: Arc<T> },
    /// Nothing to do until the next submit.
    Idle,
}

/// Keeps only the newest item; each one is analysed once (again after [`Scheduler::rerun`]).
#[derive(Debug)]
pub struct Scheduler<T> {
    pending: Option<Arc<T>>,
    current: Option<Arc<T>>,
}

impl<T> Default for Scheduler<T> {
    fn default() -> Self {
        Self { pending: None, current: None }
    }
}

impl<T> Scheduler<T> {
    pub fn submit(&mut self, item: T) {
        self.pending = Some(Arc::new(item));
    }

    /// Analyse the newest item again (settings changed). False when there is none yet.
    pub fn rerun(&mut self) -> bool {
        match self.current.clone() {
            Some(item) => {
                self.pending = Some(item);
                true
            }
            None => false,
        }
    }

    /// The item analysed last (or being analysed).
    pub fn current(&self) -> Option<&Arc<T>> {
        self.current.as_ref()
    }

    pub fn poll(&mut self) -> Poll<T> {
        match self.pending.take() {
            Some(item) => {
                self.current = Some(item.clone());
                Poll::Run { item }
            }
            None => Poll::Idle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_wins_and_never_refines() {
        let mut s = Scheduler::<u32>::default();
        assert_eq!(s.poll(), Poll::Idle);
        s.submit(1);
        s.submit(2);
        s.submit(3);
        assert_eq!(s.poll(), Poll::Run { item: Arc::new(3) });
        // No step-1 refinement pass follows: the chosen resolution is what stays.
        assert_eq!(s.poll(), Poll::Idle);
        assert_eq!(s.poll(), Poll::Idle);
    }

    #[test]
    fn rerun_repeats_the_newest_once() {
        let mut s = Scheduler::<u32>::default();
        assert!(!s.rerun());
        s.submit(7);
        let _ = s.poll();
        assert_eq!(s.current().map(|c| **c), Some(7));
        assert!(s.rerun());
        assert_eq!(s.poll(), Poll::Run { item: Arc::new(7) });
        assert_eq!(s.poll(), Poll::Idle);
    }
}
