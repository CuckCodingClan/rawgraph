//! Automatic keyframes: Douglas-Peucker on a curve (vertical deviation from the chord).

fn clean(values: &[f32]) -> Vec<f32> {
    values.iter().map(|v| if v.is_finite() { *v } else { 0.0 }).collect()
}

/// Indices in the order Douglas-Peucker would pick them after the two ends, each with the deviation
/// it removed. Greedy: always the point that deviates most from its current chord.
fn split_order(v: &[f32]) -> Vec<(usize, f32)> {
    let n = v.len();
    let mut out = Vec::new();
    if n < 3 {
        return out;
    }
    // Segments (lo, hi) with their worst point; picking the global maximum each time.
    let worst = |lo: usize, hi: usize| -> Option<(usize, f32)> {
        if hi <= lo + 1 {
            return None;
        }
        let (a, b) = (v[lo] as f64, v[hi] as f64);
        (lo + 1..hi)
            .map(|i| {
                let t = (i - lo) as f64 / (hi - lo) as f64;
                (i, (v[i] as f64 - (a + (b - a) * t)).abs() as f32)
            })
            .max_by(|x, y| x.1.total_cmp(&y.1).then(y.0.cmp(&x.0)))
    };
    let mut segs: Vec<(usize, usize, usize, f32)> = Vec::new();
    if let Some((i, d)) = worst(0, n - 1) {
        segs.push((0, n - 1, i, d));
    }
    while !segs.is_empty() {
        let k = (0..segs.len()).max_by(|a, b| segs[*a].3.total_cmp(&segs[*b].3).then(segs[*b].2.cmp(&segs[*a].2))).unwrap();
        let (lo, hi, i, d) = segs.swap_remove(k);
        out.push((i, d));
        for (a, b) in [(lo, i), (i, hi)] {
            if let Some((j, dj)) = worst(a, b) {
                segs.push((a, b, j, dj));
            }
        }
    }
    out
}

/// Keyframes (sorted frame indices) so that the straight lines between them stay within `tolerance`
/// of `values`. The first and last frame are always keyframes. Non-finite values count as 0.
pub fn auto_keyframes_tolerance(values: &[f32], tolerance: f32) -> Vec<usize> {
    let n = values.len();
    if n == 0 {
        return Vec::new();
    }
    let tol = if tolerance.is_finite() { tolerance.max(0.0) } else { 0.0 };
    let mut keys = vec![0, n - 1];
    for (i, d) in split_order(&clean(values)) {
        if d > tol {
            keys.push(i);
        }
    }
    finish(keys)
}

/// About `target` keyframes (at least the two ends, at most all frames): the most important points
/// first. Fewer come back when the curve is already exactly represented by fewer.
pub fn auto_keyframes_count(values: &[f32], target: usize) -> Vec<usize> {
    let n = values.len();
    if n == 0 {
        return Vec::new();
    }
    let mut keys = vec![0, n - 1];
    let v = clean(values);
    // Deviations at rounding-noise level mean "already a straight line".
    let eps = 1e-6 * v.iter().fold(1.0f32, |m, x| m.max(x.abs()));
    for (i, d) in split_order(&v) {
        if keys.len() >= target.max(2) || d <= eps {
            break;
        }
        keys.push(i);
    }
    finish(keys)
}

fn finish(mut keys: Vec<usize>) -> Vec<usize> {
    keys.sort_unstable();
    keys.dedup();
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straight_line_needs_only_the_ends() {
        let v: Vec<f32> = (0..50).map(|i| i as f32 * 0.1).collect();
        assert_eq!(auto_keyframes_tolerance(&v, 0.001), vec![0, 49]);
        assert_eq!(auto_keyframes_count(&v, 10), vec![0, 49]);
    }

    #[test]
    fn corner_is_found() {
        let v: Vec<f32> = (0..21).map(|i| if i <= 10 { i as f32 } else { 20.0 - i as f32 }).collect();
        assert_eq!(auto_keyframes_tolerance(&v, 0.1), vec![0, 10, 20]);
        assert_eq!(auto_keyframes_count(&v, 3), vec![0, 10, 20]);
    }

    #[test]
    fn tolerance_bounds_the_error_and_shrinks_with_it() {
        let v: Vec<f32> = (0..200).map(|i| (i as f32 * 0.07).sin() * 2.0).collect();
        let mut last = usize::MAX;
        for tol in [0.01f32, 0.05, 0.2, 0.8] {
            let k = auto_keyframes_tolerance(&v, tol);
            assert!(k.len() <= last);
            last = k.len();
            assert_eq!((k[0], *k.last().unwrap()), (0, 199));
            for w in k.windows(2) {
                for i in w[0]..=w[1] {
                    let t = (i - w[0]) as f32 / (w[1] - w[0]) as f32;
                    let line = v[w[0]] + (v[w[1]] - v[w[0]]) * t;
                    assert!((line - v[i]).abs() <= tol + 1e-4, "tol {tol} at {i}");
                }
            }
        }
    }

    #[test]
    fn count_target_is_respected() {
        let v: Vec<f32> = (0..100).map(|i| (i as f32 * 0.2).sin()).collect();
        for t in [2usize, 3, 7, 20] {
            let k = auto_keyframes_count(&v, t);
            assert_eq!(k.len(), t);
            assert_eq!((k[0], *k.last().unwrap()), (0, 99));
            assert!(k.windows(2).all(|w| w[0] < w[1]));
        }
        assert_eq!(auto_keyframes_count(&v, 0).len(), 2);
        assert_eq!(auto_keyframes_count(&v, 1000).len(), 100);
    }

    #[test]
    fn tiny_inputs() {
        assert!(auto_keyframes_tolerance(&[], 0.1).is_empty());
        assert_eq!(auto_keyframes_tolerance(&[1.0], 0.1), vec![0]);
        assert_eq!(auto_keyframes_tolerance(&[1.0, 2.0], 0.1), vec![0, 1]);
        assert_eq!(auto_keyframes_count(&[5.0, f32::NAN, 1.0], 3), vec![0, 1, 2]);
        assert_eq!(auto_keyframes_tolerance(&[0.0, 1.0, 0.0], f32::NAN), vec![0, 1, 2]);
    }
}
