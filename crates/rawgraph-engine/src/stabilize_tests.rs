//! Tests of the Stabilize node on a procedurally generated, slowly drifting sequence.

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

const W: usize = 192;
const H: usize = 128;

fn scene(x: f64, y: f64) -> f32 {
    let mut v = 0.25;
    for k in 0..40u32 {
        let f = k as f64;
        let (cx, cy) = (((f * 0.618).fract() - 0.5) * 1.5, ((f * 0.414).fract() - 0.5) * 1.1);
        let s = 0.012 + 0.03 * ((f * 0.31).fract());
        let amp = if k % 2 == 0 { 0.5 } else { -0.18 };
        v += amp * (-((x - cx).powi(2) + (y - cy).powi(2)) / (2.0 * s * s)).exp();
    }
    v.max(0.02) as f32
}

/// Offset (in units of the long side) of frame `i`: a slow drift plus a wobble.
fn shift(i: u64) -> (f64, f64) {
    let f = i as f64;
    (0.012 * f + 0.01 * (f * 1.1).sin(), -0.006 * f + 0.008 * (f * 0.7).cos())
}

struct SeqProvider {
    ids: Vec<ImageId>,
    loads: AtomicU64,
    /// Capture time of image `k` in the list.
    reversed: bool,
}

impl SeqProvider {
    fn new(n: u64, reversed: bool) -> Self {
        SeqProvider { ids: (1..=n).map(ImageId).collect(), loads: AtomicU64::new(0), reversed }
    }
}

impl ImageProvider for SeqProvider {
    fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
        self.loads.fetch_add(1, Ordering::Relaxed);
        // Frame number in capture order.
        let i = if self.reversed { self.ids.len() as u64 - id.0 } else { id.0 - 1 };
        let (dx, dy) = shift(i);
        let l = W as f64;
        let mut data = Vec::with_capacity(W * H * 4);
        for y in 0..H {
            for x in 0..W {
                let v = scene((x as f64 + 0.5 - W as f64 / 2.0) / l + dx, (y as f64 + 0.5 - H as f64 / 2.0) / l + dy);
                data.extend_from_slice(&[v, v, v, 1.0]);
            }
        }
        ImageBuf::from_rgba(W as u32, H as u32, data).map(Arc::new).ok_or_else(|| "size".into())
    }
    fn images(&self) -> Vec<ImageId> {
        self.ids.clone()
    }
    fn capture(&self, id: ImageId) -> Option<CaptureInfo> {
        let i = if self.reversed { self.ids.len() as u64 - id.0 } else { id.0 - 1 };
        Some(CaptureInfo { captured_unix_ms: Some(1_000 * i as i64), ..Default::default() })
    }
}

fn graph() -> (Graph, NodeId, NodeId) {
    let mut g = Graph::new();
    let src = g.add_node(NodeKind::Source, [0.0; 2]);
    let st = g.add_node(NodeKind::Stabilize, [1.0; 2]);
    g.connect(src, st, 0).unwrap();
    (g, src, st)
}

fn set(g: &mut Graph, n: NodeId, name: &str, v: f32) {
    assert!(g.node_mut(n).unwrap().set_param(name, ImageId(1), v), "{name}");
}

fn interior_diff(a: &ImageBuf, b: &ImageBuf, margin: usize) -> f32 {
    assert_eq!((a.width(), a.height()), (b.width(), b.height()));
    let (w, h) = (a.width() as usize, a.height() as usize);
    let mut worst = 0.0f32;
    for y in margin..h - margin {
        for x in margin..w - margin {
            worst = worst.max((a.data()[(y * w + x) * 4] - b.data()[(y * w + x) * 4]).abs());
        }
    }
    worst
}

#[test]
fn frames_are_listed_in_capture_order() {
    let p = SeqProvider::new(5, true);
    let (g, _, st) = graph();
    let images = p.images();
    let capture = |i: ImageId| p.capture(i);
    let frames = g.stabilize_frames(st, &Catalog { images: &images, capture: &capture, memo: None });
    assert_eq!(frames, vec![ImageId(5), ImageId(4), ImageId(3), ImageId(2), ImageId(1)]);
}

#[test]
fn fixes_every_frame_onto_the_reference_and_caches_the_analysis() {
    let p = SeqProvider::new(6, false);
    let (mut g, src, st) = graph();
    set(&mut g, st, "crop", 1.0); // mirror edges: same size as the input
    set(&mut g, st, "rotation", 0.0);
    let mut ev = Evaluator::new();
    let cancel = CancelToken::new();
    let reference = ev.eval_image(&g, src, ImageId(1), &p, &cancel).unwrap();
    let outs: Vec<Arc<ImageBuf>> = (1..=6).map(|i| ev.eval_image(&g, st, ImageId(i), &p, &cancel).unwrap()).collect();
    for (i, o) in outs.iter().enumerate() {
        let d = interior_diff(o, &reference, 40);
        assert!(d < 0.03, "frame {i}: worst difference {d}");
    }
    // The unstabilised last frame really differs.
    let raw_last = ev.eval_image(&g, src, ImageId(6), &p, &cancel).unwrap();
    assert!(interior_diff(&raw_last, &reference, 40) > 0.1);
    // One analysis for the whole sequence: every file was loaded once (plus nothing for the second frame on).
    assert_eq!(p.loads.load(Ordering::Relaxed), 6);
    // A path setting changes the plan, not the analysis.
    let a1 = ev.stabilize_analysis(st).unwrap();
    set(&mut g, st, "mode", 1.0);
    ev.eval_image(&g, st, ImageId(3), &p, &cancel).unwrap();
    assert!(Arc::ptr_eq(&a1, &ev.stabilize_analysis(st).unwrap()));
    assert_eq!(p.loads.load(Ordering::Relaxed), 6);
}

#[test]
fn uniform_crop_gives_equal_smaller_frames() {
    let p = SeqProvider::new(6, false);
    let (g, _, st) = graph();
    let mut ev = Evaluator::new();
    let cancel = CancelToken::new();
    let sizes: Vec<(u32, u32)> = (1..=6).map(|i| ev.eval_image(&g, st, ImageId(i), &p, &cancel).map(|o| (o.width(), o.height())).unwrap()).collect();
    assert!(sizes.iter().all(|s| *s == sizes[0]), "{sizes:?}");
    assert!(sizes[0].0 < W as u32 && sizes[0].0 > W as u32 / 2, "{sizes:?}");
    let notes: Vec<_> = ev.notes().iter().map(|n| n.2.clone()).collect();
    assert!(notes.iter().any(|n| n.contains("uniform crop")), "{notes:?}");
}

#[test]
fn a_changed_image_list_or_parameter_redoes_the_analysis() {
    let p = SeqProvider::new(4, false);
    let (mut g, _, st) = graph();
    let mut ev = Evaluator::new();
    let cancel = CancelToken::new();
    ev.eval_image(&g, st, ImageId(2), &p, &cancel).unwrap();
    let a1 = ev.stabilize_analysis(st).unwrap();
    set(&mut g, st, "scale", 1.0);
    ev.eval_image(&g, st, ImageId(2), &p, &cancel).unwrap();
    assert!(!Arc::ptr_eq(&a1, &ev.stabilize_analysis(st).unwrap()));
}
