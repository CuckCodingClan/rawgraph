//! Near-duplicate / burst grouping and "Show similar" for the gallery (#143, part G). Pure logic, no Slint
//! types: `gallery.rs` (`View::select_grouped`) calls it, `main.rs` turns the result into tile badges.
//!
//! * Group = images linked by capture time (within [`BURST_MS`]) OR by perceptual hash
//!   (`distance <= NEAR_DUPLICATE`), transitively (union-find): a burst is a chain, not a clique.
//! * Best of a group ([`best_of`]): fewest faces with closed eyes (unknown counts as 0, so images the
//!   face pass has not seen yet are neither favoured nor punished), then the highest sharpness (unknown
//!   is the lowest), then the first one in list order.
//! * Show similar ([`similar_to`]): images within `2 * NEAR_DUPLICATE` of the clicked one, closest first.

use std::collections::{HashMap, HashSet};

use rawgraph_core::content::similar::{distance, NEAR_DUPLICATE};
use rawgraph_core::ImageId;

/// Pictures taken at most this far apart (ms) belong to one burst.
pub const BURST_MS: u64 = 2000;

/// "Show similar" keeps images up to this hash distance from the clicked one.
pub const SIMILAR_RADIUS: u32 = 2 * NEAR_DUPLICATE;

/// The gallery's "Show similar" restriction: the clicked image and its hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimilarTo {
    pub hash: u64,
    /// File name without extension, for the banner.
    pub stem: String,
}

/// What grouping and best-of need to know about one image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shot {
    pub id: ImageId,
    pub hash: Option<u64>,
    pub time_ms: Option<i64>,
    /// Faces with closed eyes (`CaptureInfo.eyes_closed`).
    pub eyes_closed: Option<u16>,
    pub sharpness: Option<f32>,
}

struct Dsu {
    parent: Vec<usize>,
}

impl Dsu {
    fn new(n: usize) -> Self {
        Self { parent: (0..n).collect() }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    /// The smaller index stays the root, so a set's root is always its first member in input order.
    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.parent[ra.max(rb)] = ra.min(rb);
        }
    }
}

/// Groups of at least two images that are bursts (capture times within [`BURST_MS`]) or near-duplicates
/// (`distance <= NEAR_DUPLICATE`), linked transitively. Images without a time / hash only link through the
/// other one. Groups are ordered by their first member, members keep the input order; images that belong
/// to no group are not returned.
pub fn near_duplicate_groups(images: &[(ImageId, Option<u64>, Option<i64>)]) -> Vec<Vec<ImageId>> {
    let n = images.len();
    let mut dsu = Dsu::new(n);
    // Time: neighbours in time order are enough, a burst is a chain.
    let mut timed: Vec<(i64, usize)> = images.iter().enumerate().filter_map(|(i, im)| im.2.map(|t| (t, i))).collect();
    timed.sort_unstable();
    for w in timed.windows(2) {
        if w[1].0.abs_diff(w[0].0) <= BURST_MS {
            dsu.union(w[0].1, w[1].1);
        }
    }
    // Hash: every pair (cheap popcount; pairs already in one group are skipped).
    let hashed: Vec<(usize, u64)> = images.iter().enumerate().filter_map(|(i, im)| im.1.map(|h| (i, h))).collect();
    for (k, &(i, a)) in hashed.iter().enumerate() {
        for &(j, b) in &hashed[k + 1..] {
            if distance(a, b) <= NEAR_DUPLICATE && dsu.find(i) != dsu.find(j) {
                dsu.union(i, j);
            }
        }
    }
    let mut sets: Vec<Vec<ImageId>> = vec![Vec::new(); n];
    for (i, im) in images.iter().enumerate() {
        let root = dsu.find(i);
        sets[root].push(im.0);
    }
    sets.retain(|s| s.len() > 1);
    sets
}

