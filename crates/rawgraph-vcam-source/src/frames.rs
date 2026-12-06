//! Frame selection and copying for `RequestSample`. Pure logic on top of the shared-memory
//! protocol (no Windows API), so it is unit-tested on every platform.
//!
//! Rules (plan, Half A): a fresh complete frame that matches the requested size/format is
//! used; otherwise the last good frame of the same size/format is repeated; if RawGraph has not
//! sent a heartbeat for `PRODUCER_TIMEOUT_MS` (or never did) a dark grey "no signal" frame is shown.

use rawgraph_vcam_proto::{Format, Shared, PRODUCER_TIMEOUT_MS};

/// Size and format a client asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub width: u32,
    pub height: u32,
    pub format: Format,
}

/// Where the returned pixels came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A new frame was copied out of the mapping.
    Fresh,
    /// The previous frame is shown again (no new frame, or an unusable one).
    Repeat,
    /// RawGraph is not running (or the size never matched): dark grey frame.
    NoSignal,
}

/// sRGB level of the "no signal" frame.
pub const GREY_LEVEL: u8 = 32;

/// A tightly packed dark grey frame (NV12 BT.709 limited range, or BGRA).
pub fn grey_payload(key: Key) -> Vec<u8> {
    let Some(len) = key.format.payload_len(key.width, key.height) else { return Vec::new() };
    let (w, h) = (key.width as usize, key.height as usize);
    match key.format {
        Format::Bgra => [GREY_LEVEL, GREY_LEVEL, GREY_LEVEL, 255].repeat(len / 4),
        Format::Nv12 => {
            // BT.709 limited range: Y = 16 + 219 * level / 255, neutral chroma.
            let y = (16.0 + 219.0 * GREY_LEVEL as f32 / 255.0).round() as u8;
            let mut v = vec![y; w * h];
            v.extend(std::iter::repeat_n(128u8, len - w * h));
            v
        }
    }
}

/// Copy a tightly packed frame into a destination with a row pitch (bytes per row of the first
/// plane). NV12: the chroma plane starts `pitch * height` bytes after the luma plane, which is
/// the contiguous layout Media Foundation 2D buffers use (same as the Microsoft sample).
pub fn blit(payload: &[u8], key: Key, dst: &mut [u8], pitch: usize) -> Result<(), &'static str> {
    let len = key.format.payload_len(key.width, key.height).ok_or("unsupported frame size")?;
    if payload.len() != len {
        return Err("payload length does not match the frame size");
    }
    let (w, h) = (key.width as usize, key.height as usize);
    let (row, rows) = match key.format {
        Format::Bgra => (w * 4, h),
        Format::Nv12 => (w, h + h / 2),
    };
    if pitch < row {
        return Err("pitch smaller than a row");
    }
    if dst.len() < pitch * (rows - 1) + row {
        return Err("destination buffer too small");
    }
    for r in 0..rows {
        dst[r * pitch..r * pitch + row].copy_from_slice(&payload[r * row..(r + 1) * row]);
    }
    Ok(())
}

/// Remembers the last good frame and decides what to show for every sample request.
#[derive(Default)]
pub struct FrameSelector {
    scratch: Vec<u8>,
    last: Vec<u8>,
    last_key: Option<Key>,
    last_seq: u64,
    grey: Vec<u8>,
    grey_key: Option<Key>,
}

impl FrameSelector {
    pub fn new() -> Self {
        Self::default()
    }

