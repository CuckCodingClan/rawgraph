//! Deflicker: the target curve is a Gaussian-smoothed copy of the measured luminance curve.

/// Residual (largest remaining |target - measured| in EV) below which a deflicker run counts as converged.
pub const DEFLICKER_THRESHOLD_EV: f32 = 0.02;

fn reflect(i: isize, n: usize) -> usize {
    // Half-sample symmetric mirroring with period 2n (-1 -> 0, n -> n-1), valid for any distance.
    let n = n as isize;
    let m = i.rem_euclid(2 * n);
    (if m < n { m } else { 2 * n - 1 - m }) as usize
}

/// How a smoothing kernel sees past the first and last frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Edge {
    /// Mirror the series (half-sample symmetric). Flattens a ramp at its ends.
    Mirror,
    /// Continue the series past its ends along a least-squares line through the first (last) few
    /// frames: a straight ramp stays a ramp up to the ends, and a flickering end frame is not
    /// taken as the truth.
    #[default]
    Linear,
}

/// Gaussian smoothing with standard deviation `sigma` frames; the ends are mirrored. `sigma <= 0` or
/// non-finite returns the input. A constant series stays constant.
pub fn gaussian_smooth(values: &[f32], sigma: f32) -> Vec<f32> {
    gaussian_smooth_edge(values, sigma, Edge::Mirror)
}

