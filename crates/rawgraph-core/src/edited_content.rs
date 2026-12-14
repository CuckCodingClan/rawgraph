//! Content values measured on the EDITED picture at the input of a Metadata Filter (#143 part D).
//!
//! The Metadata Filter option "Measure on: Edited" needs, per (filter node, image), the content values
//! of the picture the filter receives. Rendering is slow and must never happen inside the synchronous
//! collection query, so the values live in an [`EditedStore`] that a background job fills (the job is in
//! the engine / the app) and that [`crate::graph`] only READS while it routes an image:
//!
//! * a value that is in the store is used;
//! * a value that is not (yet) there is *pending* and takes the filter's "Missing metadata" rule;
//! * every entry remembers the fingerprint of the upstream graph it was measured for, so the job can tell
//!   a fresh entry from an outdated one. An outdated entry stays in use until its replacement arrives (the
//!   gallery does not flip to "missing" for the minutes a slow re-measure takes); it is dropped when the
//!   filter no longer measures on the edited picture, is deleted, or the project changes.
//!
//! One process-wide store ([`global`]) is consulted by every membership query (gallery, viewer, export), so
//! they cannot disagree. Only the non-AI content keys are supported on the edited picture; the AI values
//! (persons, faces, sky, subject brightness) always come from the source picture.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, PoisonError, RwLock};

use crate::capture::Measure;
use crate::content::ContentStats;
use crate::graph::{ImageId, Node, NodeId, NodeKind};

/// Long edge, in pixels, of the picture the edited values are measured on. Smaller than the 1024 px of
/// the source values: the filter input is rendered through the whole upstream graph for every image, and
/// this is what keeps that bearable. Sharpness and noise are therefore not exactly comparable to the
/// source values; brightness, colour and clipping hardly differ.
pub const EDITED_LONG_EDGE: u32 = 512;

/// Bump when the way edited values are measured changes (part of the fingerprint: recomputed once).
pub const EDITED_VERSION: u32 = 1;

/// The `measure_on` choice index of "Edited (this node's input)".
pub const MEASURE_ON_EDITED: usize = 1;

/// Below this hue strength the picture has no dominant hue and Hue counts as missing (the contract of the
/// content values: `hue_strength < 10`).
pub const HUE_MIN_STRENGTH: f32 = 10.0;

/// Whether the key is one of the content keys that can be measured on the edited picture: every content
/// key except the AI ones.
pub fn measures_on_edited(m: Measure) -> bool {
    matches!(
        m,
        Measure::Brightness
            | Measure::Saturation
            | Measure::Hue
            | Measure::HueStrength
            | Measure::Contrast
            | Measure::ClipHigh
            | Measure::ClipLow
            | Measure::Warmth
            | Measure::Sharpness
            | Measure::Noise
            | Measure::Colourfulness
    )
}

/// Whether the Metadata Filter `n` measures its key on the edited picture for `image`: the option is on
/// and the key supports it. Anything else (other nodes, AI keys, "Source picture") reads the source values.
pub fn node_uses_edited(n: &Node, image: ImageId) -> bool {
    n.kind == NodeKind::MetadataSplit
        && n.choice("measure_on", image) == MEASURE_ON_EDITED
        && Measure::from_index(n.choice("measure", image)).is_some_and(measures_on_edited)
}

/// The value of key `m` in `stats`; `None` where the source values would be missing too (an unsupported
/// key, a non-finite number, or a Hue without a dominant hue).
pub fn stats_value(stats: &ContentStats, m: Measure) -> Option<f32> {
    let v = match m {
        Measure::Brightness => stats.brightness,
        Measure::Saturation => stats.saturation,
        Measure::Hue => {
            if stats.hue_strength < HUE_MIN_STRENGTH {
                return None;
            }
            stats.hue
        }
        Measure::HueStrength => stats.hue_strength,
        Measure::Contrast => stats.contrast,
        Measure::ClipHigh => stats.clip_high,
        Measure::ClipLow => stats.clip_low,
        Measure::Warmth => stats.warmth,
        Measure::Sharpness => stats.sharpness,
        Measure::Noise => stats.noise,
        Measure::Colourfulness => stats.colourfulness,
        _ => return None,
    };
    v.is_finite().then_some(v)
}