/// The image to keep of a group: fewest closed eyes, then the sharpest, then the first. `None` for an empty group.
pub fn best_of(group: &[Shot]) -> Option<ImageId> {
    let key = |s: &Shot| (s.eyes_closed.unwrap_or(0), s.sharpness.filter(|v| v.is_finite()).unwrap_or(f32::NEG_INFINITY));
    let mut best: Option<(&Shot, (u16, f32))> = None;
    for s in group {
        let k = key(s);
        let better = best.is_none_or(|(_, b)| k.0 < b.0 || (k.0 == b.0 && k.1 > b.1));
        if better {
            best = Some((s, k));
        }
    }
    best.map(|(s, _)| s.id)
}

/// "Show similar": the candidates within [`SIMILAR_RADIUS`] of `anchor` with their distance, closest first
/// (equal distances keep the input order). Candidates without a hash never match; the clicked image itself
/// is in the list (distance 0, first) when it is among the candidates.
pub fn similar_to(anchor: u64, candidates: &[(ImageId, Option<u64>)]) -> Vec<(ImageId, u32)> {
    let mut out: Vec<(ImageId, u32)> = candidates
        .iter()
        .filter_map(|(id, hash)| {
            let d = distance(anchor, (*hash)?);
            (d <= SIMILAR_RADIUS).then_some((*id, d))
        })
        .collect();
    out.sort_by_key(|(_, d)| *d);
    out
}

/// `ids` in the order of `sorted` restricted to the similar images, closest first. `sorted` is the list in the
/// user's sort order, so images at the same distance keep that order.
pub fn similar_order(sorted: &[ImageId], order: &[(ImageId, u32)]) -> Vec<ImageId> {
    let rank: HashMap<ImageId, u32> = order.iter().copied().collect();
    let mut out: Vec<ImageId> = sorted.iter().copied().filter(|id| rank.contains_key(id)).collect();
    out.sort_by_key(|id| rank[id]);
    out
}

/// The grouping inputs of `ids` read from the project (unknown images are skipped).
pub fn shots(p: &rawgraph_project::Project, ids: &[ImageId]) -> Vec<Shot> {
    ids.iter()
        .filter_map(|id| {
            let c = &p.image(*id)?.capture;
            Some(Shot { id: *id, hash: c.sim_hash, time_ms: c.captured_unix_ms, eyes_closed: c.eyes_closed, sharpness: c.sharpness })
        })
        .collect()
}

/// Result of [`analyse`] for one list of images.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grouping {
    /// Every grouped image -> (group number, group size).
    pub members: HashMap<ImageId, (usize, usize)>,
    /// Images "Best of each group" leaves out (empty when it is off).
    pub rejected: HashSet<ImageId>,
}

/// Groups `shots` and, with `best_only`, marks all but the best image of each group as rejected.
pub fn analyse(shots: &[Shot], best_only: bool) -> Grouping {
    let tuples: Vec<(ImageId, Option<u64>, Option<i64>)> = shots.iter().map(|s| (s.id, s.hash, s.time_ms)).collect();
    let by_id: HashMap<ImageId, &Shot> = shots.iter().map(|s| (s.id, s)).collect();
    let mut out = Grouping::default();
    for (number, group) in near_duplicate_groups(&tuples).into_iter().enumerate() {
        for id in &group {
            out.members.insert(*id, (number, group.len()));
        }
        if best_only {
            let members: Vec<Shot> = group.iter().filter_map(|id| by_id.get(id).map(|s| **s)).collect();
            if let Some(best) = best_of(&members) {
                out.rejected.extend(group.iter().copied().filter(|id| *id != best));
            }
        }
    }
    out
}

/// Tile badges: the group size on the first image of each group in `rows` (the order shown).
pub fn badges(rows: &[ImageId], grouping: &Grouping) -> HashMap<ImageId, usize> {
    let mut seen = HashSet::new();
    let mut out = HashMap::new();
    for id in rows {
        if let Some(&(group, size)) = grouping.members.get(id) {
            if seen.insert(group) {
                out.insert(*id, size);
            }
        }
    }
    out
}

