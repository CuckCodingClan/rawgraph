//! A timelapse sequence: frames sorted by capture time.

/// One frame: an opaque id and its capture time (Unix milliseconds) when known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub id: u64,
    pub time_ms: Option<i64>,
}

/// A hole in the sequence: more time between two neighbours than the interval explains.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gap {
    /// Index of the frame before the hole (the hole lies between `after` and `after + 1`).
    pub after: usize,
    pub delta_ms: i64,
    /// Estimated number of missing frames.
    pub missing: usize,
}

/// Frames in capture order. Frames without a time follow the timed ones (by id); equal times keep id order.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Sequence {
    frames: Vec<Frame>,
}

impl Sequence {
    pub fn new(mut frames: Vec<Frame>) -> Self {
        frames.sort_by_key(|f| (f.time_ms.is_none(), f.time_ms.unwrap_or(0), f.id));
        // The same id may appear with different times: keep the first (earliest) of each.
        let mut seen = std::collections::HashSet::new();
        frames.retain(|f| seen.insert(f.id));
        Sequence { frames }
    }

    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn ids(&self) -> Vec<u64> {
        self.frames.iter().map(|f| f.id).collect()
    }

    /// Index of the frame with `id`.
    pub fn position(&self, id: u64) -> Option<usize> {
        self.frames.iter().position(|f| f.id == id)
    }

    /// Median time between neighbouring timed frames in milliseconds. Zero distances (several frames in
    /// the same second of a coarse clock) are ignored. `None` without at least one positive distance.
    pub fn interval_ms(&self) -> Option<f64> {
        let mut d: Vec<f64> = self
            .frames
            .windows(2)
            .filter_map(|w| Some((w[1].time_ms? - w[0].time_ms?) as f64))
            .filter(|d| *d > 0.0)
            .collect();
        if d.is_empty() {
            return None;
        }
        d.sort_by(|a, b| a.total_cmp(b));
        let n = d.len();
        Some(if n % 2 == 1 { d[n / 2] } else { (d[n / 2 - 1] + d[n / 2]) / 2.0 })
    }

    /// Holes: neighbours further apart than `factor` times the interval (`factor` at least 1.1).
    pub fn gaps(&self, factor: f64) -> Vec<Gap> {
        let Some(interval) = self.interval_ms() else { return Vec::new() };
        let factor = factor.max(1.1);
        self.frames
            .windows(2)
            .enumerate()
            .filter_map(|(i, w)| {
                let delta = w[1].time_ms? - w[0].time_ms?;
                (delta as f64 > interval * factor).then(|| Gap {
                    after: i,
                    delta_ms: delta,
                    missing: ((delta as f64 / interval).round() as usize).saturating_sub(1).max(1),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seq(times: &[Option<i64>]) -> Sequence {
        Sequence::new(times.iter().enumerate().map(|(i, t)| Frame { id: i as u64, time_ms: *t }).collect())
    }

    #[test]
    fn sorts_by_time_untimed_last() {
        let s = seq(&[Some(3000), None, Some(1000), Some(2000)]);
        assert_eq!(s.ids(), vec![2, 3, 0, 1]);
        assert_eq!(s.position(0), Some(2));
    }

    #[test]
    fn median_interval_ignores_outliers_and_zero() {
        let s = seq(&[Some(0), Some(0), Some(2000), Some(4000), Some(6000), Some(60000)]);
        assert_eq!(s.interval_ms(), Some(2000.0));
        assert_eq!(seq(&[Some(5)]).interval_ms(), None);
        assert_eq!(seq(&[None, None]).interval_ms(), None);
        let even = seq(&[Some(0), Some(1000), Some(3000)]);
        assert_eq!(even.interval_ms(), Some(1500.0));
    }

    #[test]
    fn finds_gaps_and_counts_missing() {
        let s = seq(&[Some(0), Some(1000), Some(2000), Some(5000), Some(6000), Some(7000)]);
        let g = s.gaps(1.5);
        assert_eq!(g, vec![Gap { after: 2, delta_ms: 3000, missing: 2 }]);
        assert!(seq(&[Some(0), Some(1000), Some(2000)]).gaps(1.5).is_empty());
        assert!(Sequence::default().gaps(1.5).is_empty());
    }

    #[test]
    fn duplicate_ids_collapse() {
        let s = Sequence::new(vec![Frame { id: 1, time_ms: Some(1) }, Frame { id: 1, time_ms: Some(1) }]);
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn duplicates_are_removed_even_when_not_adjacent() {
        let s = Sequence::new(vec![
            Frame { id: 1, time_ms: Some(10) },
            Frame { id: 2, time_ms: Some(5) },
            Frame { id: 1, time_ms: Some(20) },
        ]);
        assert_eq!(s.ids(), vec![2, 1]);
        assert_eq!(s.frames()[1].time_ms, Some(10));
    }
}
