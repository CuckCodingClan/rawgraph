//! Where the camera frames come from: the node's input evaluated by the engine, display
//! transformed exactly like the viewer (ACES, sRGB). The frontends only push a snapshot of
//! the graph; the render runs on the publisher thread, so the UI thread is never blocked and
//! only the newest snapshot is ever rendered (latest wins).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rawgraph_core::graph::Catalog;
use rawgraph_core::{Graph, ImageId, NodeId};
use rawgraph_engine::{CancelToken, Evaluator, ImageProvider};
use rawgraph_scopes::{DisplayTransform, ToneMap};

use crate::convert::{reduce_to_long_edge, Rgba};

/// Supplies pictures to the publisher.
pub trait VcamSource: Send + Sync {
    /// The newest picture and its version, or `None` when nothing is newer than `since`
    /// (the camera then repeats the last frame by itself) or there is nothing to show.
    fn frame(&self, long_edge: u32, since: Option<u64>) -> Option<(u64, Rgba)>;
    /// A problem worth showing next to the status (failed render), if any.
    fn problem(&self) -> Option<String> {
        None
    }
    /// Ends a render that is running right now and refuses further ones (the camera is stopping).
    fn cancel(&self) {}
}

/// The image the node shows: the selected photo while the node's collection carries it, else the
/// first member (for a Live Capture source its stable generated image). Same rule as the viewer.
pub fn pick_image(graph: &Graph, node: NodeId, selected: Option<ImageId>, provider: &dyn ImageProvider) -> Option<ImageId> {
    if let Some(image) = selected {
        if Evaluator::new().contains_output(graph, node, 0, image, provider) {
            return Some(image);
        }
    }
    let standalone = Catalog { images: &[], capture: &|_| None, memo: None };
    graph.members(node, 0, &standalone).first().copied().or(selected)
}

/// How long a pick stays valid while the graph and the selected image do not change (the
/// library behind the provider may change without the graph changing).
const REPICK_AFTER: Duration = Duration::from_secs(1);

/// How long a failed version is left alone before it is tried once more (a provider error may be
/// transient, e.g. "not decoded yet").
const RETRY_FAILED_AFTER: Duration = Duration::from_secs(1);

/// Whether the failure memo (`version`, when it failed) still blocks rendering `version` at `now`.
fn failure_blocks(failed: Option<(u64, Instant)>, version: u64, now: Instant) -> bool {
    failed.is_some_and(|(v, at)| v == version && now.saturating_duration_since(at) < RETRY_FAILED_AFTER)
}

/// Remembers the last [`pick_image`] result: the UI asks every tick, but the answer (an engine
/// membership query) only changes when the graph or the selected image does. Graph comparison is
/// cheap: nodes are shared copy-on-write, so equal graphs compare by pointer.
#[derive(Default)]
pub struct PickCache {
    last: Option<(Graph, Option<ImageId>, Option<ImageId>, Instant)>,
}

impl PickCache {
    /// The cached image while `graph` and `selected` are unchanged and `now` is within a second
    /// of the last real pick; otherwise `compute` runs and its answer is remembered.
    pub fn pick(&mut self, graph: &Graph, selected: Option<ImageId>, now: Instant, compute: impl FnOnce() -> Option<ImageId>) -> Option<ImageId> {
        if let Some((g, sel, image, at)) = &self.last {
            if *sel == selected && now.saturating_duration_since(*at) < REPICK_AFTER && g == graph {
                return *image;
            }
        }
        let image = compute();
        self.last = Some((graph.clone(), selected, image, now));
        image
    }
}

struct Snapshot {
    graph: Graph,
    node: NodeId,
    image: Option<ImageId>,
    revision: u64,
    paused: bool,
    version: u64,
}

/// [`VcamSource`] over the engine.
pub struct GraphSource {
    provider: Arc<dyn ImageProvider>,
    snap: Mutex<Snapshot>,
    eval: Mutex<Evaluator>,
    problem: Mutex<Option<String>>,
    /// Version whose render failed and when: not retried for a second, or until a new snapshot arrives.
    failed: Mutex<Option<(u64, Instant)>>,
    cancel: CancelToken,
}

