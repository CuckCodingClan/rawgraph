//! Shared-memory protocol between RawGraph (frame producer) and the RawGraph virtual camera
//! media source DLL (frame consumer, loaded by the Windows Frame Server service).
//!
//! The DLL creates the named file mapping [`MAPPING_NAME`] (size [`MAPPING_SIZE`]) when a
//! client app (Teams, Zoom, OBS, a browser) opens the camera, writes the format the client
//! picked into the request fields and a heartbeat on every sample request. RawGraph opens the
//! mapping while its Virtual Webcam node is started, renders frames in the requested format and
//! publishes them with a sequence lock. No client = no mapping = RawGraph does no work.
//!
//! Layout (little endian, all offsets in bytes, fields naturally aligned):
//!
//! | off | type | field | writer |
//! |-----|------|-------|--------|
//! | 0   | u32  | magic [`MAGIC`] | DLL |
//! | 4   | u32  | version [`VERSION`] | DLL |
//! | 8   | u32  | req_width | DLL |
//! | 12  | u32  | req_height | DLL |
//! | 16  | u32  | req_fps (frames per second, integer) | DLL |
//! | 20  | u32  | req_format ([`Format`] as u32, 0 = no client streaming) | DLL |
//! | 24  | u32  | req_seq (incremented on every request change) | DLL |
//! | 28  | u32  | reserved | - |
//! | 32  | u64  | consumer_heartbeat_ms (GetTickCount64 at the last sample request) | DLL |
//! | 40  | u64  | frame_seq (sequence lock: odd while a frame is written) | RawGraph |
//! | 48  | u32  | frame_width | RawGraph |
//! | 52  | u32  | frame_height | RawGraph |
//! | 56  | u32  | frame_format ([`Format`]) | RawGraph |
//! | 60  | u32  | frame_stride (bytes per row of the first plane) | RawGraph |
//! | 64  | u64  | producer_heartbeat_ms (GetTickCount64, at least once a second while started) | RawGraph |
//! | 72..[`HEADER_SIZE`] | reserved | - |
//! | [`HEADER_SIZE`].. | payload, at most [`MAX_PAYLOAD`] bytes | RawGraph |
//!
//! NV12 payload: `height` rows of Y (`stride` bytes each), then `height / 2` rows of
//! interleaved CbCr (`stride` bytes each), BT.709 limited range. BGRA payload: `height` rows of
//! B, G, R, A bytes (`stride` bytes each), top-down, sRGB, alpha 255.
//!
//! The consumer shows a frame only if it is complete (`frame_seq` even and unchanged across the
//! copy) and matches the requested size and format; otherwise it repeats the last good frame,
//! or shows a dark "no signal" frame when RawGraph has not written for [`PRODUCER_TIMEOUT_MS`].

use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};

/// Name of the file mapping, created by the DLL (Frame Server runs in session 0).
pub const MAPPING_NAME: &str = "Global\\RawGraphVirtualCamera1";
/// CLSID of the media source, "{GUID}" form as `MFCreateVirtualCamera` wants it.
pub const SOURCE_CLSID: &str = "{6E0B6B3A-8F3C-4C59-9D7B-52A4C0F3B7E1}";
/// Friendly name of the camera (Windows appends " Windows Virtual Camera").
pub const FRIENDLY_NAME: &str = "RawGraph";
pub const MAGIC: u32 = u32::from_le_bytes(*b"RGVC");
pub const VERSION: u32 = 1;
pub const HEADER_SIZE: usize = 4096;
/// Largest frame: 1920 x 1080 BGRA.
pub const MAX_PAYLOAD: usize = 1920 * 1080 * 4;
pub const MAPPING_SIZE: usize = HEADER_SIZE + MAX_PAYLOAD;
/// The consumer treats the producer as gone after this long without a heartbeat.
pub const PRODUCER_TIMEOUT_MS: u64 = 2000;
/// The producer treats the consumer as gone after this long without a sample request.
pub const CONSUMER_TIMEOUT_MS: u64 = 3000;

