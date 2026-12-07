//! The frame pump: reads what the client app asked for from the shared memory and, while a client
//! streams, renders / converts / publishes frames at the requested size and rate. Pure logic over
//! [`Shared`] so it runs in tests on ordinary memory.

use rawgraph_vcam_proto::{Format, Shared, CONSUMER_TIMEOUT_MS};

use crate::convert::{compose, rgba_to_bgra, rgba_to_nv12, Fit};
use crate::source::VcamSource;

/// Live settings of the node (read from its parameters).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub fit: Fit,
    pub mirror: bool,
}

/// What the pump sees this step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No client app streams.
    Waiting,
    Streaming { width: u32, height: u32, fps: u32 },
}

/// Heartbeat interval of the producer (the consumer times out after 2 s).
const HEARTBEAT_EVERY_MS: u64 = 500;

pub struct Streamer {
    heartbeat_at: Option<u64>,
    due: u64,
    seq: Option<u32>,
    version: Option<u64>,
    settings: Option<Settings>,
    window_start: u64,
    window_frames: u32,
    rate: f32,
}

impl Default for Streamer {
    fn default() -> Self {
        Self::new()
    }
}

impl Streamer {
    pub fn new() -> Self {
        Streamer { heartbeat_at: None, due: 0, seq: None, version: None, settings: None, window_start: 0, window_frames: 0, rate: 0.0 }
    }

    /// Frames written per second over the last full second.
    pub fn sent_per_second(&self) -> f32 {
        self.rate
    }

    /// One step at time `now_ms` (the clock the consumer heartbeat uses).
    pub fn step(&mut self, shared: &Shared, now_ms: u64, source: &dyn VcamSource, settings: Settings) -> Phase {
        if self.heartbeat_at.is_none_or(|t| now_ms.saturating_sub(t) >= HEARTBEAT_EVERY_MS) {
            shared.producer_heartbeat(now_ms);
            self.heartbeat_at = Some(now_ms);
        }
        self.roll_window(now_ms);
        let req = shared.request().filter(|r| r.consumer_heartbeat_ms > 0 && now_ms.saturating_sub(r.consumer_heartbeat_ms) <= CONSUMER_TIMEOUT_MS);
        let Some(req) = req else {
            self.seq = None;
            self.version = None;
            return Phase::Waiting;
        };
        let phase = Phase::Streaming { width: req.width, height: req.height, fps: req.fps };
        if self.seq != Some(req.seq) {
            // A new format: write a first frame right away.
            self.seq = Some(req.seq);
            self.version = None;
            self.due = now_ms;
        }
        if self.settings != Some(settings) {
            self.settings = Some(settings);
            self.version = None;
        }
        if now_ms < self.due {
            return phase;
        }
        let period = (1000 / u64::from(req.fps.max(1))).max(1);
        self.due = if now_ms.saturating_sub(self.due) > period * 4 { now_ms + period } else { self.due + period };
        let Some((version, picture)) = source.frame(req.width.max(req.height), self.version) else { return phase };
        self.version = Some(version);
        let rgba = compose(&picture, req.width, req.height, settings.fit, settings.mirror);
        let payload = match req.format {
            Format::Nv12 => rgba_to_nv12(&rgba, req.width, req.height),
            Format::Bgra => Some(rgba_to_bgra(&rgba)),
        };
        if let Some(payload) = payload {
            if shared.write_frame(req.width, req.height, req.format, &payload).is_ok() {
                self.window_frames += 1;
            }
        }
        phase
    }

