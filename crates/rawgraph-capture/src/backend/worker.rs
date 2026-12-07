//! Dedicated capture thread: the hardware source is built, read and dropped on the same thread.
//! It grabs continuously (paced to [`MAX_GRAB_FPS`]) into a one-frame slot where the newest frame
//! wins, so processing a frame never delays the next grab and a slow consumer only skips frames.

use super::Frame;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
pub const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
/// The worker never grabs faster than this (keeps a screen grab from burning a core).
pub const MAX_GRAB_FPS: f32 = 60.0;

/// A hardware source living on the worker thread (need not be `Send`).
pub trait FrameSource {
    fn grab(&mut self) -> Result<Frame, String>;
}

#[derive(Default)]
struct Slot {
    /// Newest grabbed frame nobody has taken yet.
    frame: Option<Frame>,
    /// Set once when the source failed; returned after the pending frame was taken.
    error: Option<String>,
    /// The worker thread has ended.
    done: bool,
}

struct Shared {
    slot: Mutex<Slot>,
    ready: Condvar,
    stop: AtomicBool,
    paused: AtomicBool,
}

impl Shared {
    fn with_slot(&self, f: impl FnOnce(&mut Slot)) {
        let mut g = self.slot.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut g);
        drop(g);
        self.ready.notify_all();
    }
}

/// Marks the slot done when the worker thread ends for whatever reason (also a panic).
struct DoneGuard(Arc<Shared>);
impl Drop for DoneGuard {
    fn drop(&mut self) {
        self.0.with_slot(|s| s.done = true);
    }
}

/// How long the worker sleeps after a grab that took `elapsed` to stay at `max_fps`.
pub fn pace_remaining(max_fps: f32, elapsed: Duration) -> Option<Duration> {
    Duration::from_secs_f32(1.0 / max_fps.max(1.0)).checked_sub(elapsed)
}

pub struct Handle {
    shared: Arc<Shared>,
}

impl Handle {
    pub fn spawn<F>(name: &str, make: F, open_timeout: Duration) -> Result<Self, String>
    where
        F: FnOnce() -> Result<Box<dyn FrameSource>, String> + Send + 'static,
    {
        let shared = Arc::new(Shared { slot: Mutex::new(Slot::default()), ready: Condvar::new(), stop: AtomicBool::new(false), paused: AtomicBool::new(false) });
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let worker = shared.clone();
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let _done = DoneGuard(worker.clone());
                let mut source = match make() {
                    Ok(s) => {
                        if ready_tx.send(Ok(())).is_err() {
                            return; // opener gave up
                        }
                        s
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                while !worker.stop.load(Ordering::Acquire) {
                    if worker.paused.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    let started = Instant::now();
                    match source.grab() {
                        Ok(frame) => worker.with_slot(|s| s.frame = Some(frame)),
                        Err(e) => {
                            worker.with_slot(|s| s.error = Some(e));
                            break;
                        }
                    }
                    if let Some(rest) = pace_remaining(MAX_GRAB_FPS, started.elapsed()) {
                        std::thread::sleep(rest);
                    }
                }
                // `source` dropped here, on the thread that created it.
            })
            .map_err(|e| format!("could not start capture thread: {e}"))?;
        match ready_rx.recv_timeout(open_timeout) {
            Ok(Ok(())) => Ok(Self { shared }),
            Ok(Err(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => {
                shared.stop.store(true, Ordering::Release);
                Err("timed out opening the capture device".to_string())
            }
            Err(RecvTimeoutError::Disconnected) => Err("capture thread ended while opening the device".to_string()),
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Relaxed);
    }

    /// The newest frame not taken yet; waits up to `timeout` for one.
    pub fn next(&mut self, timeout: Duration) -> Result<Frame, String> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.shared.slot.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if let Some(frame) = slot.frame.take() {
                return Ok(frame);
            }
            if let Some(e) = slot.error.clone() {
                return Err(e);
            }
            if slot.done {
                return Err("capture device stopped; reopen it".to_string());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("timed out waiting for a frame".to_string());
            }
            slot = self.shared.ready.wait_timeout(slot, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // Do not join: a camera read may be blocked in the driver. The worker exits (and releases
        // the device) as soon as that call returns.
        self.shared.stop.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(u32);
    impl FrameSource for Fake {
        fn grab(&mut self) -> Result<Frame, String> {
            self.0 += 1;
            if self.0 > 2 {
                return Err("unplugged".into());
            }
            Ok(Frame { width: 1, height: 1, rgba: vec![self.0 as u8, 0, 0, 255] })
        }
    }

    #[test]
    fn frames_then_error_and_open_failure() {
        let mut h = Handle::spawn("t", || Ok(Box::new(Fake(0))), OPEN_TIMEOUT).unwrap();
        // The newest frame wins: the first one may be replaced before it is taken.
        let first = h.next(FRAME_TIMEOUT).unwrap().rgba[0];
        assert!(first == 1 || first == 2);
        let mut last = first;
        let err = loop {
            match h.next(FRAME_TIMEOUT) {
                Ok(f) => {
                    assert!(f.rgba[0] > last, "frames never go back");
                    last = f.rgba[0];
                }
                Err(e) => break e,
            }
        };
        assert_eq!(err, "unplugged");
        let e = Handle::spawn("t", || Err("nope".to_string()), OPEN_TIMEOUT).err();
        assert_eq!(e.as_deref(), Some("nope"));
    }

    #[test]
    fn a_slow_consumer_skips_to_the_newest_frame() {
        struct Counter(u32);
        impl FrameSource for Counter {
            fn grab(&mut self) -> Result<Frame, String> {
                self.0 += 1;
                Ok(Frame { width: 1, height: 1, rgba: vec![(self.0 % 251) as u8, 0, 0, 255] })
            }
        }
        let mut h = Handle::spawn("t", || Ok(Box::new(Counter(0))), OPEN_TIMEOUT).unwrap();
        let a = h.next(FRAME_TIMEOUT).unwrap().rgba[0];
        std::thread::sleep(Duration::from_millis(120));
        let b = h.next(FRAME_TIMEOUT).unwrap().rgba[0];
        assert!(b != a, "a new frame was grabbed while the consumer was busy");
    }

    #[test]
    fn grabbing_is_paced_to_the_cap() {
        assert_eq!(pace_remaining(60.0, Duration::from_millis(100)), None);
        let rest = pace_remaining(50.0, Duration::from_millis(5)).unwrap();
        assert!(rest > Duration::from_millis(14) && rest < Duration::from_millis(16), "{rest:?}");
    }
}
