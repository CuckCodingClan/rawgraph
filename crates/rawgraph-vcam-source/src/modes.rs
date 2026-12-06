//! The media types the camera offers, derived from `rawgraph_vcam_proto::MODES`. Pure data and
//! arithmetic (no Windows API), so it is unit-tested on every platform.

use rawgraph_vcam_proto::{Format, MODES};

/// One offered media type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub format: Format,
}

impl ModeSpec {
    /// Bytes per row of the first plane (positive = top-down, `MF_MT_DEFAULT_STRIDE`).
    pub fn stride(&self) -> u32 {
        self.format.stride(self.width)
    }
    /// Size of one frame in bytes (`MF_MT_SAMPLE_SIZE`).
    pub fn sample_size(&self) -> u32 {
        self.format.payload_len(self.width, self.height).unwrap_or(0) as u32
    }
    /// `MF_MT_AVG_BITRATE`: uncompressed bits per second (saturating).
    pub fn avg_bitrate(&self) -> u32 {
        (self.sample_size() as u64 * 8 * self.fps as u64).min(u32::MAX as u64) as u32
    }
}

/// All offered types: every proto mode as NV12 then RGB32. The first entry (1920x1080@30 NV12)
/// is the default (current) type.
pub fn mode_list() -> Vec<ModeSpec> {
    MODES
        .iter()
        .flat_map(|&(width, height, fps)| {
            [Format::Nv12, Format::Bgra].into_iter().map(move |format| ModeSpec { width, height, fps, format })
        })
        .collect()
}

/// Media Foundation packs two `u32` into one `u64` (`MF_MT_FRAME_SIZE`, `MF_MT_FRAME_RATE`, ...).
pub fn pack_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

pub fn unpack_pair(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

/// Integer fps from a numerator/denominator frame rate, rounded; `None` for nonsense.
pub fn fps_from_ratio(num: u32, den: u32) -> Option<u32> {
    if den == 0 || num == 0 {
        return None;
    }
    let fps = ((num as u64 * 2 + den as u64) / (den as u64 * 2)) as u32;
    (1..=120).contains(&fps).then_some(fps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_starts_with_default_and_covers_all_modes() {
        let l = mode_list();
        assert_eq!(l.len(), MODES.len() * 2);
        assert_eq!(l[0], ModeSpec { width: 1920, height: 1080, fps: 30, format: Format::Nv12 });
        assert_eq!(l[1], ModeSpec { width: 1920, height: 1080, fps: 30, format: Format::Bgra });
        assert!(l.iter().any(|m| (m.width, m.height, m.fps, m.format) == (1280, 720, 60, Format::Nv12)));
        assert!(l.iter().all(|m| m.sample_size() > 0));
    }

    #[test]
    fn stride_and_size() {
        let nv = ModeSpec { width: 1280, height: 720, fps: 30, format: Format::Nv12 };
        assert_eq!((nv.stride(), nv.sample_size()), (1280, 1280 * 720 * 3 / 2));
        let bg = ModeSpec { format: Format::Bgra, ..nv };
        assert_eq!((bg.stride(), bg.sample_size()), (5120, 1280 * 720 * 4));
        assert_eq!(bg.avg_bitrate(), 1280 * 720 * 4 * 8 * 30);
    }

    #[test]
    fn pairs_and_fps() {
        assert_eq!(unpack_pair(pack_pair(1920, 1080)), (1920, 1080));
        assert_eq!(pack_pair(30, 1), (30u64 << 32) | 1);
        assert_eq!(fps_from_ratio(30, 1), Some(30));
        assert_eq!(fps_from_ratio(30000, 1001), Some(30));
        assert_eq!(fps_from_ratio(60, 1), Some(60));
        assert_eq!(fps_from_ratio(0, 1), None);
        assert_eq!(fps_from_ratio(30, 0), None);
        assert_eq!(fps_from_ratio(1000, 1), None);
    }
}