/// [`gaussian_smooth`] with a choice of the edge treatment. With [`Edge::Linear`] a line stays exactly
/// that line, ends included; the edge lines continue without limit.
pub fn gaussian_smooth_edge(values: &[f32], sigma: f32, edge: Edge) -> Vec<f32> {
    let n = values.len();
    if n == 0 || !sigma.is_finite() || sigma <= 0.0 {
        return values.to_vec();
    }
    let sigma = sigma.min(10_000.0) as f64;
    let radius = (sigma * 3.0).ceil() as isize;
    let kernel: Vec<f64> = (-radius..=radius).map(|k| (-(k as f64).powi(2) / (2.0 * sigma * sigma)).exp()).collect();
    let total: f64 = kernel.iter().sum();
    // Edge lines: value at the end frame and slope per frame, from the nearest ~2 sigma frames.
    let m = (((2.0 * sigma).ceil() as usize) + 1).clamp(3, n.max(3)).min(n);
    // `anchor`: the frame the returned value belongs to (the first or the last frame).
    let fit = |from: usize, to: usize, anchor: usize| -> (f64, f64) {
        let len = (to - from) as f64;
        let mean_x = (from + to - 1) as f64 / 2.0;
        let mean_y = values[from..to].iter().map(|v| *v as f64).sum::<f64>() / len;
        let (mut sxy, mut sxx) = (0.0, 0.0);
        for (k, v) in values[from..to].iter().enumerate() {
            let dx = (from + k) as f64 - mean_x;
            sxy += dx * (*v as f64 - mean_y);
            sxx += dx * dx;
        }
        let slope = if sxx > 0.0 { sxy / sxx } else { 0.0 };
        (mean_y + slope * (anchor as f64 - mean_x), slope)
    };
    let (left, right) = (fit(0, m, 0), fit(n - m, n, n - 1));
    let at = |i: isize| -> f64 {
        let last = (n - 1) as isize;
        match edge {
            Edge::Mirror => values[reflect(i, n)] as f64,
            Edge::Linear if i < 0 => left.0 + left.1 * i as f64,
            Edge::Linear if i > last => right.0 + right.1 * (i - last) as f64,
            Edge::Linear => values[i as usize] as f64,
        }
    };
    (0..n)
        .map(|i| {
            let s: f64 = kernel.iter().enumerate().map(|(k, w)| w * at(i as isize + k as isize - radius)).sum();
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

/// Target luminance curve (log2 luma, EV): the measured curve smoothed over `width` frames (sigma),
/// with straight-line edges so a ramp keeps its slope up to the first and last frame.
pub fn deflicker_target(measured: &[f32], width: f32) -> Vec<f32> {
    gaussian_smooth_edge(&sanitize(measured), width, Edge::Linear)
}

/// One deflicker step towards a fixed `target`: `current + (target - measured)`. `measured` is the
/// luminance (log2) of renderings that already contain `current_offsets` (EV). Fix the target once
/// from the first measurement (`deflicker_target(m_0, width)`) and keep it for every pass: smoothing
/// the already flattened curve again would make the target drift. Missing offsets count as 0.
pub fn deflicker_step(measured: &[f32], current_offsets: &[f32], target: &[f32]) -> Vec<f32> {
    let measured = sanitize(measured);
    (0..measured.len())
        .map(|i| {
            let cur = current_offsets.get(i).copied().filter(|v| v.is_finite()).unwrap_or(0.0);
            cur + (target.get(i).copied().filter(|v| v.is_finite()).unwrap_or(measured[i]) - measured[i])
        })
        .collect()
}

/// Largest |target - measured| in EV for a fixed target.
pub fn deflicker_residual_to(measured: &[f32], target: &[f32]) -> f32 {
    let measured = sanitize(measured);
    measured.iter().zip(target).map(|(m, t)| (t - m).abs()).fold(0.0, f32::max)
}

/// One-shot pass: the target is the smoothed copy of `measured` itself (use [`deflicker_step`] with a
/// fixed target when repeating).
pub fn deflicker_pass(measured: &[f32], current_offsets: &[f32], width: f32) -> Vec<f32> {
    deflicker_step(measured, current_offsets, &deflicker_target(measured, width))
}

/// Largest |target - measured| in EV when the target is the smoothed copy of `measured`.
pub fn deflicker_residual(measured: &[f32], width: f32) -> f32 {
    deflicker_residual_to(measured, &deflicker_target(measured, width))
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
    fn fixed_target_converges_and_the_ramp_ends_stay_put() {
        // A rising ramp with flicker; the pixel response is slightly compressive (not linear).
        let truth: Vec<f32> = (0..60).map(|i| i as f32 * 0.04 + if i % 2 == 0 { 0.3 } else { -0.3 } + if i % 7 == 0 { 0.2 } else { 0.0 }).collect();
        let render = |offsets: &[f32]| -> Vec<f32> { truth.iter().zip(offsets).map(|(t, o)| t + 0.9 * o).collect() };
        let mut offsets = vec![0.0f32; 60];
        let m0 = render(&offsets);
        let target = deflicker_target(&m0, 3.0);
        // Straight-line edges: the target follows the ramp at both ends.
        assert!((target[0] - 0.0).abs() < 0.2 && (target[59] - 59.0 * 0.04).abs() < 0.2, "{} {}", target[0], target[59]);
        let mut residuals = Vec::new();
        for _ in 0..6 {
            let m = render(&offsets);
            residuals.push(deflicker_residual_to(&m, &target));
            offsets = deflicker_step(&m, &offsets, &target);
        }
        assert!(residuals.windows(2).all(|w| w[1] <= w[0] + 1e-6), "{residuals:?}");
        assert!(*residuals.last().unwrap() < DEFLICKER_THRESHOLD_EV / 4.0, "{residuals:?}");
        // The ends were corrected by flicker only, not pulled flat: the end offsets stay small.
        assert!(offsets[0].abs() < 0.5 && offsets[59].abs() < 0.5, "{} {}", offsets[0], offsets[59]);
        let m = render(&offsets);
        let max_step = m.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(max_step < 0.12, "{max_step}");
        // The target never moved: a re-run on the corrected curve with the same target is a no-op.
        let again = deflicker_step(&m, &offsets, &target);
        assert!(again.iter().zip(&offsets).all(|(a, b)| (a - b).abs() < 0.03));
    }

    #[test]
    fn linear_edges_keep_a_line_and_mirror_flattens_it() {
        let ramp: Vec<f32> = (0..30).map(|i| i as f32 * 0.1).collect();
        let lin = gaussian_smooth_edge(&ramp, 3.0, Edge::Linear);
        assert!(lin.iter().zip(&ramp).all(|(a, b)| (a - b).abs() < 1e-4));
        let mir = gaussian_smooth_edge(&ramp, 3.0, Edge::Mirror);
        assert!((mir[0] - ramp[0]).abs() > 0.1 && (mir[29] - ramp[29]).abs() > 0.1);
        assert_eq!(gaussian_smooth(&ramp, 3.0), mir);
        let c = gaussian_smooth_edge(&[2.0; 5], 40.0, Edge::Linear);
        assert!(c.iter().all(|v| (v - 2.0).abs() < 1e-4));
        assert_eq!(gaussian_smooth_edge(&[1.0], 2.0, Edge::Linear).len(), 1);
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
    #[test]
    fn a_short_ramp_keeps_its_end_with_linear_edges() {
        // Fable R2 B3: when the fit window covered the whole series, the right line was anchored at frame 0.
        for (n, sigma) in [(10usize, 5.0_f32), (11, 5.0), (30, 20.0), (3, 5.0)] {
            let ramp: Vec<f32> = (0..n).map(|i| 0.1 * i as f32).collect();
            let out = gaussian_smooth_edge(&ramp, sigma, Edge::Linear);
            for (a, b) in ramp.iter().zip(&out) {
                assert!((a - b).abs() < 1e-4, "n={n} sigma={sigma}: {a} -> {b}");
            }
        }
    }

}
