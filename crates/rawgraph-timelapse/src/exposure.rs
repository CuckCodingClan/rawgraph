//! Camera exposure, exposure jumps, luminance measuring and Holy Grail compensation.

/// Smallest camera EV change between neighbouring frames that counts as a jump (a third of a stop is
/// the smallest step cameras use; 0.2 keeps rounding noise out).
pub const JUMP_MIN_EV: f32 = 0.2;

/// Camera exposure setting in EV: `log2(t) - 2*log2(N) + log2(ISO/100)`. Higher means the sensor
/// receives more light (a brighter picture), i.e. it is the negative of EV100. `None` when a value is
/// missing or not positive.
pub fn camera_ev(iso: Option<f32>, shutter_s: Option<f32>, aperture: Option<f32>) -> Option<f32> {
    let (iso, t, n) = (iso?, shutter_s?, aperture?);
    if iso > 0.0 && t > 0.0 && n > 0.0 && iso.is_finite() && t.is_finite() && n.is_finite() {
        Some(t.log2() - 2.0 * n.log2() + (iso / 100.0).log2())
    } else {
        None
    }
}

/// An exposure jump: the camera EV changed by `delta` between frame `index - 1` (or the last frame with
/// a known EV before it) and frame `index`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EvJump {
    pub index: usize,
    pub delta: f32,
}

/// Jumps of at least `threshold` EV (absolute) between consecutive known values. Unknown values are skipped.
pub fn ev_jumps(evs: &[Option<f32>], threshold: f32) -> Vec<EvJump> {
    let threshold = threshold.max(0.0);
    let mut last: Option<f32> = None;
    let mut out = Vec::new();
    for (index, ev) in evs.iter().enumerate() {
        let Some(ev) = ev.filter(|v| v.is_finite()) else { continue };
        if let Some(prev) = last {
            let delta = ev - prev;
            if delta.abs() >= threshold && delta.abs() > 0.0 {
                out.push(EvJump { index, delta });
            }
        }
        last = Some(ev);
    }
    out
}

/// log2 of the mean linear luma (Rec. 709 weights) inside `rect` of an RGBA float image.
///
/// `rect` is `[left, top, right, bottom]` in 0..1 of the image (any corner order, clamped); `None` is
/// the whole image. At least one pixel is always measured. Non-finite pixels are skipped; an empty or
/// black measurement is floored at 2^-20 so the result is always finite.
pub fn measure_luma(width: u32, height: u32, rgba: &[f32], rect: Option<[f32; 4]>) -> f32 {
    const FLOOR: f64 = 9.536_743_164_062_5e-7; // 2^-20
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return FLOOR.log2() as f32;
    }
    let (x0, y0, x1, y1) = match rect {
        None => (0, 0, w, h),
        Some([a, b, c, d]) => {
            let f = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
            let (l, r) = (f(a).min(f(c)), f(a).max(f(c)));
            let (t, bo) = (f(b).min(f(d)), f(b).max(f(d)));
            let x0 = ((l * w as f32).floor() as usize).min(w - 1);
            let y0 = ((t * h as f32).floor() as usize).min(h - 1);
            let x1 = ((r * w as f32).ceil() as usize).clamp(x0 + 1, w);
            let y1 = ((bo * h as f32).ceil() as usize).clamp(y0 + 1, h);
            (x0, y0, x1, y1)
        }
    };
    let (mut sum, mut n) = (0.0f64, 0u64);
    for y in y0..y1 {
        for px in rgba[(y * w + x0) * 4..(y * w + x1) * 4].as_chunks::<4>().0 {
            let l = 0.2126 * px[0] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[2] as f64;
            if l.is_finite() {
                sum += l;
                n += 1;
            }
        }
    }
    let mean = if n == 0 { 0.0 } else { sum / n as f64 };
    mean.max(FLOOR).log2() as f32
}

