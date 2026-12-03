//! Dedicated capture thread: the hardware source is built, read and dropped on
//! the same thread; the owner only exchanges messages.

use super::Frame;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

pub const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
pub const FRAME_TIMEOUT: Duration = Duration::from_secs(10);

/// A hardware source living on the worker thread (need not be `Send`).
pub trait FrameSource {
    fn grab(&mut self) -> Result<Frame, String>;
}

pub struct Handle {
    // Dropping the sender tells the worker to exit and drop the source.
    request: Option<Sender<()>>,
    reply: Receiver<Result<Frame, String>>,
}

impl Handle {
    pub fn spawn<F>(name: &str, make: F, open_timeout: Duration) -> Result<Self, String>
    where
        F: FnOnce() -> Result<Box<dyn FrameSource>, String> + Send + 'static,
    {
        let (req_tx, req_rx) = mpsc::channel::<()>();
        let (rep_tx, rep_rx) = mpsc::channel::<Result<Frame, String>>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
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
                while req_rx.recv().is_ok() {
                    if rep_tx.send(source.grab()).is_err() {
                        break;
                    }
                }
                // `source` dropped here, on the thread that created it.
            })
            .map_err(|e| format!("could not start capture thread: {e}"))?;
        match ready_rx.recv_timeout(open_timeout) {
            Ok(Ok(())) => Ok(Self {
                request: Some(req_tx),
                reply: rep_rx,
            }),
            Ok(Err(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => {
                Err("timed out opening the capture device".to_string())
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err("capture thread ended while opening the device".to_string())
            }
        }
    }

    pub fn next(&mut self, timeout: Duration) -> Result<Frame, String> {
        // Discard anything left over from a request that timed out earlier.
        while self.reply.try_recv().is_ok() {}
        let tx = self.request.as_ref().ok_or("capture stream is closed")?;
        tx.send(())
            .map_err(|_| "capture device stopped; reopen it".to_string())?;
        match self.reply.recv_timeout(timeout) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => Err("timed out waiting for a frame".to_string()),
            Err(RecvTimeoutError::Disconnected) => {
                Err("capture device stopped; reopen it".to_string())
            }
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // Do not join: a camera read may be blocked in the driver. The worker
        // exits (and releases the device) as soon as that call returns.
        self.request.take();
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
            Ok(Frame {
                width: 1,
                height: 1,
                rgba: vec![self.0 as u8, 0, 0, 255],
            })
        }
    }

    #[test]
    fn frames_then_error_and_open_failure() {
        let mut h = Handle::spawn("t", || Ok(Box::new(Fake(0))), OPEN_TIMEOUT).unwrap();
        assert_eq!(h.next(FRAME_TIMEOUT).unwrap().rgba[0], 1);
        assert_eq!(h.next(FRAME_TIMEOUT).unwrap().rgba[0], 2);
        assert_eq!(h.next(FRAME_TIMEOUT).unwrap_err(), "unplugged");
        let e = Handle::spawn("t", || Err("nope".to_string()), OPEN_TIMEOUT).err();
        assert_eq!(e.as_deref(), Some("nope"));
    }
}
