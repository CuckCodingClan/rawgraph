//! The pure part of the first-frame driver: the pass plan and what one selection learns from the
//! renderer's observer events.

use rawgraph_core::ImageId;
use std::time::Instant;

use crate::render::{Observed, Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// RawGraph's caches for the image are emptied before every selection.
    Uncached(u32),
    /// Unmeasured pass that fills the caches for the cached pass.
    Warm,
    Cached(u32),
}

/// Per round: an uncached pass, then (unless `uncached_only`) an unmeasured warm-up pass and a cached pass.
pub fn build_plan(runs: u32, uncached_only: bool) -> Vec<Item> {
    let mut plan = Vec::new();
    for run in 1..=runs.max(1) {
        plan.push(Item::Uncached(run));
        if !uncached_only {
            plan.push(Item::Warm);
            plan.push(Item::Cached(run));
        }
    }
    plan
}

/// One selection of one image, filled in by the observer.
pub struct Selection {
    pub image: ImageId,
    pub at: Instant,
    pub item: Item,
    pub index: usize,
    /// Milliseconds and kind of the first picture of any kind.
    pub first: Option<(f32, &'static str)>,
    pub final_ms: Option<f32>,
    pub path: Option<&'static str>,
    pub worker_ms: f32,
}

impl Selection {
    pub fn new(image: ImageId, item: Item, index: usize) -> Self {
        Self { image, at: Instant::now(), item, index, first: None, final_ms: None, path: None, worker_ms: 0.0 }
    }

    pub fn is_done(&self) -> bool {
        self.first.is_some() && self.final_ms.is_some()
    }
}

fn path_name(p: Path) -> &'static str {
    match p {
        Path::Gpu => "GPU",
        Path::Cpu => "CPU",
    }
}

/// Applies one renderer event that happened `ms` after the selection. Returns the error text of a
/// failed render of the selected image.
pub fn apply_event(sel: &mut Selection, event: Observed, ms: f32) -> Option<String> {
    match event {
        Observed::Placeholder { image, source } if image == sel.image => {
            sel.first.get_or_insert((ms, source));
        }
        Observed::Preview { image } if image == sel.image => {
            sel.first.get_or_insert((ms, "preview"));
        }
        Observed::Final { image, path, worker_ms } if image == sel.image => {
            sel.first.get_or_insert((ms, "final frame"));
            if sel.final_ms.is_none() {
                sel.final_ms = Some(ms);
                sel.path = Some(path_name(path));
                sel.worker_ms = worker_ms as f32;
            }
        }
        Observed::Failed { image, text } if image == sel.image => return Some(text),
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_follows_the_flags() {
        assert_eq!(build_plan(1, true), vec![Item::Uncached(1)]);
        assert_eq!(build_plan(2, true), vec![Item::Uncached(1), Item::Uncached(2)]);
        assert_eq!(build_plan(1, false), vec![Item::Uncached(1), Item::Warm, Item::Cached(1)]);
        assert_eq!(build_plan(0, false).len(), 3, "at least one round");
        assert_eq!(build_plan(3, false).len(), 9);
    }

    #[test]
    fn events_of_other_images_are_ignored_and_the_first_picture_wins() {
        let mut s = Selection::new(ImageId(7), Item::Cached(1), 0);
        assert_eq!(apply_event(&mut s, Observed::Preview { image: ImageId(8) }, 5.0), None);
        assert!(s.first.is_none());
        apply_event(&mut s, Observed::Placeholder { image: ImageId(7), source: "thumbnail" }, 3.0);
        apply_event(&mut s, Observed::Preview { image: ImageId(7) }, 40.0);
        assert_eq!(s.first, Some((3.0, "thumbnail")));
        assert!(!s.is_done());
        apply_event(&mut s, Observed::Final { image: ImageId(7), path: Path::Gpu, worker_ms: 90 }, 120.0);
        assert!(s.is_done());
        assert_eq!((s.final_ms, s.path, s.worker_ms), (Some(120.0), Some("GPU"), 90.0));
        // A later frame of the same image does not move the result.
        apply_event(&mut s, Observed::Final { image: ImageId(7), path: Path::Cpu, worker_ms: 5 }, 300.0);
        assert_eq!((s.final_ms, s.path), (Some(120.0), Some("GPU")));
    }

    #[test]
    fn without_a_preview_the_final_frame_is_the_first_picture() {
        let mut s = Selection::new(ImageId(1), Item::Uncached(1), 2);
        apply_event(&mut s, Observed::Final { image: ImageId(1), path: Path::Cpu, worker_ms: 10 }, 50.0);
        assert_eq!(s.first, Some((50.0, "final frame")));
        assert!(s.is_done());
    }

    #[test]
    fn a_failed_render_of_the_selected_image_is_reported() {
        let mut s = Selection::new(ImageId(1), Item::Warm, 0);
        assert_eq!(apply_event(&mut s, Observed::Failed { image: ImageId(1), text: "boom".into() }, 1.0), Some("boom".to_owned()));
        assert_eq!(apply_event(&mut s, Observed::Failed { image: ImageId(2), text: "other".into() }, 1.0), None);
    }
}