impl GraphSource {
    pub fn new(provider: Arc<dyn ImageProvider>, graph: &Graph, node: NodeId) -> Self {
        GraphSource {
            provider,
            snap: Mutex::new(Snapshot { graph: graph.clone(), node, image: None, revision: 0, paused: false, version: 1 }),
            eval: Mutex::new(Evaluator::new()),
            problem: Mutex::new(None),
            failed: Mutex::new(None),
            cancel: CancelToken::new(),
        }
    }

    /// Pushes the current state; a changed snapshot becomes a new version, an equal one is ignored.
    /// Returns whether it changed.
    pub fn update(&self, graph: &Graph, node: NodeId, image: Option<ImageId>, revision: u64, paused: bool) -> bool {
        let mut s = self.snap.lock().unwrap_or_else(PoisonError::into_inner);
        if s.node == node && s.image == image && s.revision == revision && s.paused == paused && s.graph == *graph {
            return false;
        }
        s.graph = graph.clone();
        s.node = node;
        s.image = image;
        s.revision = revision;
        s.paused = paused;
        s.version += 1;
        true
    }
}

impl VcamSource for GraphSource {
    fn frame(&self, long_edge: u32, since: Option<u64>) -> Option<(u64, Rgba)> {
        self.frame_at(long_edge, since, &Instant::now)
    }

