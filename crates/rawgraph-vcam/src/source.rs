//! Where the camera frames come from: the node's input evaluated by the engine, display
//! transformed exactly like the viewer (ACES, sRGB). The frontends only push a snapshot of
//! the graph; the render runs on the publisher thread, so the UI thread is never blocked and
//! only the newest snapshot is ever rendered (latest wins).

use std::sync::{Arc, Mutex, PoisonError};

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
}

impl GraphSource {
    pub fn new(provider: Arc<dyn ImageProvider>, graph: &Graph, node: NodeId) -> Self {
        GraphSource {
            provider,
            snap: Mutex::new(Snapshot { graph: graph.clone(), node, image: None, revision: 0, paused: false, version: 1 }),
            eval: Mutex::new(Evaluator::new()),
            problem: Mutex::new(None),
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
        let (graph, node, image, version) = {
            let s = self.snap.lock().unwrap_or_else(PoisonError::into_inner);
            if s.paused || since == Some(s.version) {
                return None;
            }
            (s.graph.clone(), s.node, s.image?, s.version)
        };
        let result = self.eval.lock().unwrap_or_else(PoisonError::into_inner).eval_image(&graph, node, image, &*self.provider, &CancelToken::new());
        match result {
            Ok(img) => {
                *self.problem.lock().unwrap_or_else(PoisonError::into_inner) = None;
                let (_, data) = DisplayTransform { exposure_ev: 0.0, tone_map: ToneMap::Aces2 }.apply_with_rgba8(&img);
                let rgba = Rgba { width: img.width(), height: img.height(), data };
                Some((version, reduce_to_long_edge(&rgba, long_edge)))
            }
            Err(e) => {
                *self.problem.lock().unwrap_or_else(PoisonError::into_inner) = Some(e.to_string());
                // The failed snapshot is not retried until something changes.
                None
            }
        }
    }

    fn problem(&self) -> Option<String> {
        self.problem.lock().unwrap_or_else(PoisonError::into_inner).clone()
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