/// Media types the DLL offers, in this order (first = default): (width, height, fps).
pub const MODES: &[(u32, u32, u32)] = &[(1920, 1080, 30), (1280, 720, 30), (1280, 720, 60), (640, 360, 30)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Format {
    Nv12 = 1,
    Bgra = 2,
}

impl Format {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Format::Nv12),
            2 => Some(Format::Bgra),
            _ => None,
        }
    }
    /// First-plane stride used by RawGraph (tightly packed).
    pub fn stride(self, width: u32) -> u32 {
        match self {
            Format::Nv12 => width,
            Format::Bgra => width * 4,
        }
    }
    /// Payload size of a frame, `None` for odd NV12 sizes or anything over [`MAX_PAYLOAD`].
    pub fn payload_len(self, width: u32, height: u32) -> Option<usize> {
        let (w, h) = (width as usize, height as usize);
        let n = match self {
            Format::Nv12 if w % 2 == 0 && h % 2 == 0 => w * h * 3 / 2,
            Format::Nv12 => return None,
            Format::Bgra => w * h * 4,
        };
        (n > 0 && n <= MAX_PAYLOAD).then_some(n)
    }
}

/// What the client app asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub format: Format,
    pub seq: u32,
    pub consumer_heartbeat_ms: u64,
}

/// Header of a published frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    pub width: u32,
    pub height: u32,
    pub format: Format,
    pub stride: u32,
}

const OFF_MAGIC: usize = 0;
const OFF_VERSION: usize = 4;
const OFF_REQ_W: usize = 8;
const OFF_REQ_H: usize = 12;
const OFF_REQ_FPS: usize = 16;
const OFF_REQ_FMT: usize = 20;
const OFF_REQ_SEQ: usize = 24;
const OFF_CONS_HB: usize = 32;
const OFF_FRAME_SEQ: usize = 40;
const OFF_FRAME_W: usize = 48;
const OFF_FRAME_H: usize = 52;
const OFF_FRAME_FMT: usize = 56;
const OFF_FRAME_STRIDE: usize = 60;
const OFF_PROD_HB: usize = 64;

/// View of the shared region. Both processes map the same bytes; all header fields are accessed
/// atomically, the payload is guarded by the sequence lock in `frame_seq`.
pub struct Shared {
    base: *mut u8,
}