    fn problem(&self) -> Option<String> {
        self.problem.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl GraphSource {
    /// [`VcamSource::frame`] with the clock passed in (tests).
    fn frame_at(&self, long_edge: u32, since: Option<u64>, clock: &dyn Fn() -> Instant) -> Option<(u64, Rgba)> {
        let now = clock();
        let (graph, node, image, version) = {
            let s = self.snap.lock().unwrap_or_else(PoisonError::into_inner);
            if s.paused || since == Some(s.version) || self.cancel.is_cancelled() {
                return None;
            }
            if failure_blocks(*self.failed.lock().unwrap_or_else(PoisonError::into_inner), s.version, now) {
                return None;
            }
            (s.graph.clone(), s.node, s.image?, s.version)
        };
        let result = self.eval.lock().unwrap_or_else(PoisonError::into_inner).eval_image(&graph, node, image, &*self.provider, &self.cancel);
        match result {
            Ok(img) => {
                *self.problem.lock().unwrap_or_else(PoisonError::into_inner) = None;
                let (_, data) = DisplayTransform { exposure_ev: 0.0, tone_map: ToneMap::Aces2 }.apply_with_rgba8(&img);
                let rgba = Rgba { width: img.width(), height: img.height(), data };
                Some((version, reduce_to_long_edge(&rgba, long_edge)))
            }
            // A render cut short by `cancel` is not a failure of the graph.
            Err(_) if self.cancel.is_cancelled() => None,
            Err(e) => {
                *self.problem.lock().unwrap_or_else(PoisonError::into_inner) = Some(e.to_string());
                // The failed snapshot is not retried at once (the camera asks every frame), only
                // after a second or when something changes. The second counts from the END of the
                // failed render, so a slow failure is not retried at once either.
                *self.failed.lock().unwrap_or_else(PoisonError::into_inner) = Some((version, clock()));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::graph::generated_image;
    use rawgraph_core::{ImageBuf, NodeKind};

    struct Flat(f32);
    impl ImageProvider for Flat {
        fn image(&self, _: ImageId) -> Result<Arc<ImageBuf>, String> {
            let mut b = ImageBuf::new(8, 4);
            for px in b.data_mut().as_chunks_mut::<4>().0 {
                px.copy_from_slice(&[self.0, self.0, self.0, 1.0]);
            }
            Ok(Arc::new(b))
        }
    }

    fn graph() -> (Graph, NodeId, NodeId) {
        let mut g = Graph::new();
        let live = g.add_node(NodeKind::LiveCapture, [0.0; 2]);
        let cam = g.add_node(NodeKind::VirtualWebcam, [1.0; 2]);
        g.connect(live, cam, 0).unwrap();
        (g, live, cam)
    }

    #[test]
    fn the_node_shows_the_generated_image_of_its_live_source() {
        let (g, live, cam) = graph();
        let p = Flat(0.18);
        assert_eq!(pick_image(&g, cam, None, &p), Some(generated_image(live)));
        assert_eq!(pick_image(&g, cam, Some(ImageId(3)), &p), Some(generated_image(live)));
    }

    #[test]
    fn frames_are_versioned_and_only_new_ones_are_returned() {
        let (g, live, cam) = graph();
        let src = GraphSource::new(Arc::new(Flat(0.18)), &g, cam);
        // No image chosen yet: nothing to show.
        assert!(src.frame(8, None).is_none());
        assert!(src.update(&g, cam, Some(generated_image(live)), 1, false));
        let (v, rgba) = src.frame(8, None).expect("first frame");
        assert_eq!((rgba.width, rgba.height, rgba.data.len()), (8, 4, 8 * 4 * 4));
        assert!(rgba.data[0] > 20 && rgba.data[0] < 255 && rgba.data[3] == 255);
        // Nothing changed: no new frame, and the same snapshot is not a new version.
        assert!(src.frame(8, Some(v)).is_none());
        assert!(!src.update(&g, cam, Some(generated_image(live)), 1, false));
        // A new live revision is a new frame.
        assert!(src.update(&g, cam, Some(generated_image(live)), 2, false));
        assert!(src.frame(8, Some(v)).is_some());
    }

    /// Counts how often the picture is fetched; every fetch fails.
    struct Failing(std::sync::atomic::AtomicU32);
    impl ImageProvider for Failing {
        fn image(&self, _: ImageId) -> Result<Arc<ImageBuf>, String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Err("broken".to_owned())
        }
    }

    #[test]
    fn a_failed_render_is_not_retried_until_something_changes() {
        let (g, live, cam) = graph();
        let provider = Arc::new(Failing(Default::default()));
        let src = GraphSource::new(provider.clone(), &g, cam);
        src.update(&g, cam, Some(generated_image(live)), 1, false);
        let calls = || provider.0.load(std::sync::atomic::Ordering::Relaxed);
        assert!(src.frame(8, None).is_none());
        assert!(src.problem().is_some(), "the failure is shown");
        let first = calls();
        assert!(first >= 1);
        // The camera asks again for every frame: nothing is rendered again.
        for _ in 0..5 {
            assert!(src.frame(8, None).is_none());
        }
        assert_eq!(calls(), first, "the failed version is not retried");
        // A new snapshot (new live revision) gets one new attempt.
        src.update(&g, cam, Some(generated_image(live)), 2, false);
        assert!(src.frame(8, None).is_none());
        assert!(calls() > first);
    }

    #[test]
    fn a_failed_version_is_retried_after_a_second() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        assert!(!failure_blocks(None, 1, t0));
        assert!(failure_blocks(Some((1, t0)), 1, ms(999)));
        assert!(!failure_blocks(Some((1, t0)), 1, ms(1000)));
        assert!(!failure_blocks(Some((1, t0)), 2, ms(10)), "another version is never blocked");
        // End to end with a fake clock.
        let (g, live, cam) = graph();
        let provider = Arc::new(Failing(Default::default()));
        let src = GraphSource::new(provider.clone(), &g, cam);
        src.update(&g, cam, Some(generated_image(live)), 1, false);
        let calls = || provider.0.load(std::sync::atomic::Ordering::Relaxed);
        let at = std::cell::Cell::new(t0);
        let clock = || at.get();
        assert!(src.frame_at(8, None, &clock).is_none());
        let first = calls();
        at.set(ms(500));
        assert!(src.frame_at(8, None, &clock).is_none());
        assert_eq!(calls(), first);
        at.set(ms(1100));
        assert!(src.frame_at(8, None, &clock).is_none());
        assert!(calls() > first, "retried after a second");
    }

    /// Fails slowly: every fetch moves the test clock on by 1.5 s.
    struct SlowFailing(Arc<std::sync::atomic::AtomicU64>, std::sync::atomic::AtomicU32);
    impl ImageProvider for SlowFailing {
        fn image(&self, _: ImageId) -> Result<Arc<ImageBuf>, String> {
            self.0.fetch_add(1500, std::sync::atomic::Ordering::Relaxed);
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Err("slow and broken".to_owned())
        }
    }

    #[test]
    fn a_slow_failing_render_is_not_retried_at_once() {
        use std::sync::atomic::Ordering::Relaxed;
        let (g, live, cam) = graph();
        let elapsed = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let provider = Arc::new(SlowFailing(elapsed.clone(), Default::default()));
        let src = GraphSource::new(provider.clone(), &g, cam);
        src.update(&g, cam, Some(generated_image(live)), 1, false);
        let t0 = Instant::now();
        let clock = || t0 + Duration::from_millis(elapsed.load(Relaxed));
        assert!(src.frame_at(8, None, &clock).is_none());
        let first = provider.1.load(Relaxed);
        assert!(first >= 1);
        // The render itself took 1.5 s; the memo counts from its end, so the next ask is blocked.
        assert!(src.frame_at(8, None, &clock).is_none());
        assert_eq!(provider.1.load(Relaxed), first, "not retried right after a slow failure");
    }

    #[test]
    fn cancel_ends_rendering_without_reporting_a_failure() {
        let (g, live, cam) = graph();
        let src = GraphSource::new(Arc::new(Flat(0.5)), &g, cam);
        src.update(&g, cam, Some(generated_image(live)), 1, false);
        src.cancel();
        assert!(src.frame(8, None).is_none());
        assert!(src.problem().is_none());
    }

    #[test]
    fn the_pick_is_remembered_until_the_graph_the_selection_or_a_second_changes() {
        let (mut g, live, cam) = graph();
        let image = Some(generated_image(live));
        let mut cache = PickCache::default();
        let runs = std::cell::Cell::new(0);
        let t0 = Instant::now();
        let pick = |cache: &mut PickCache, g: &Graph, sel: Option<ImageId>, at: Instant| {
            cache.pick(g, sel, at, || {
                runs.set(runs.get() + 1);
                image
            })
        };
        assert_eq!(pick(&mut cache, &g, None, t0), image);
        // Every following UI tick with the same graph and selection costs nothing.
        for ms in [10, 40, 400, 900] {
            assert_eq!(pick(&mut cache, &g, None, t0 + Duration::from_millis(ms)), image);
        }
        assert_eq!(runs.get(), 1);
        // A new selection, an edited graph, and the passing second each ask again.
        pick(&mut cache, &g, Some(ImageId(3)), t0 + Duration::from_millis(950));
        assert_eq!(runs.get(), 2);
        g.node_mut(cam).unwrap().pos = [5.0, 5.0];
        pick(&mut cache, &g, Some(ImageId(3)), t0 + Duration::from_millis(960));
        assert_eq!(runs.get(), 3);
        pick(&mut cache, &g, Some(ImageId(3)), t0 + Duration::from_millis(2000));
        assert_eq!(runs.get(), 4);
    }

    #[test]
    fn a_paused_node_renders_nothing_and_large_pictures_are_reduced() {
        let (g, live, cam) = graph();
        let src = GraphSource::new(Arc::new(Flat(0.5)), &g, cam);
        src.update(&g, cam, Some(generated_image(live)), 1, true);
        assert!(src.frame(8, None).is_none());
        src.update(&g, cam, Some(generated_image(live)), 1, false);
        let (_, small) = src.frame(4, None).unwrap();
        assert_eq!((small.width, small.height), (4, 2));
    }
}