/// Holy Grail options.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HolyGrail {
    /// Index of the reference frame (clamped into the sequence).
    pub reference: usize,
    /// Linear exposure trend in EV over the whole sequence, pivoting at the reference frame
    /// (see [`holy_grail`]). 0 = none.
    pub rotate: f32,
    /// Scale of the compensation: 1 = full, 0 = none, above 1 over-compensates.
    pub stretch: f32,
}

impl Default for HolyGrail {
    fn default() -> Self {
        HolyGrail { reference: 0, rotate: 0.0, stretch: 1.0 }
    }
}

/// Exposure compensation per frame in EV: `comp(i) = stretch * -(ev(i) - ev(ref)) + rotate * (x(i) - x(ref))`
/// with `x(i) = i / (n - 1)`. The rotate term tilts the result around the reference frame (which stays
/// at 0). Frames with an unknown camera EV take the compensation of the last known frame before them
/// (0 until the first known one).
pub fn holy_grail(evs: &[Option<f32>], opts: HolyGrail) -> Vec<f32> {
    let n = evs.len();
    if n == 0 {
        return Vec::new();
    }
    let r = opts.reference.min(n - 1);
    let ref_ev = evs[r].filter(|v| v.is_finite()).or_else(|| evs.iter().flatten().copied().find(|v| v.is_finite())).unwrap_or(0.0);
    let stretch = if opts.stretch.is_finite() { opts.stretch } else { 1.0 };
    let rotate = if opts.rotate.is_finite() { opts.rotate } else { 0.0 };
    let x = |i: usize| if n > 1 { i as f32 / (n - 1) as f32 } else { 0.0 };
    let mut last = 0.0;
    (0..n)
        .map(|i| {
            if let Some(ev) = evs[i].filter(|v| v.is_finite()) {
                last = -(ev - ref_ev) * stretch;
            }
            last + rotate * (x(i) - x(r))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_ev_follows_formula() {
        // 1/100 s, f/4, ISO 400: log2(0.01) - 4 + 2
        let v = camera_ev(Some(400.0), Some(0.01), Some(4.0)).unwrap();
        assert!((v - (0.01f32.log2() - 2.0)).abs() < 1e-5);
        // Doubling the shutter time adds one EV.
        let a = camera_ev(Some(100.0), Some(0.02), Some(4.0)).unwrap();
        let b = camera_ev(Some(100.0), Some(0.01), Some(4.0)).unwrap();
        assert!((a - b - 1.0).abs() < 1e-5);
        assert_eq!(camera_ev(None, Some(1.0), Some(2.0)), None);
        assert_eq!(camera_ev(Some(100.0), Some(1.0), Some(0.0)), None);
        assert_eq!(camera_ev(Some(0.0), Some(1.0), Some(2.0)), None);
        assert_eq!(camera_ev(Some(100.0), Some(f32::NAN), Some(2.0)), None);
    }

    #[test]
    fn jumps_skip_unknown_and_small_changes() {
        let evs = [Some(0.0), Some(0.05), None, Some(1.0), Some(1.0), Some(0.3333), Some(f32::NAN)];
        let j = ev_jumps(&evs, JUMP_MIN_EV);
        assert_eq!(j.len(), 2);
        assert_eq!(j[0].index, 3);
        assert!((j[0].delta - 0.95).abs() < 1e-5);
        assert_eq!(j[1].index, 5);
        assert!(ev_jumps(&[], 0.2).is_empty());
        assert!(ev_jumps(&[Some(1.0)], 0.2).is_empty());
    }

    #[test]
    fn luma_of_flat_image_and_rect() {
        let (w, h) = (4u32, 4u32);
        let mut data = vec![0.0f32; 4 * 16];
        for p in data.as_chunks_mut::<4>().0 {
            p.copy_from_slice(&[0.25, 0.25, 0.25, 1.0]);
        }
        assert!((measure_luma(w, h, &data, None) - (-2.0)).abs() < 1e-5);
        // Brighten the right half; the left-half rectangle must not see it.
        for y in 0..4 {
            for x in 2..4 {
                let i = (y * 4 + x) * 4;
                data[i..i + 3].copy_from_slice(&[1.0, 1.0, 1.0]);
            }
        }
        let left = measure_luma(w, h, &data, Some([0.0, 0.0, 0.5, 1.0]));
        let right = measure_luma(w, h, &data, Some([0.5, 0.0, 1.0, 1.0]));
        assert!((left + 2.0).abs() < 1e-5);
        assert!(right.abs() < 1e-5);
        // Corner order does not matter.
        assert_eq!(measure_luma(w, h, &data, Some([0.5, 1.0, 0.0, 0.0])), left);
        let all = measure_luma(w, h, &data, None);
        assert!((all - (0.625f32).log2()).abs() < 1e-5);
    }

    #[test]
    fn luma_is_robust() {
        let black = vec![0.0f32; 16];
        let v = measure_luma(2, 2, &black, None);
        assert!(v.is_finite() && v <= -19.9);
        assert!(measure_luma(0, 0, &[], None).is_finite());
        assert!(measure_luma(2, 2, &[0.0; 4], None).is_finite()); // too short
        let mut nan = vec![0.5f32; 16];
        nan[0] = f32::NAN;
        assert!((measure_luma(2, 2, &nan, None) - (-1.0)).abs() < 1e-5);
        // Degenerate and out-of-range rectangles still measure one pixel.
        assert!(measure_luma(2, 2, &nan, Some([0.3, 0.3, 0.3, 0.3])).is_finite());
        assert!(measure_luma(2, 2, &nan, Some([5.0, -2.0, 9.0, 7.0])).is_finite());
        assert!(measure_luma(2, 2, &nan, Some([f32::NAN, 0.0, 1.0, 1.0])).is_finite());
    }

    #[test]
    fn holy_grail_compensates_to_reference() {
        let evs = [Some(0.0), Some(1.0), Some(1.0), Some(-1.0)];
        let c = holy_grail(&evs, HolyGrail::default());
        assert_eq!(c, vec![0.0, -1.0, -1.0, 1.0]);
        let c = holy_grail(&evs, HolyGrail { reference: 3, ..Default::default() });
        assert_eq!(c, vec![-1.0, -2.0, -2.0, 0.0]);
        let half = holy_grail(&evs, HolyGrail { stretch: 0.5, ..Default::default() });
        assert_eq!(half, vec![0.0, -0.5, -0.5, 0.5]);
        let none = holy_grail(&evs, HolyGrail { stretch: 0.0, ..Default::default() });
        assert!(none.iter().all(|v| *v == 0.0));
    }

    #[test]
    fn holy_grail_rotate_tilts_around_reference() {
        let evs = [Some(0.0); 5];
        let c = holy_grail(&evs, HolyGrail { rotate: -2.0, ..Default::default() });
        assert!((c[0]).abs() < 1e-6 && (c[4] + 2.0).abs() < 1e-6 && (c[2] + 1.0).abs() < 1e-6);
        let mid = holy_grail(&evs, HolyGrail { reference: 2, rotate: 2.0, ..Default::default() });
        assert!((mid[2]).abs() < 1e-6 && (mid[0] + 1.0).abs() < 1e-6 && (mid[4] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn holy_grail_handles_unknown_and_empty() {
        assert!(holy_grail(&[], HolyGrail::default()).is_empty());
        let c = holy_grail(&[None, Some(1.0), None, Some(2.0)], HolyGrail { reference: 1, ..Default::default() });
        assert_eq!(c, vec![0.0, 0.0, 0.0, -1.0]);
        let all_none = holy_grail(&[None, None], HolyGrail::default());
        assert_eq!(all_none, vec![0.0, 0.0]);
        // Reference past the end is clamped; one frame has no tilt.
        assert_eq!(holy_grail(&[Some(1.0)], HolyGrail { reference: 9, rotate: 3.0, stretch: 1.0 }), vec![0.0]);
    }
}