struct Entry {
    /// Fingerprint of the upstream graph the values were measured for.
    fingerprint: u64,
    stats: ContentStats,
}

/// Measured values by (filter node, image). `revision` moves whenever an answer of [`EditedStore::value`]
/// can have changed, so callers can tell cheaply that a collection must be queried again.
#[derive(Default)]
pub struct EditedStore {
    entries: RwLock<HashMap<(NodeId, ImageId), Entry>>,
    revision: AtomicU64,
}

impl EditedStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn bump(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    /// Changes whenever a stored value was added, changed or removed.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// The stored values of the filter for the image, whatever fingerprint they were measured for.
    pub fn get(&self, node: NodeId, image: ImageId) -> Option<ContentStats> {
        self.entries.read().unwrap_or_else(PoisonError::into_inner).get(&(node, image)).map(|e| e.stats.clone())
    }

    /// Key `m` of the stored values (no copy of the whole record); `None` = pending or missing.
    pub fn value(&self, node: NodeId, image: ImageId, m: Measure) -> Option<f32> {
        self.entries.read().unwrap_or_else(PoisonError::into_inner).get(&(node, image)).and_then(|e| stats_value(&e.stats, m))
    }

    /// Whether the stored values were measured for exactly this upstream fingerprint.
    pub fn is_fresh(&self, node: NodeId, image: ImageId, fingerprint: u64) -> bool {
        self.entries.read().unwrap_or_else(PoisonError::into_inner).get(&(node, image)).is_some_and(|e| e.fingerprint == fingerprint)
    }

    /// Stores the values measured for `fingerprint`, replacing older ones. The revision moves only when
    /// the numbers changed: an edit upstream that does not change them refreshes nothing.
    pub fn put(&self, node: NodeId, image: ImageId, fingerprint: u64, stats: ContentStats) {
        let mut map = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        let changed = map.get(&(node, image)).is_none_or(|e| e.stats != stats);
        map.insert((node, image), Entry { fingerprint, stats });
        drop(map);
        if changed {
            self.bump();
        }
    }

    /// Keeps the entries `keep` accepts (a filter deleted or switched back to the source picture, an image
    /// that left its input). Returns how many were dropped.
    pub fn retain(&self, keep: impl Fn(NodeId, ImageId) -> bool) -> usize {
        let mut map = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        let before = map.len();
        map.retain(|(n, i), _| keep(*n, *i));
        let dropped = before - map.len();
        drop(map);
        if dropped > 0 {
            self.bump();
        }
        dropped
    }

    /// Forgets everything (another project).
    pub fn clear(&self) {
        self.retain(|_, _| false);
    }

    pub fn len(&self) -> usize {
        self.entries.read().unwrap_or_else(PoisonError::into_inner).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The store every membership query reads.
pub fn global() -> &'static EditedStore {
    static STORE: OnceLock<EditedStore> = OnceLock::new();
    STORE.get_or_init(EditedStore::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: NodeId = NodeId(7);
    const A: ImageId = ImageId(1);
    const B: ImageId = ImageId(2);

    fn bright(v: f32) -> ContentStats {
        ContentStats { brightness: v, ..Default::default() }
    }

    #[test]
    fn only_the_non_ai_content_keys_can_be_measured_on_the_edited_picture() {
        for m in [Measure::Brightness, Measure::Hue, Measure::Noise, Measure::Colourfulness, Measure::ClipLow] {
            assert!(measures_on_edited(m), "{m:?}");
        }
        for m in [Measure::Persons, Measure::Faces, Measure::SkyShare, Measure::SubjectBrightness, Measure::Iso, Measure::Keyword] {
            assert!(!measures_on_edited(m), "{m:?}");
        }
    }

    #[test]
    fn stats_value_follows_the_key_and_the_hue_rule() {
        let s = ContentStats { brightness: 40.0, hue: 200.0, hue_strength: 30.0, ..Default::default() };
        assert_eq!(stats_value(&s, Measure::Brightness), Some(40.0));
        assert_eq!(stats_value(&s, Measure::Hue), Some(200.0));
        let weak = ContentStats { hue: 200.0, hue_strength: 9.0, ..Default::default() };
        assert_eq!(stats_value(&weak, Measure::Hue), None, "no dominant hue counts as missing");
        assert_eq!(stats_value(&weak, Measure::HueStrength), Some(9.0));
        assert_eq!(stats_value(&s, Measure::Persons), None, "AI keys are not in the stats");
        assert_eq!(stats_value(&bright(f32::NAN), Measure::Brightness), None);
    }

    #[test]
    fn values_are_keyed_by_filter_and_image_and_pending_until_put() {
        let store = EditedStore::new();
        assert_eq!(store.value(F, A, Measure::Brightness), None, "pending");
        store.put(F, A, 11, bright(60.0));
        assert_eq!(store.value(F, A, Measure::Brightness), Some(60.0));
        assert_eq!(store.value(F, B, Measure::Brightness), None, "another image is still pending");
        assert_eq!(store.value(NodeId(8), A, Measure::Brightness), None, "another filter has its own values");
    }

    #[test]
    fn a_changed_fingerprint_is_stale_but_the_old_value_stays_until_replaced() {
        let store = EditedStore::new();
        store.put(F, A, 11, bright(60.0));
        assert!(store.is_fresh(F, A, 11));
        assert!(!store.is_fresh(F, A, 12), "an edit upstream changed the fingerprint");
        assert_eq!(store.value(F, A, Measure::Brightness), Some(60.0), "the old value is still used");
        store.put(F, A, 12, bright(75.0));
        assert!(store.is_fresh(F, A, 12) && !store.is_fresh(F, A, 11));
        assert_eq!(store.value(F, A, Measure::Brightness), Some(75.0));
    }

    #[test]
    fn the_revision_moves_only_when_an_answer_changed() {
        let store = EditedStore::new();
        let r0 = store.revision();
        store.put(F, A, 1, bright(50.0));
        let r1 = store.revision();
        assert_ne!(r0, r1);
        store.put(F, A, 2, bright(50.0));
        assert_eq!(store.revision(), r1, "same numbers under a new fingerprint: nothing to refresh");
        assert!(store.is_fresh(F, A, 2));
        store.put(F, A, 3, bright(51.0));
        assert_ne!(store.revision(), r1);
    }

    #[test]
    fn retain_drops_deleted_filters_and_clear_drops_everything() {
        let store = EditedStore::new();
        store.put(F, A, 1, bright(10.0));
        store.put(F, B, 1, bright(20.0));
        store.put(NodeId(9), A, 1, bright(30.0));
        let rev = store.revision();
        assert_eq!(store.retain(|n, _| n == F), 1);
        assert_ne!(store.revision(), rev);
        assert_eq!(store.len(), 2);
        let rev = store.revision();
        assert_eq!(store.retain(|_, _| true), 0);
        assert_eq!(store.revision(), rev, "nothing dropped, nothing to refresh");
        store.clear();
        assert!(store.is_empty());
    }

    #[test]
    fn node_uses_edited_needs_the_option_and_a_supported_key() {
        let mut g = crate::graph::Graph::new();
        let f = g.add_node(NodeKind::MetadataSplit, [0.0; 2]);
        let n = g.node_mut(f).unwrap();
        assert!(!node_uses_edited(n, A), "default: source picture");
        n.set_param("measure_on", A, 1.0);
        n.set_param("measure", A, Measure::Brightness as usize as f32);
        assert!(node_uses_edited(n, A));
        n.set_param("measure", A, Measure::Persons as usize as f32);
        assert!(!node_uses_edited(n, A), "AI values are always the source values");
        n.set_param("measure", A, Measure::Iso as usize as f32);
        assert!(!node_uses_edited(n, A), "only content keys");
    }
}