    /// The pixels to show now (tightly packed, `key.format.payload_len(..)` bytes) and their origin.
    /// `now_ms` is the same clock the producer heartbeat uses (`GetTickCount64`).
    pub fn select(&mut self, shared: &Shared, key: Key, now_ms: u64) -> (&[u8], Origin) {
        let hb = shared.producer_heartbeat_ms();
        let alive = hb != 0 && now_ms.saturating_sub(hb) <= PRODUCER_TIMEOUT_MS;
        if alive {
            let seq = shared.frame_seq();
            let unchanged = self.last_key == Some(key) && seq == self.last_seq;
            if !unchanged {
                if let Some((info, seq)) = shared.read_frame(&mut self.scratch) {
                    if (info.width, info.height, info.format) == (key.width, key.height, key.format) {
                        std::mem::swap(&mut self.scratch, &mut self.last);
                        self.last_key = Some(key);
                        self.last_seq = seq;
                        return (&self.last, Origin::Fresh);
                    }
                }
            }
            if self.last_key == Some(key) {
                return (&self.last, Origin::Repeat);
            }
        }
        if self.grey_key != Some(key) {
            self.grey = grey_payload(key);
            self.grey_key = Some(key);
        }
        (&self.grey, Origin::NoSignal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_vcam_proto::MAPPING_SIZE;

    fn region() -> Vec<u64> {
        vec![0u64; MAPPING_SIZE / 8]
    }
    const NV: Key = Key { width: 640, height: 360, format: Format::Nv12 };
    const BG: Key = Key { width: 640, height: 360, format: Format::Bgra };

    fn frame(key: Key, v: u8) -> Vec<u8> {
        vec![v; key.format.payload_len(key.width, key.height).unwrap()]
    }

    #[test]
    fn grey_frames_have_the_right_size_and_values() {
        let g = grey_payload(NV);
        assert_eq!(g.len(), 640 * 360 * 3 / 2);
        assert_eq!(g[0], 43);
        assert_eq!(g[640 * 360], 128);
        assert_eq!(*g.last().unwrap(), 128);
        let b = grey_payload(BG);
        assert_eq!(b.len(), 640 * 360 * 4);
        assert_eq!(&b[..4], &[32, 32, 32, 255]);
        assert!(grey_payload(Key { width: 641, ..NV }).is_empty());
    }

    #[test]
    fn no_producer_heartbeat_shows_grey_even_with_a_frame() {
        let mut mem = region();
        let sh = unsafe { Shared::from_raw(mem.as_mut_ptr() as *mut u8) };
        sh.init();
        sh.write_frame(640, 360, Format::Nv12, &frame(NV, 99)).unwrap();
        let mut sel = FrameSelector::new();
        let (px, o) = sel.select(&sh, NV, 10_000);
        assert_eq!(o, Origin::NoSignal);
        assert_eq!(px, grey_payload(NV).as_slice());
    }

    #[test]
    fn fresh_then_repeat_then_timeout() {
        let mut mem = region();
        let sh = unsafe { Shared::from_raw(mem.as_mut_ptr() as *mut u8) };
        sh.init();
        let mut sel = FrameSelector::new();
        sh.producer_heartbeat(10_000);
        // Alive but no frame yet: grey.
        assert_eq!(sel.select(&sh, NV, 10_100).1, Origin::NoSignal);
        sh.write_frame(640, 360, Format::Nv12, &frame(NV, 77)).unwrap();
        let (px, o) = sel.select(&sh, NV, 10_200);
        assert_eq!((o, px[0], px.len()), (Origin::Fresh, 77, 640 * 360 * 3 / 2));
        // Same frame again: repeat.
        assert_eq!(sel.select(&sh, NV, 10_233).1, Origin::Repeat);
        // New frame: fresh.
        sh.write_frame(640, 360, Format::Nv12, &frame(NV, 78)).unwrap();
        let (px, o) = sel.select(&sh, NV, 10_266);
        assert_eq!((o, px[0]), (Origin::Fresh, 78));
        // Producer silent for longer than the timeout: grey, not the stale frame.
        let (px, o) = sel.select(&sh, NV, 10_000 + PRODUCER_TIMEOUT_MS + 1);
        assert_eq!((o, px[0]), (Origin::NoSignal, 43));
        // Heartbeat resumes: the last frame is shown again without being re-sent.
        sh.producer_heartbeat(20_000);
        let (px, o) = sel.select(&sh, NV, 20_010);
        assert_eq!((o, px[0]), (Origin::Repeat, 78));
        // The boundary itself still counts as alive.
        assert_eq!(sel.select(&sh, NV, 20_000 + PRODUCER_TIMEOUT_MS).1, Origin::Repeat);
    }

    #[test]
    fn size_or_format_mismatch_repeats_the_last_good_frame() {
        let mut mem = region();
        let sh = unsafe { Shared::from_raw(mem.as_mut_ptr() as *mut u8) };
        sh.init();
        sh.producer_heartbeat(5_000);
        let mut sel = FrameSelector::new();
        sh.write_frame(640, 360, Format::Nv12, &frame(NV, 50)).unwrap();
        assert_eq!(sel.select(&sh, NV, 5_001).1, Origin::Fresh);
        // RawGraph switches to another size: the client still wants 640x360 -> repeat last.
        sh.write_frame(1280, 720, Format::Nv12, &frame(Key { width: 1280, height: 720, ..NV }, 60)).unwrap();
        let (px, o) = sel.select(&sh, NV, 5_002);
        assert_eq!((o, px[0], px.len()), (Origin::Repeat, 50, 640 * 360 * 3 / 2));
        // Wrong format likewise.
        sh.write_frame(640, 360, Format::Bgra, &frame(BG, 61)).unwrap();
        assert_eq!(sel.select(&sh, NV, 5_003).1, Origin::Repeat);
        // The client re-negotiates to BGRA: the frame in the mapping matches now.
        let (px, o) = sel.select(&sh, BG, 5_004);
        assert_eq!((o, px[0], px.len()), (Origin::Fresh, 61, 640 * 360 * 4));
        // A request for a size nothing ever matched: grey.
        let k = Key { width: 320, height: 180, format: Format::Nv12 };
        assert_eq!(sel.select(&sh, k, 5_005).1, Origin::NoSignal);
    }

    #[test]
    fn blit_respects_pitch_for_both_formats() {
        let key = Key { width: 4, height: 4, format: Format::Nv12 };
        let payload: Vec<u8> = (0..24).collect();
        let pitch = 8;
        let mut dst = vec![0xEEu8; pitch * 6];
        blit(&payload, key, &mut dst, pitch).unwrap();
        // luma rows 0..4, chroma rows 4..6, each `pitch` apart
        assert_eq!(&dst[0..4], &[0, 1, 2, 3]);
        assert_eq!(&dst[4..8], &[0xEE; 4]);
        assert_eq!(&dst[3 * pitch..3 * pitch + 4], &[12, 13, 14, 15]);
        assert_eq!(&dst[4 * pitch..4 * pitch + 4], &[16, 17, 18, 19]);
        assert_eq!(&dst[5 * pitch..5 * pitch + 4], &[20, 21, 22, 23]);
        let key = Key { width: 2, height: 2, format: Format::Bgra };
        let payload: Vec<u8> = (0..16).collect();
        let mut dst = vec![0u8; 12 + 8];
        blit(&payload, key, &mut dst, 12).unwrap();
        assert_eq!(&dst[0..8], &payload[0..8]);
        assert_eq!(&dst[12..20], &payload[8..16]);
        // errors
        assert!(blit(&payload[1..], key, &mut dst, 12).is_err());
        assert!(blit(&payload, key, &mut dst, 4).is_err());
        assert!(blit(&payload, key, &mut dst[..10], 12).is_err());
    }
}
