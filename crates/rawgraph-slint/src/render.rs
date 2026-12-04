//! Render worker: the UI thread sends the newest (graph, node, image); the worker
//! drops everything but the latest request, evaluates on the CPU and applies the
//! display transform. Results come back through the Slint event loop.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Instant;

use rawgraph_core::{Graph, ImageId, NodeId};
use rawgraph_engine::{CancelToken, Evaluator};
use rawgraph_scopes::{DisplayTransform, ToneMap};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

use crate::provider::Provider;
use crate::MainWindow;

pub struct Request {
    pub generation: u64,
    pub graph: Graph,
    pub node: NodeId,
    pub image: ImageId,
}

pub struct Renderer {
    tx: mpsc::Sender<Request>,
    generation: Arc<AtomicU64>,
}

impl Renderer {
    pub fn spawn(provider: Arc<Provider>, ui: slint::Weak<MainWindow>) -> Self {
        let (tx, rx) = mpsc::channel::<Request>();
        let generation = Arc::new(AtomicU64::new(0));
        let latest = generation.clone();
        std::thread::Builder::new()
            .name("rawgraph-render".into())
            .spawn(move || {
                let mut eval = Evaluator::new();
                while let Ok(mut req) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        req = newer;
                    }
                    if latest.load(Ordering::SeqCst) != req.generation {
                        continue;
                    }
                    let start = Instant::now();
                    let result = eval
                        .eval_image(&req.graph, req.node, req.image, provider.as_ref(), &CancelToken::new())
                        .map_err(|e| e.to_string())
                        .map(|img| {
                            let (display, rgba) = DisplayTransform { exposure_ev: 0.0, tone_map: ToneMap::Aces2 }.apply_with_rgba8(&img);
                            crate::scopes::submit(display); // SCOPES HOOK: the only scopes line in this file
                            (img.width(), img.height(), rgba)
                        });
                    let (gate, generation) = (latest.clone(), req.generation);
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        if gate.load(Ordering::SeqCst) != generation {
                            return;
                        }
                        match result {
                            Ok((w, h, bytes)) => {
                                ui.set_photo(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&bytes, w, h)));
                                ui.set_status(format!("{w} × {h} · CPU {} ms", start.elapsed().as_millis()).into());
                            }
                            Err(e) => ui.set_status(e.into()),
                        }
                    });
                }
            })
            .expect("spawn render thread");
        Self { tx, generation }
    }

    /// Latest request wins: older queued or running ones are discarded.
    pub fn request(&self, graph: Graph, node: NodeId, image: ImageId) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.tx.send(Request { generation, graph, node, image });
    }
}
