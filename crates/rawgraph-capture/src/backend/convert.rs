//! Pure, platform-independent pixel helpers (unit-testable off Windows).

use rayon::prelude::*;

pub const MAX_DIM: u32 = 16_384;
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// Validate a frame size and return the tightly packed RGBA byte length.
pub fn checked_rgba_len(width: u32, height: u32) -> Result<usize, String> {
    if width == 0 || height == 0 {
        return Err(format!("invalid frame size {width}x{height}"));
    }
    if width > MAX_DIM || height > MAX_DIM || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!(
            "frame size {width}x{height} exceeds the supported limit"
        ));
    }
    Ok(width as usize * height as usize * 4)
}

/// Convert one BGRA/BGRX row to opaque RGBA. `src.len()` and `dst.len()` must
/// both be `4 * width`.
pub fn bgrx_row_to_rgba(src: &[u8], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), dst.len());
    for (s, d) in src.as_chunks::<4>().0.iter().zip(dst.as_chunks_mut::<4>().0) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = 255; // RGB32/GDI alpha byte is undefined; force opaque
    }
}

/// Convert a contiguous BGRX buffer to top-down RGBA. A negative `stride`
/// means the memory is bottom-up (first memory row is the bottom image row).
pub fn bgrx_buffer_to_rgba(
    src: &[u8],
    width: u32,
    height: u32,
    stride: i32,
) -> Result<Vec<u8>, String> {
    let total = checked_rgba_len(width, height)?;
    let row_bytes = width as usize * 4;
    let pitch = stride.unsigned_abs() as usize;
    if pitch < row_bytes {
        return Err(format!("stride {pitch} is smaller than a row ({row_bytes})"));
    }
    let needed = (height as usize - 1)
        .checked_mul(pitch)
        .and_then(|v| v.checked_add(row_bytes))
        .ok_or("frame size overflow")?;
    if src.len() < needed {
        return Err(format!(
            "frame buffer too short ({} < {needed} bytes)",
            src.len()
        ));
    }
    let mut out = vec![0u8; total];
    out.par_chunks_exact_mut(row_bytes).enumerate().for_each(|(y, dst)| {
        let mem_row = if stride < 0 { height as usize - 1 - y } else { y };
        let start = mem_row * pitch;
        bgrx_row_to_rgba(&src[start..start + row_bytes], dst);
    });
    Ok(out)
}

/// Index of the camera mode `(width, height, frames per second)` to open: one that delivers at
/// least 30 fps wins over any slower one, then the largest picture up to 1920x1080 (more pixels
/// only cost time in a live view), then the faster one. `None` for an empty list.
pub fn pick_mode(modes: &[(u32, u32, f32)]) -> Option<usize> {
    const FULL_HD: u64 = 1920 * 1080;
    let score = |&(w, h, fps): &(u32, u32, f32)| {
        let area = u64::from(w) * u64::from(h);
        let capped = if area <= FULL_HD { area } else { FULL_HD.saturating_sub(area - FULL_HD).max(1) };
        (fps >= 29.5, capped, (fps * 100.0) as u64)
    };
    (0..modes.len()).max_by_key(|&i| score(&modes[i]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fast_mode_beats_a_bigger_slow_one() {
        let modes = [(3840, 2160, 5.0), (1920, 1080, 30.0), (640, 480, 30.0), (1280, 720, 60.0)];
        assert_eq!(pick_mode(&modes), Some(1));
        assert_eq!(pick_mode(&[(1920, 1080, 10.0), (640, 480, 15.0)]), Some(0), "nothing reaches 30: the biggest");
        assert_eq!(pick_mode(&[(4096, 2160, 30.0), (1920, 1080, 30.0)]), Some(1), "beyond full HD is not worth it");
        assert_eq!(pick_mode(&[]), None);
    }

    #[test]
    fn parallel_conversion_matches_the_scalar_swizzle() {
        let (w, h) = (37usize, 29usize);
        let src: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        let out = bgrx_buffer_to_rgba(&src, w as u32, h as u32, (w * 4) as i32).unwrap();
        for (s, d) in src.as_chunks::<4>().0.iter().zip(out.as_chunks::<4>().0) {
            assert_eq!(*d, [s[2], s[1], s[0], 255]);
        }
    }

    #[test]
    fn size_limits() {
        assert_eq!(checked_rgba_len(2, 3).unwrap(), 24);
        assert!(checked_rgba_len(0, 3).is_err());
        assert!(checked_rgba_len(MAX_DIM + 1, 1).is_err());
        assert!(checked_rgba_len(16_000, 16_000).is_err());
    }

    #[test]
    fn swizzles_and_forces_opaque() {
        let src = [1u8, 2, 3, 0, 10, 20, 30, 7];
        let out = bgrx_buffer_to_rgba(&src, 2, 1, 8).unwrap();
        assert_eq!(out, vec![3, 2, 1, 255, 30, 20, 10, 255]);
    }

    #[test]
    fn padded_stride_is_normalised() {
        // 1 px wide, 2 rows, stride 8 (4 padding bytes per row).
        let src = [1u8, 1, 1, 0, 9, 9, 9, 9, 2, 2, 2, 0, 9, 9, 9, 9];
        let out = bgrx_buffer_to_rgba(&src, 1, 2, 8).unwrap();
        assert_eq!(out, vec![1, 1, 1, 255, 2, 2, 2, 255]);
    }

    #[test]
    fn negative_stride_flips_to_top_down() {
        let src = [1u8, 1, 1, 0, 2, 2, 2, 0]; // memory: bottom row first
        let out = bgrx_buffer_to_rgba(&src, 1, 2, -4).unwrap();
        assert_eq!(out, vec![2, 2, 2, 255, 1, 1, 1, 255]);
    }

    #[test]
    fn short_or_bad_stride_rejected() {
        assert!(bgrx_buffer_to_rgba(&[0; 7], 1, 2, 4).is_err());
        assert!(bgrx_buffer_to_rgba(&[0; 64], 4, 1, 8).is_err());
    }
}