// The region is shared memory accessed only through atomics and the sequence lock.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    /// # Safety
    /// `base` must point to at least [`MAPPING_SIZE`] writable bytes, aligned to 8, that stay
    /// mapped for the lifetime of the returned value.
    pub unsafe fn from_raw(base: *mut u8) -> Self {
        debug_assert_eq!(base as usize % 8, 0);
        Shared { base }
    }

    fn u32(&self, off: usize) -> &AtomicU32 {
        // SAFETY: offsets are constants inside the header, aligned to 4.
        unsafe { &*(self.base.add(off) as *const AtomicU32) }
    }
    fn u64(&self, off: usize) -> &AtomicU64 {
        // SAFETY: offsets are constants inside the header, aligned to 8.
        unsafe { &*(self.base.add(off) as *const AtomicU64) }
    }

    /// DLL: write magic and version into a fresh (zeroed) mapping.
    pub fn init(&self) {
        self.u32(OFF_VERSION).store(VERSION, Ordering::Relaxed);
        self.u32(OFF_MAGIC).store(MAGIC, Ordering::Release);
    }

    /// Both: the mapping was initialised by a DLL speaking this protocol version.
    pub fn is_valid(&self) -> bool {
        self.u32(OFF_MAGIC).load(Ordering::Acquire) == MAGIC && self.u32(OFF_VERSION).load(Ordering::Relaxed) == VERSION
    }

    /// DLL: announce the format the client picked (`None` = streaming stopped).
    pub fn set_request(&self, req: Option<(u32, u32, u32, Format)>) {
        let (w, h, fps, f) = req.map(|(w, h, fps, f)| (w, h, fps, f as u32)).unwrap_or((0, 0, 0, 0));
        self.u32(OFF_REQ_W).store(w, Ordering::Relaxed);
        self.u32(OFF_REQ_H).store(h, Ordering::Relaxed);
        self.u32(OFF_REQ_FPS).store(fps, Ordering::Relaxed);
        self.u32(OFF_REQ_FMT).store(f, Ordering::Relaxed);
        self.u32(OFF_REQ_SEQ).fetch_add(1, Ordering::Release);
    }

    /// DLL: a client asked for a sample.
    pub fn consumer_heartbeat(&self, now_ms: u64) {
        self.u64(OFF_CONS_HB).store(now_ms, Ordering::Release);
    }

    /// RawGraph: the current request, `None` while no client streams.
    pub fn request(&self) -> Option<Request> {
        let seq = self.u32(OFF_REQ_SEQ).load(Ordering::Acquire);
        let format = Format::from_u32(self.u32(OFF_REQ_FMT).load(Ordering::Relaxed))?;
        let width = self.u32(OFF_REQ_W).load(Ordering::Relaxed);
        let height = self.u32(OFF_REQ_H).load(Ordering::Relaxed);
        let fps = self.u32(OFF_REQ_FPS).load(Ordering::Relaxed);
        format.payload_len(width, height)?;
        let consumer_heartbeat_ms = self.u64(OFF_CONS_HB).load(Ordering::Relaxed);
        Some(Request { width, height, fps: fps.clamp(1, 120), format, seq, consumer_heartbeat_ms })
    }

    /// RawGraph: still alive, also while no frame changes.
    pub fn producer_heartbeat(&self, now_ms: u64) {
        self.u64(OFF_PROD_HB).store(now_ms, Ordering::Release);
    }

    /// DLL: last producer heartbeat (0 = never).
    pub fn producer_heartbeat_ms(&self) -> u64 {
        self.u64(OFF_PROD_HB).load(Ordering::Acquire)
    }

    /// RawGraph: publish one frame. Fails if the payload does not match the format/size.
    pub fn write_frame(&self, width: u32, height: u32, format: Format, payload: &[u8]) -> Result<(), &'static str> {
        let len = format.payload_len(width, height).ok_or("frame size not supported")?;
        if payload.len() != len {
            return Err("payload length does not match the frame size");
        }
        let seq = self.u64(OFF_FRAME_SEQ);
        let s = seq.load(Ordering::Relaxed);
        let s = if s % 2 == 1 { s + 1 } else { s };
        seq.store(s + 1, Ordering::Relaxed);
        fence(Ordering::Release);
        self.u32(OFF_FRAME_W).store(width, Ordering::Relaxed);
        self.u32(OFF_FRAME_H).store(height, Ordering::Relaxed);
        self.u32(OFF_FRAME_FMT).store(format as u32, Ordering::Relaxed);
        self.u32(OFF_FRAME_STRIDE).store(format.stride(width), Ordering::Relaxed);
        // SAFETY: len <= MAX_PAYLOAD, the payload area follows the header.
        unsafe { std::ptr::copy_nonoverlapping(payload.as_ptr(), self.base.add(HEADER_SIZE), len) };
        seq.store(s + 2, Ordering::Release);
        Ok(())
    }

    /// DLL: copy the latest complete frame into `out` (resized to the payload). Returns the
    /// frame's header and sequence number, or `None` if there is no complete frame (never
    /// written, or written concurrently on every one of a few attempts).
    pub fn read_frame(&self, out: &mut Vec<u8>) -> Option<(FrameInfo, u64)> {
        let seq = self.u64(OFF_FRAME_SEQ);
        for _ in 0..4 {
            let s1 = seq.load(Ordering::Acquire);
            if s1 == 0 || s1 % 2 == 1 {
                if s1 == 0 {
                    return None;
                }
                std::thread::yield_now();
                continue;
            }
            let width = self.u32(OFF_FRAME_W).load(Ordering::Relaxed);
            let height = self.u32(OFF_FRAME_H).load(Ordering::Relaxed);
            let stride = self.u32(OFF_FRAME_STRIDE).load(Ordering::Relaxed);
            let format = Format::from_u32(self.u32(OFF_FRAME_FMT).load(Ordering::Relaxed));
            let len = format.and_then(|f| f.payload_len(width, height));
            if let (Some(format), Some(len)) = (format, len) {
                out.resize(len, 0);
                // SAFETY: len <= MAX_PAYLOAD; a torn copy is detected by the sequence check below.
                unsafe { std::ptr::copy_nonoverlapping(self.base.add(HEADER_SIZE), out.as_mut_ptr(), len) };
                fence(Ordering::Acquire);
                if seq.load(Ordering::Relaxed) == s1 {
                    return Some((FrameInfo { width, height, format, stride }, s1));
                }
            } else if seq.load(Ordering::Relaxed) == s1 {
                return None;
            }
        }
        None
    }

    /// Current frame sequence number (changes when a new frame was published).
    pub fn frame_seq(&self) -> u64 {
        self.u64(OFF_FRAME_SEQ).load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region() -> Vec<u64> {
        vec![0u64; MAPPING_SIZE / 8]
    }

    #[test]
    fn request_round_trip_and_validation() {
        let mut mem = region();
        let sh = unsafe { Shared::from_raw(mem.as_mut_ptr() as *mut u8) };
        assert!(!sh.is_valid());
        sh.init();
        assert!(sh.is_valid());
        assert_eq!(sh.request(), None);
        sh.set_request(Some((1280, 720, 30, Format::Nv12)));
        sh.consumer_heartbeat(42);
        let r = sh.request().unwrap();
        assert_eq!((r.width, r.height, r.fps, r.format, r.consumer_heartbeat_ms), (1280, 720, 30, Format::Nv12, 42));
        let seq = r.seq;
        sh.set_request(None);
        assert_eq!(sh.request(), None);
        sh.set_request(Some((1920, 1080, 30, Format::Bgra)));
        assert!(sh.request().unwrap().seq > seq);
        // Too large or odd sizes are refused.
        sh.set_request(Some((3840, 2160, 30, Format::Bgra)));
        assert_eq!(sh.request(), None);
        sh.set_request(Some((641, 360, 30, Format::Nv12)));
        assert_eq!(sh.request(), None);
    }

    #[test]
    fn frame_round_trip() {
        let mut mem = region();
        let sh = unsafe { Shared::from_raw(mem.as_mut_ptr() as *mut u8) };
        sh.init();
        let mut out = Vec::new();
        assert_eq!(sh.read_frame(&mut out), None);
        let payload: Vec<u8> = (0..640 * 360 * 3 / 2).map(|i| (i % 251) as u8).collect();
        assert!(sh.write_frame(640, 360, Format::Nv12, &payload[1..]).is_err());
        sh.write_frame(640, 360, Format::Nv12, &payload).unwrap();
        let (info, s1) = sh.read_frame(&mut out).unwrap();
        assert_eq!(info, FrameInfo { width: 640, height: 360, format: Format::Nv12, stride: 640 });
        assert_eq!(out, payload);
        let bgra = vec![7u8; 2 * 2 * 4];
        sh.write_frame(2, 2, Format::Bgra, &bgra).unwrap();
        let (info, s2) = sh.read_frame(&mut out).unwrap();
        assert!(s2 > s1 && s2 % 2 == 0);
        assert_eq!((info.stride, out.as_slice()), (8, bgra.as_slice()));
    }

    #[test]
    fn concurrent_reader_never_sees_a_torn_frame() {
        let mut mem = region();
        let sh = std::sync::Arc::new(unsafe { Shared::from_raw(mem.as_mut_ptr() as *mut u8) });
        sh.init();
        let w = sh.clone();
        let writer = std::thread::spawn(move || {
            for k in 0..400u32 {
                let v = (k % 200) as u8;
                w.write_frame(640, 360, Format::Nv12, &vec![v; 640 * 360 * 3 / 2]).unwrap();
            }
        });
        let mut out = Vec::new();
        let mut seen = 0;
        while !writer.is_finished() || seen == 0 {
            if sh.read_frame(&mut out).is_some() {
                assert!(out.iter().all(|&b| b == out[0]), "torn frame");
                seen += 1;
            }
        }
        writer.join().unwrap();
        drop(mem);
    }

    #[test]
    fn payload_sizes() {
        assert_eq!(Format::Nv12.payload_len(1920, 1080), Some(1920 * 1080 * 3 / 2));
        assert_eq!(Format::Bgra.payload_len(1920, 1080), Some(MAX_PAYLOAD));
        assert_eq!(Format::Bgra.payload_len(0, 10), None);
        for &(w, h, _) in MODES {
            assert!(Format::Nv12.payload_len(w, h).is_some() && Format::Bgra.payload_len(w, h).is_some());
        }
    }
}
