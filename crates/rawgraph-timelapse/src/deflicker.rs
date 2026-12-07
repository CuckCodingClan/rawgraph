//! Deflicker: the target curve is a Gaussian-smoothed copy of the measured luminance curve.

/// Residual (largest remaining |target - measured| in EV) below which a deflicker run counts as converged.
pub const DEFLICKER_THRESHOLD_EV: f32 = 0.02;

fn reflect(i: isize, n: usize) -> usize {
    // Half-sample symmetric mirroring with period 2n (-1 -> 0, n -> n-1), valid for any distance.
    let n = n as isize;
    let m = i.rem_euclid(2 * n);
    (if m < n { m } else { 2 * n - 1 - m }) as usize
}

/// Gaussian smoothing with standard deviation `sigma` frames; the ends are mirrored. `sigma <= 0` or
/// non-finite returns the input. A constant series stays constant.
pub fn gaussian_smooth(values: &[f32], sigma: f32) -> Vec<f32> {
    let n = values.len();
    if n == 0 || !sigma.is_finite() || sigma <= 0.0 {
        return values.to_vec();
    }
    let sigma = sigma.min(10_000.0) as f64;
    let radius = (sigma * 3.0).ceil() as isize;
    let kernel: Vec<f64> = (-radius..=radius).map(|k| (-(k as f64).powi(2) / (2.0 * sigma * sigma)).exp()).collect();
    let total: f64 = kernel.iter().sum();
    (0..n)
        .map(|i| {
            let s: f64 = kernel
                .iter()
                .enumerate()
                .map(|(k, w)| w * values[reflect(i as isize + k as isize - radius, n)] as f64)
                .sum();
            (s / total) as f32
        })
        .collect()
}

/// Replaces non-finite values by the nearest finite neighbour (0 when there is none).
fn sanitize(values: &[f32]) -> Vec<f32> {
    let finite: Vec<usize> = (0..values.len()).filter(|i| values[*i].is_finite()).collect();
    if finite.is_empty() {
        return vec![0.0; values.len()];
    }
    (0..values.len())
        .map(|i| {
            let j = *finite.iter().min_by_key(|j| (**j as isize - i as isize).abs()).unwrap();
            values[j]
        })
        .collect()
}

/// Target luminance curve (log2 luma, EV): the measured curve smoothed over `width` frames (sigma).
pub fn deflicker_target(measured: &[f32], width: f32) -> Vec<f32> {
    gaussian_smooth(&sanitize(measured), width)
}

/// One deflicker pass. `measured` is the luminance (log2) of renderings that already contain
/// `current_offsets` (EV); the result is `current + (target - measured)` per frame, so repeating the
/// loop render, measure, pass converges even when the pixel response is not perfectly linear
/// (clipping, tone mapping). Missing offsets count as 0; the result has `measured.len()` entries.
pub fn deflicker_pass(measured: &[f32], current_offsets: &[f32], width: f32) -> Vec<f32> {
    let target = deflicker_target(measured, width);
    let measured = sanitize(measured);
    (0..measured.len())
        .map(|i| {
            let cur = current_offsets.get(i).copied().filter(|v| v.is_finite()).unwrap_or(0.0);
            cur + (target[i] - measured[i])
        })
        .collect()
}

/// Largest |target - measured| in EV: what another pass would still change.
pub fn deflicker_residual(measured: &[f32], width: f32) -> f32 {
    let target = deflicker_target(measured, width);
    let measured = sanitize(measured);
    target.iter().zip(&measured).map(|(t, m)| (t - m).abs()).fold(0.0, f32::max)
}

/// True when `residual` is within `threshold` (a non-finite residual never is).
pub fn is_converged(residual: f32, threshold: f32) -> bool {
    residual.is_finite() && residual <= threshold
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_and_zero_width_are_identity() {
        let c = vec![1.5f32; 20];
        assert!(gaussian_smooth(&c, 3.0).iter().all(|v| (v - 1.5).abs() < 1e-5));
        let v = [0.0, 1.0, 0.0];
        assert_eq!(gaussian_smooth(&v, 0.0), v.to_vec());
        assert_eq!(gaussian_smooth(&v, f32::NAN), v.to_vec());
        assert!(gaussian_smooth(&[], 2.0).is_empty());
    }

    #[test]
    fn smoothing_flattens_flicker_and_keeps_trend() {
        let v: Vec<f32> = (0..60).map(|i| i as f32 * 0.05 + if i % 2 == 0 { 0.3 } else { -0.3 }).collect();
        let s = gaussian_smooth(&v, 4.0);
        // Interior: close to the straight ramp.
        for (i, x) in s.iter().enumerate().take(50).skip(10) {
            assert!((x - i as f32 * 0.05).abs() < 0.02, "{i}: {x}");
        }
    }

    #[test]
    fn mirroring_handles_huge_width_on_short_series() {
        let s = gaussian_smooth(&[0.0, 2.0], 50.0);
        assert!(s.iter().all(|v| v.is_finite() && (*v - 1.0).abs() < 0.1));
        assert_eq!(reflect(-1, 4), 0);
        assert_eq!(reflect(4, 4), 3);
        assert_eq!(reflect(-5, 4), 3);
        assert_eq!(reflect(9, 4), 1);
    }

    #[test]
    fn pass_converges_on_linear_response() {
        let truth: Vec<f32> = (0..40).map(|i| (i as f32 * 0.1).sin() + if i % 3 == 0 { 0.4 } else { 0.0 }).collect();
        let mut offsets = vec![0.0f32; 40];
        let mut last = f32::MAX;
        for _ in 0..8 {
            let measured: Vec<f32> = truth.iter().zip(&offsets).map(|(t, o)| t + o).collect();
            let r = deflicker_residual(&measured, 3.0);
            assert!(r <= last + 1e-6);
            last = r;
            offsets = deflicker_pass(&measured, &offsets, 3.0);
        }
        let measured: Vec<f32> = truth.iter().zip(&offsets).map(|(t, o)| t + o).collect();
        // Linear response: one pass lands on the first target; later passes only smooth that further.
        let r = deflicker_residual(&measured, 3.0);
        assert!(is_converged(r, 0.05), "residual {r}");
        // The flicker is gone: neighbours differ little.
        let max_step = measured.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(max_step < 0.2, "{max_step}");
    }

    #[test]
    fn pass_is_robust_to_bad_input() {
        let o = deflicker_pass(&[1.0, f32::NAN, 1.0], &[], 2.0);
        assert_eq!(o.len(), 3);
        assert!(o.iter().all(|v| v.is_finite()));
        assert_eq!(deflicker_pass(&[f32::NAN, f32::NAN], &[f32::NAN], 1.0), vec![0.0, 0.0]);
        assert!(deflicker_pass(&[], &[1.0], 1.0).is_empty());
        assert!(!is_converged(f32::NAN, 1.0));
        assert!(is_converged(0.0, 0.0));
    }
}