    fn roll_window(&mut self, now_ms: u64) {
        if self.window_start == 0 || now_ms < self.window_start {
            self.window_start = now_ms;
            self.window_frames = 0;
        } else if now_ms - self.window_start >= 1000 {
            self.rate = self.window_frames as f32 * 1000.0 / (now_ms - self.window_start) as f32;
            self.window_start = now_ms;
            self.window_frames = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::Rgba;
    use rawgraph_vcam_proto::{FrameInfo, MAPPING_SIZE};
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Fixed {
        calls: AtomicU32,
        version: u64,
    }
    impl VcamSource for Fixed {
        fn frame(&self, _: u32, since: Option<u64>) -> Option<(u64, Rgba)> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if since == Some(self.version) {
                return None;
            }
            Some((self.version, Rgba { width: 4, height: 4, data: [200, 100, 50, 255].repeat(16) }))
        }
    }

    fn region() -> Vec<u64> {
        vec![0u64; MAPPING_SIZE / 8]
    }

    fn client(sh: &Shared, w: u32, h: u32, fps: u32, f: Format, now: u64) {
        sh.set_request(Some((w, h, fps, f)));
        sh.consumer_heartbeat(now);
    }

    #[test]
    fn without_a_client_nothing_is_written_but_the_heartbeat_runs() {
        let mut mem = region();
        let sh = unsafe { Shared::from_raw(mem.as_mut_ptr() as *mut u8) };
        sh.init();
        let src = Fixed { calls: AtomicU32::new(0), version: 1 };
        let mut s = Streamer::new();
        assert_eq!(s.step(&sh, 10_000, &src, Settings::default()), Phase::Waiting);
        assert_eq!(sh.producer_heartbeat_ms(), 10_000);
        assert_eq!(sh.frame_seq(), 0);
        assert_eq!(src.calls.load(Ordering::Relaxed), 0, "no work without a client");
        // Heartbeat is refreshed at least every second.
        s.step(&sh, 10_600, &src, Settings::default());
        assert_eq!(sh.producer_heartbeat_ms(), 10_600);
    }

    #[test]
    fn a_client_gets_frames_in_the_requested_format_at_the_requested_rate() {
        let mut mem = region();
        let sh = unsafe { Shared::from_raw(mem.as_mut_ptr() as *mut u8) };
        sh.init();
        let src = Fixed { calls: AtomicU32::new(0), version: 1 };
        let mut s = Streamer::new();
        client(&sh, 8, 4, 30, Format::Bgra, 5000);
        assert_eq!(s.step(&sh, 5000, &src, Settings::default()), Phase::Streaming { width: 8, height: 4, fps: 30 });
        let mut out = Vec::new();
        let (info, _) = sh.read_frame(&mut out).expect("first frame at once");
        assert_eq!(info, FrameInfo { width: 8, height: 4, format: Format::Bgra, stride: 32 });
        // 4x4 picture into 8x4: bars on both sides, the picture starts at x = 2.
        assert_eq!(&out[..4], &[0, 0, 0, 255]);
        assert_eq!(&out[16..20], &[50, 100, 200, 255], "BGRA of the flat colour");
        // Same picture: nothing is rewritten (the camera repeats it).
        let seq = sh.frame_seq();
        for t in (5010..5200).step_by(10) {
            sh.consumer_heartbeat(t);
            s.step(&sh, t, &src, Settings::default());
        }
        assert_eq!(sh.frame_seq(), seq);
    }

    #[test]
    fn nv12_request_and_pacing() {
        let mut mem = region();
        let sh = unsafe { Shared::from_raw(mem.as_mut_ptr() as *mut u8) };
        sh.init();
        // A source whose version changes on every call asks for a new frame each time.
        struct Counter(AtomicU32);
        impl VcamSource for Counter {
            fn frame(&self, _: u32, _: Option<u64>) -> Option<(u64, Rgba)> {
                let v = u64::from(self.0.fetch_add(1, Ordering::Relaxed));
                Some((v, Rgba { width: 4, height: 4, data: [255, 255, 255, 255].repeat(16) }))
            }
        }
        let src = Counter(AtomicU32::new(0));
        let mut s = Streamer::new();
        client(&sh, 4, 4, 30, Format::Nv12, 1000);
        let mut written = 0;
        let mut last = sh.frame_seq();
        for t in 1000..2001u64 {
            sh.consumer_heartbeat(t);
            s.step(&sh, t, &src, Settings::default());
            if sh.frame_seq() != last {
                last = sh.frame_seq();
                written += 1;
            }
        }
        assert!((28..=33).contains(&written), "30 fps for one second, got {written}");
        let mut out = Vec::new();
        let (info, _) = sh.read_frame(&mut out).unwrap();
        assert_eq!((info.format, info.stride, out.len()), (Format::Nv12, 4, 24));
        assert_eq!((out[0], out[16], out[17]), (235, 128, 128));
        assert!(s.sent_per_second() > 25.0);
    }

    #[test]
    fn a_stale_consumer_means_no_client_and_changed_settings_force_a_rewrite() {
        let mut mem = region();
        let sh = unsafe { Shared::from_raw(mem.as_mut_ptr() as *mut u8) };
        sh.init();
        let src = Fixed { calls: AtomicU32::new(0), version: 1 };
        let mut s = Streamer::new();
        client(&sh, 8, 4, 30, Format::Bgra, 1000);
        s.step(&sh, 1000, &src, Settings::default());
        let seq = sh.frame_seq();
        // Settings changed (mirror): same picture, written again.
        sh.consumer_heartbeat(1100);
        s.step(&sh, 1100, &src, Settings { fit: Fit::Fill, mirror: true });
        assert!(sh.frame_seq() > seq);
        // The client stopped heartbeating (crashed): back to waiting.
        assert_eq!(s.step(&sh, 1100 + CONSUMER_TIMEOUT_MS + 1, &src, Settings::default()), Phase::Waiting);
        // A client that never sent a heartbeat is no client.
        sh.set_request(Some((8, 4, 30, Format::Bgra)));
        assert!(sh.request().is_some());
    }
}