/// Text of the "Show similar" banner: `Similar to IMG_1234 (14)`.
pub fn banner_text(stem: &str, count: usize) -> String {
    format!("Similar to {stem} ({count})")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u64) -> ImageId {
        ImageId(n)
    }

    fn ids(v: &[u64]) -> Vec<ImageId> {
        v.iter().map(|n| ImageId(*n)).collect()
    }

    /// `base` with exactly `d` bits flipped (checked against the real distance).
    fn at(base: u64, d: u32) -> u64 {
        let h = base ^ ((1u64 << d) - 1);
        assert_eq!(distance(base, h), d, "test assumes a Hamming distance");
        h
    }

    fn shot(n: u64, eyes: Option<u16>, sharp: Option<f32>) -> Shot {
        Shot { id: id(n), hash: None, time_ms: None, eyes_closed: eyes, sharpness: sharp }
    }

    #[test]
    fn bursts_chain_by_time_within_two_seconds() {
        let g = near_duplicate_groups(&[(id(1), None, Some(0)), (id(2), None, Some(1500)), (id(3), None, Some(3500)), (id(4), None, Some(10_000)), (id(5), None, None)]);
        assert_eq!(g, vec![ids(&[1, 2, 3])], "a chain of gaps <= 2 s is one burst; 4 and 5 stay alone");
        let edge = near_duplicate_groups(&[(id(1), None, Some(0)), (id(2), None, Some(2000)), (id(3), None, Some(4001))]);
        assert_eq!(edge, vec![ids(&[1, 2])], "2000 ms is inside, 2001 ms is outside");
    }

    #[test]
    fn time_order_does_not_depend_on_input_order() {
        let g = near_duplicate_groups(&[(id(1), None, Some(5000)), (id(2), None, Some(0)), (id(3), None, Some(1000)), (id(4), None, Some(6000))]);
        assert_eq!(g, vec![ids(&[1, 4]), ids(&[2, 3])]);
    }

    #[test]
    fn near_duplicates_group_by_hash_distance() {
        let g = near_duplicate_groups(&[(id(1), Some(0), None), (id(2), Some(at(0, NEAR_DUPLICATE)), None), (id(3), Some(u64::MAX), None), (id(4), None, None)]);
        assert_eq!(g, vec![ids(&[1, 2])]);
        let far = near_duplicate_groups(&[(id(1), Some(0), None), (id(2), Some(at(0, NEAR_DUPLICATE + 1)), None)]);
        assert!(far.is_empty(), "one bit over the threshold is not a duplicate");
    }

    #[test]
    fn time_and_hash_links_join_into_one_group() {
        // 1-2 by time, 2-3 by hash, 4 unrelated.
        let g = near_duplicate_groups(&[(id(1), None, Some(0)), (id(2), Some(0), Some(1000)), (id(3), Some(at(0, 1)), Some(60_000)), (id(4), Some(u64::MAX), Some(120_000))]);
        assert_eq!(g, vec![ids(&[1, 2, 3])]);
    }

    #[test]
    fn groups_are_ordered_by_first_member_and_singletons_are_left_out() {
        let g = near_duplicate_groups(&[(id(9), None, Some(100_000)), (id(7), None, Some(0)), (id(8), None, Some(100_500)), (id(6), None, Some(500)), (id(5), None, Some(900_000))]);
        assert_eq!(g, vec![ids(&[9, 8]), ids(&[7, 6])]);
        assert!(near_duplicate_groups(&[]).is_empty());
    }

    #[test]
    fn best_of_prefers_open_eyes_over_sharpness() {
        let group = [shot(1, Some(1), Some(90.0)), shot(2, Some(0), Some(40.0)), shot(3, Some(0), Some(55.0)), shot(4, Some(2), Some(99.0))];
        assert_eq!(best_of(&group), Some(id(3)), "fewest closed eyes first, then the sharpest of those");
    }

    #[test]
    fn best_of_unknowns_and_ties() {
        // Unknown eyes count as 0 (not punished), unknown sharpness is the lowest, a full tie keeps the first.
        assert_eq!(best_of(&[shot(1, Some(1), Some(80.0)), shot(2, None, Some(10.0))]), Some(id(2)));
        assert_eq!(best_of(&[shot(1, None, None), shot(2, None, Some(1.0))]), Some(id(2)));
        assert_eq!(best_of(&[shot(1, None, Some(f32::NAN)), shot(2, None, None)]), Some(id(1)));
        assert_eq!(best_of(&[shot(1, Some(0), Some(5.0)), shot(2, Some(0), Some(5.0))]), Some(id(1)));
        assert_eq!(best_of(&[]), None);
    }

    fn burst() -> Vec<Shot> {
        let t = |n: u64, ms: i64, eyes: u16, sharp: f32| Shot { id: id(n), hash: None, time_ms: Some(ms), eyes_closed: Some(eyes), sharpness: Some(sharp) };
        vec![t(1, 0, 1, 90.0), t(2, 500, 0, 30.0), t(3, 1000, 0, 60.0), t(4, 50_000, 0, 10.0)]
    }

    #[test]
    fn analyse_keeps_everything_without_best_of() {
        let g = analyse(&burst(), false);
        assert!(g.rejected.is_empty());
        assert_eq!((g.members[&id(1)], g.members[&id(3)]), ((0, 3), (0, 3)));
        assert!(!g.members.contains_key(&id(4)));
    }

    #[test]
    fn analyse_best_of_rejects_the_rest_of_each_group() {
        let g = analyse(&burst(), true);
        let mut rejected: Vec<u64> = g.rejected.iter().map(|i| i.0).collect();
        rejected.sort_unstable();
        assert_eq!(rejected, vec![1, 2], "3 has open eyes and is the sharpest of those; the single image 4 is never dropped");
    }

    #[test]
    fn badge_sits_on_the_first_listed_image_of_each_group() {
        let g = analyse(&burst(), false);
        let b = badges(&ids(&[3, 4, 1, 2]), &g);
        assert_eq!((b.get(&id(3)), b.get(&id(1)), b.get(&id(2)), b.get(&id(4))), (Some(&3), None, None, None));
        // With best-of the survivor is the only listed image of its group and still shows the full size.
        let best = analyse(&burst(), true);
        let rows: Vec<ImageId> = ids(&[1, 2, 3, 4]).into_iter().filter(|i| !best.rejected.contains(i)).collect();
        assert_eq!(rows, ids(&[3, 4]));
        assert_eq!(badges(&rows, &best).get(&id(3)), Some(&3));
    }

    #[test]
    fn similar_is_sorted_by_distance_within_twice_the_duplicate_threshold() {
        let anchor = 0u64;
        let cands = [
            (id(1), Some(at(0, 2 * NEAR_DUPLICATE))),
            (id(2), Some(at(0, 2 * NEAR_DUPLICATE + 1))),
            (id(3), None),
            (id(4), Some(at(0, 1))),
            (id(5), Some(anchor)),
            (id(6), Some(at(0, 1))),
        ];
        let got = similar_to(anchor, &cands);
        assert_eq!(got, vec![(id(5), 0), (id(4), 1), (id(6), 1), (id(1), 2 * NEAR_DUPLICATE)]);
        assert!(similar_to(anchor, &[]).is_empty());
    }

    #[test]
    fn similar_order_follows_distance_then_the_user_sort() {
        let sorted = ids(&[1, 2, 3, 4, 5]);
        let order = [(id(4), 0), (id(2), 3), (id(5), 3), (id(9), 1)];
        assert_eq!(similar_order(&sorted, &order), ids(&[4, 2, 5]), "9 is not listed, 1 and 3 are not similar; 2 before 5 as sorted");
        assert!(similar_order(&sorted, &[]).is_empty());
    }

    #[test]
    fn banner_names_the_image_and_the_count() {
        assert_eq!(banner_text("IMG_1234", 14), "Similar to IMG_1234 (14)");
    }
}
