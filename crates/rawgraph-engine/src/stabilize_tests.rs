//! Tests of the Stabilize node on a procedurally generated, slowly drifting sequence: the analysis job, the
//! stored result and the evaluation that only reads it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use rawgraph_core::{NodeData, StabilizeAnalysis, TrackSet};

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

/// Offset (in units of the long side) of frame `i`: a slow drift plus a wobble; `slow` for long sequences.
fn shift(i: u64, slow: bool) -> (f64, f64) {
    let f = i as f64;
    if slow {
        (0.0004 * f + 0.008 * (f * 0.3).sin(), -0.0002 * f + 0.006 * (f * 0.21).cos())
    } else {
        (0.012 * f + 0.01 * (f * 1.1).sin(), -0.006 * f + 0.008 * (f * 0.7).cos())
    }
}

struct SeqProvider {
    ids: Vec<ImageId>,
    loads: AtomicU64,
    reversed: bool,
    slow: bool,
    /// Pixels per unit of the base size (1 = 192 x 128).
    scale: usize,
    revision: AtomicU64,
    /// Image that comes in another shape.
    odd_shape: Option<u64>,
    /// Image that cannot be read.
    broken: Option<u64>,
    /// `max_edge` of every `image_at_most` call.
    edges: Mutex<Vec<u32>>,
}

impl SeqProvider {
    fn new(n: u64) -> Self {
        SeqProvider {
            ids: (1..=n).map(ImageId).collect(),
            loads: AtomicU64::new(0),
            reversed: false,
            slow: false,
            scale: 1,
            revision: AtomicU64::new(0),
            odd_shape: None,
            broken: None,
            edges: Mutex::new(Vec::new()),
        }
    }

    fn number(&self, id: ImageId) -> u64 {
        if self.reversed {
            self.ids.len() as u64 - id.0
        } else {
            id.0 - 1
        }
    }
}

impl ImageProvider for SeqProvider {
    fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
        self.loads.fetch_add(1, Ordering::Relaxed);
        if self.broken == Some(id.0) {
            return Err("cannot be decoded".into());
        }
        let (w, h) = if self.odd_shape == Some(id.0) { (W * self.scale / 2, W * self.scale / 2) } else { (W * self.scale, H * self.scale) };
        let (dx, dy) = shift(self.number(id), self.slow);
        let l = w.max(h) as f64;
        let mut data = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let v = scene((x as f64 + 0.5 - w as f64 / 2.0) / l + dx, (y as f64 + 0.5 - h as f64 / 2.0) / l + dy);
                data.extend_from_slice(&[v, v, v, 1.0]);
            }
        }
        ImageBuf::from_rgba(w as u32, h as u32, data).map(Arc::new).ok_or_else(|| "size".into())
    }
    fn revision(&self, _id: ImageId) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }
    fn images(&self) -> Vec<ImageId> {
        self.ids.clone()
    }
    fn capture(&self, id: ImageId) -> Option<CaptureInfo> {
        Some(CaptureInfo { captured_unix_ms: Some(1_000 * self.number(id) as i64), ..Default::default() })
    }
    fn image_at_most(&self, id: ImageId, max_edge: u32) -> Result<Arc<ImageBuf>, String> {
        self.edges.lock().unwrap().push(max_edge);
        let img = self.image(id)?;
        Ok(if img.width().max(img.height()) > max_edge { Arc::new(img.downscale_box(max_edge)) } else { img })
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

fn stored(g: &Graph, n: NodeId) -> Option<StabilizeAnalysis> {
    match g.node(n).unwrap().data(ImageId(1)) {
        Some(NodeData::Tracking(t)) => t.analysis.clone(),
        _ => None,
    }
}

/// Stores `a` in the node, keeping its points and lines.
fn store(g: &mut Graph, n: NodeId, a: Option<StabilizeAnalysis>) {
    let mut t = match g.node(n).unwrap().data(ImageId(1)) {
        Some(NodeData::Tracking(t)) => t.clone(),
        _ => TrackSet::default(),
    };
    t.analysis = a;
    assert!(g.node_mut(n).unwrap().set_data(ImageId(1), Some(NodeData::Tracking(t))));
}

fn run(g: &Graph, st: NodeId, p: &dyn ImageProvider) -> StabilizeAnalysis {
    analyze_stabilize(g, st, p, &CancelToken::new(), &mut |_, _| {}, None).expect("analysis")
}

/// Runs the job and stores the result.
fn analyse(g: &mut Graph, st: NodeId, p: &dyn ImageProvider) -> StabilizeAnalysis {
    let a = run(g, st, p);
    assert!(a.complete);
    store(g, st, Some(a.clone()));
    a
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

/// Mean difference over the part both pictures have (they may differ by a pixel in size).
fn mean_diff(a: &ImageBuf, b: &ImageBuf, margin: usize) -> f32 {
    let (w, h) = (a.width().min(b.width()) as usize, a.height().min(b.height()) as usize);
    let (mut sum, mut n) = (0.0f32, 0usize);
    for y in margin..h - margin {
        for x in margin..w - margin {
            let (ia, ib) = ((y * a.width() as usize + x) * 4, (y * b.width() as usize + x) * 4);
            sum += (a.data()[ia] - b.data()[ib]).abs();
            n += 1;
        }
    }
    sum / n as f32
}

fn notes_of(ev: &Evaluator) -> Vec<String> {
    ev.notes().iter().map(|n| n.2.clone()).collect()
}

#[test]
fn frames_are_listed_in_capture_order() {
    let mut p = SeqProvider::new(5);
    p.reversed = true;
    let (g, _, st) = graph();
    let images = p.images();
    let capture = |i: ImageId| p.capture(i);
    let frames = g.stabilize_frames(st, &Catalog { images: &images, capture: &capture, memo: None });
    assert_eq!(frames, vec![ImageId(5), ImageId(4), ImageId(3), ImageId(2), ImageId(1)]);
}

#[test]
fn without_an_analysis_the_images_pass_through_and_say_so() {
    let p = SeqProvider::new(4);
    let (g, src, st) = graph();
    let mut ev = Evaluator::new();
    let cancel = CancelToken::new();
    let raw = ev.eval_image(&g, src, ImageId(3), &p, &cancel).unwrap();
    let out = ev.eval_image(&g, st, ImageId(3), &p, &cancel).unwrap();
    assert!(Arc::ptr_eq(&raw, &out), "no analysis: the very same picture");
    assert!(notes_of(&ev).iter().any(|n| n.contains("analysis needed")), "{:?}", notes_of(&ev));
    assert!(ev.current_notes(&g, st, ImageId(3)).iter().any(|n| n.contains("analysis needed")));
    let s = stabilize_status(&g, st, &p).unwrap();
    assert_eq!((s.state, s.images, s.analysed), (StabilizeState::NotAnalysed, 4, 0));
}

#[test]
fn the_stored_analysis_fixes_every_frame_onto_the_reference() {
    let p = SeqProvider::new(6);
    let (mut g, src, st) = graph();
    set(&mut g, st, "crop", 1.0); // mirror edges: same size as the input
    set(&mut g, st, "rotation", 0.0);
    let a = analyse(&mut g, st, &p);
    assert_eq!((a.frames.len(), a.skipped()), (6, 0));
    let mut ev = Evaluator::new();
    let cancel = CancelToken::new();
    let reference = ev.eval_image(&g, src, ImageId(1), &p, &cancel).unwrap();
    for i in 1..=6 {
        let o = ev.eval_image(&g, st, ImageId(i), &p, &cancel).unwrap();
        let d = interior_diff(&o, &reference, 40);
        assert!(d < 0.03, "frame {i}: worst difference {d}");
    }
    let raw_last = ev.eval_image(&g, src, ImageId(6), &p, &cancel).unwrap();
    assert!(interior_diff(&raw_last, &reference, 40) > 0.1, "the unstabilised last frame really differs");
    assert_eq!(stabilize_status(&g, st, &p).unwrap().state, StabilizeState::Current);
    // A path setting only changes the plan: the analysis stays current, nothing is analysed again.
    let loads = p.loads.load(Ordering::Relaxed);
    set(&mut g, st, "mode", 1.0);
    ev.eval_image(&g, st, ImageId(3), &p, &cancel).unwrap();
    assert_eq!(stored(&g, st), Some(a));
    assert_eq!(stabilize_status(&g, st, &p).unwrap().state, StabilizeState::Current);
    assert!(p.loads.load(Ordering::Relaxed) <= loads + 1, "evaluating one image decodes that image, not the sequence");
}

#[test]
fn uniform_crop_gives_equal_smaller_frames_and_a_crop_note_for_every_image() {
    let p = SeqProvider::new(6);
    let (mut g, _, st) = graph();
    analyse(&mut g, st, &p);
    let mut ev = Evaluator::new();
    let cancel = CancelToken::new();
    let sizes: Vec<(u32, u32)> = (1..=6).map(|i| ev.eval_image(&g, st, ImageId(i), &p, &cancel).map(|o| (o.width(), o.height())).unwrap()).collect();
    assert!(sizes.iter().all(|s| *s == sizes[0]), "{sizes:?}");
    assert!(sizes[0].0 < W as u32 && sizes[0].0 > W as u32 / 2, "{sizes:?}");
    assert!(notes_of(&ev).iter().any(|n| n.contains("uniform crop")), "{:?}", notes_of(&ev));
    for i in 1..=6 {
        assert!(ev.current_notes(&g, st, ImageId(i)).iter().any(|n| n.contains("uniform crop")), "image {i} sees the finding");
    }
    let s = stabilize_status(&g, st, &p).unwrap();
    assert!(s.crop.is_some_and(|k| k < 1.0 && k > 0.5), "{s:?}");
}

#[test]
fn a_changed_input_or_setting_makes_the_analysis_out_of_date() {
    let p = SeqProvider::new(4);
    let (mut g, src, st) = graph();
    analyse(&mut g, st, &p);
    let mut ev = Evaluator::new();
    let cancel = CancelToken::new();
    assert!(ev.eval_image(&g, st, ImageId(2), &p, &cancel).unwrap().width() < W as u32, "current: the crop shows");
    // A registration setting.
    set(&mut g, st, "scale", 1.0);
    assert_eq!(stabilize_status(&g, st, &p).unwrap().state, StabilizeState::OutOfDate);
    let raw = ev.eval_image(&g, src, ImageId(2), &p, &cancel).unwrap();
    let out = ev.eval_image(&g, st, ImageId(2), &p, &cancel).unwrap();
    assert!(Arc::ptr_eq(&raw, &out), "out of date: unchanged");
    assert!(notes_of(&ev).iter().any(|n| n.contains("out of date")), "{:?}", notes_of(&ev));
    // Another image list.
    set(&mut g, st, "scale", 0.0);
    assert_eq!(stabilize_status(&g, st, &p).unwrap().state, StabilizeState::Current);
    let bigger = SeqProvider::new(5);
    assert_eq!(stabilize_status(&g, st, &bigger).unwrap().state, StabilizeState::OutOfDate);
    // What an upstream node does to the pictures.
    let mut g2 = Graph::new();
    let s2 = g2.add_node(NodeKind::Source, [0.0; 2]);
    let e2 = g2.add_node(NodeKind::Exposure, [0.5; 2]);
    let t2 = g2.add_node(NodeKind::Stabilize, [1.0; 2]);
    g2.connect(s2, e2, 0).unwrap();
    g2.connect(e2, t2, 0).unwrap();
    analyse(&mut g2, t2, &p);
    assert_eq!(stabilize_status(&g2, t2, &p).unwrap().state, StabilizeState::Current);
    set(&mut g2, e2, "ev", 1.0);
    assert_eq!(stabilize_status(&g2, t2, &p).unwrap().state, StabilizeState::OutOfDate);
}

#[test]
fn a_changed_preview_size_or_revision_keeps_the_analysis_current() {
    let p = SeqProvider::new(5);
    let (mut g, _, st) = graph();
    analyse(&mut g, st, &p);
    p.revision.store(77, Ordering::Relaxed);
    assert_eq!(stabilize_status(&g, st, &p).unwrap().state, StabilizeState::Current);
    // Same sequence at twice the size (an export, a bigger preview).
    let mut big = SeqProvider::new(5);
    big.scale = 2;
    assert_eq!(stabilize_status(&g, st, &big).unwrap().state, StabilizeState::Current);
}

/// The same sequence as an export provider sees it: the level angles read afresh from the files and the
/// full size known (after decoding).
struct ExportView<'a>(&'a SeqProvider);

impl ImageProvider for ExportView<'_> {
    fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
        self.0.image(id)
    }
    fn images(&self) -> Vec<ImageId> {
        self.0.images()
    }
    fn capture(&self, id: ImageId) -> Option<CaptureInfo> {
        self.0.capture(id).map(|c| CaptureInfo { roll_deg: Some(0.7), pitch_deg: Some(-1.0), angles_read: true, ..c })
    }
    fn full_size(&self, _id: ImageId) -> Option<(u32, u32)> {
        Some((6000, 4000))
    }
    fn image_at_most(&self, id: ImageId, max_edge: u32) -> Result<Arc<ImageBuf>, String> {
        self.0.image_at_most(id, max_edge)
    }
}

#[test]
fn level_angles_and_the_full_size_do_not_make_the_analysis_out_of_date() {
    // Fable R2 B-neu-2: a project scanned before the angles were read stabilised in the preview but an
    // export (reading them afresh) found the analysis out of date and wrote unstabilised pictures.
    let p = SeqProvider::new(5);
    let (mut g, _, st) = graph();
    analyse(&mut g, st, &p);
    assert_eq!(stabilize_status(&g, st, &ExportView(&p)).unwrap().state, StabilizeState::Current);
}

#[test]
fn an_export_keeps_the_plan_between_items() {
    // Fable R2 S-neu-2: clearing per item recomputed the inputs over the whole sequence each time.
    let p = SeqProvider::new(8);
    let (mut g, _, st) = graph();
    analyse(&mut g, st, &p);
    let cancel = CancelToken::new();
    let mut ev = Evaluator::new();
    let mut outs = Vec::new();
    for (k, id) in p.images().into_iter().enumerate() {
        outs.push(ev.eval_image(&g, st, id, &p, &cancel).unwrap());
        ev.clear_between_items();
        // Kept from the second item on (the first runs before the evaluator knows it is a run).
        assert_eq!(ev.stab_inputs.as_ref().is_some_and(|m| m.contains_key(&st)), k >= 1);
    }
    // Same pictures as a fresh evaluator per item.
    for (id, o) in p.images().into_iter().zip(&outs) {
        let fresh = Evaluator::new().eval_image(&g, st, id, &p, &cancel).unwrap();
        assert_eq!(fresh.width(), o.width());
        assert!(mean_diff(&fresh, o, 0) < 1e-6);
    }
    ev.clear();
    assert!(ev.stab_inputs.is_none());
}

#[test]
fn preview_and_export_size_give_the_same_poses_and_the_same_crop() {
    let (mut g, _, st) = graph();
    let small = SeqProvider::new(6);
    let mut big = SeqProvider::new(6);
    big.scale = 2;
    let a_small = run(&g, st, &small);
    let a_big = run(&g, st, &big);
    for (s, b) in a_small.frames.iter().zip(&a_big.frames) {
        assert!((s.pose.tx - b.pose.tx).abs() < 0.004 && (s.pose.ty - b.pose.ty).abs() < 0.004, "{s:?} vs {b:?}");
        assert!((s.pose.rot - b.pose.rot).abs() < 0.004);
    }
    // One stored analysis, evaluated at both sizes: the same crop factor and the same picture content.
    store(&mut g, st, Some(a_small));
    let cancel = CancelToken::new();
    let (mut e1, mut e2) = (Evaluator::new(), Evaluator::new());
    let o1 = e1.eval_image(&g, st, ImageId(4), &small, &cancel).unwrap();
    let o2 = e2.eval_image(&g, st, ImageId(4), &big, &cancel).unwrap();
    let off = |a: u32, b: u32| a.abs_diff(b);
    assert!(off(o2.width(), o1.width() * 2) <= 2 && off(o2.height(), o1.height() * 2) <= 2, "k is the same, the size follows the picture: {}x{} vs {}x{}", o1.width(), o1.height(), o2.width(), o2.height());
    let down = o2.downscale_box(o1.width());
    assert!(off(down.width(), o1.width()) <= 1 && off(down.height(), o1.height()) <= 1);
    assert!(mean_diff(&down, &o1, 20) < 0.03, "mean difference {}", mean_diff(&down, &o1, 20));
    let (s1, s2) = (stabilize_status(&g, st, &small).unwrap(), stabilize_status(&g, st, &big).unwrap());
    assert_eq!(s1.crop, s2.crop);
}

#[test]
fn the_job_asks_for_analysis_size_pictures() {
    let p = SeqProvider::new(3);
    let (g, _, st) = graph();
    run(&g, st, &p);
    let edges = p.edges.lock().unwrap().clone();
    assert!(edges.len() >= 3 && edges.iter().all(|e| *e == 1024), "{edges:?}");
}

#[test]
fn a_long_sequence_costs_the_evaluation_nothing_per_image() {
    // 300 pictures: the job walks them all once, evaluating an image then touches only that image.
    let mut p = SeqProvider::new(300);
    p.slow = true;
    let (mut g, _, st) = graph();
    set(&mut g, st, "mode", 1.0);
    let a = analyse(&mut g, st, &p);
    assert_eq!((a.frames.len(), a.skipped()), (300, 0));
    let unregistered = a.frames.iter().filter(|f| !f.registered).count();
    assert!(unregistered <= 2, "{unregistered} unregistered");
    let loads = p.loads.load(Ordering::Relaxed);
    let mut ev = Evaluator::new();
    let cancel = CancelToken::new();
    let out = ev.eval_image(&g, st, ImageId(150), &p, &cancel).unwrap();
    assert!(out.width() < W as u32);
    assert_eq!(p.loads.load(Ordering::Relaxed) - loads, 1, "one image decoded for one image shown");
    assert!(ev.cache.len() <= 2, "{} cache entries for one image of 300", ev.cache.len());
    assert_eq!(ev.stab.len(), 1);
    // A second image: still one decode, the plan is reused.
    let plan = ev.stab.get(&st).map(|c| Arc::as_ptr(c.plan.as_ref().unwrap()));
    ev.eval_image(&g, st, ImageId(151), &p, &cancel).unwrap();
    assert_eq!(p.loads.load(Ordering::Relaxed) - loads, 2);
    assert_eq!(ev.stab.get(&st).map(|c| Arc::as_ptr(c.plan.as_ref().unwrap())), plan);
    assert!(ev.cache.len() <= 4);
    ev.clear();
    assert!(ev.cache.is_empty() && ev.stab.is_empty(), "clear drops everything of the node");
}

#[test]
fn stopping_and_continuing_gives_the_result_of_one_run() {
    for auto_points in [0.0, 30.0] {
        let p = SeqProvider::new(40);
        let (mut g, _, st) = graph();
        set(&mut g, st, "auto_points", auto_points);
        let whole = run(&g, st, &p);
        assert!(whole.complete);

        let cancel = CancelToken::new();
        let stop = cancel.clone();
        let first = analyze_stabilize(&g, st, &p, &cancel, &mut |done, _| if done == 17 { stop.cancel() }, None).unwrap();
        assert!(!first.complete && first.frames.len() == 17, "{} images done", first.frames.len());
        assert_eq!(first.inputs, whole.inputs);
        // Survives being stored in the project.
        let mut t = TrackSet::default();
        t.analysis = Some(first);
        let back: TrackSet = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        let first = back.analysis.unwrap();

        let mut starts = Vec::new();
        let resumed = analyze_stabilize(&g, st, &p, &CancelToken::new(), &mut |done, _| starts.push(done), Some(first)).unwrap();
        assert_eq!(starts.first(), Some(&17), "continues with the next image, not from the start");
        assert!(resumed.complete);
        // The same numbers up to the last bits (the chain is composed in another order after a restart).
        assert_eq!((resumed.inputs, resumed.complete, resumed.anchor, resumed.frames.len()), (whole.inputs, whole.complete, whole.anchor, whole.frames.len()));
        assert_eq!(resumed.notes, whole.notes);
        for (r, w) in resumed.frames.iter().zip(&whole.frames) {
            assert_eq!((r.image, r.registered, r.skipped), (w.image, w.registered, w.skipped));
            let (a, b) = (r.pose, w.pose);
            assert!((a.tx - b.tx).abs() < 1e-9 && (a.ty - b.ty).abs() < 1e-9 && (a.rot - b.rot).abs() < 1e-9 && (a.scale - b.scale).abs() < 1e-9, "auto points {auto_points}: {r:?} vs {w:?}");
        }
    }
}

#[test]
fn a_partial_analysis_passes_through_and_a_resume_of_other_inputs_starts_over() {
    let p = SeqProvider::new(8);
    let (mut g, _, st) = graph();
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    let partial = analyze_stabilize(&g, st, &p, &cancel, &mut |done, _| if done == 3 { stop.cancel() }, None).unwrap();
    assert!(!partial.complete);
    store(&mut g, st, Some(partial.clone()));
    assert_eq!(stabilize_status(&g, st, &p).unwrap().state, StabilizeState::Partial);
    let mut ev = Evaluator::new();
    let shown = ev.eval_image(&g, st, ImageId(2), &p, &CancelToken::new()).unwrap();
    assert_eq!(shown.width(), W as u32, "no crop from a partial analysis");
    assert!(notes_of(&ev).iter().any(|n| n.contains("incomplete")), "{:?}", notes_of(&ev));
    // The images changed since: the partial result is not used.
    set(&mut g, st, "scale", 1.0);
    let fresh = analyze_stabilize(&g, st, &p, &CancelToken::new(), &mut |_, _| {}, Some(partial)).unwrap();
    assert!(fresh.complete && fresh.frames.len() == 8);
}

#[test]
fn an_odd_or_broken_image_is_skipped_not_fatal() {
    let mut p = SeqProvider::new(8);
    p.odd_shape = Some(4);
    p.broken = Some(6);
    let (mut g, _, st) = graph();
    let a = analyse(&mut g, st, &p);
    assert_eq!(a.frames.len(), 8);
    assert_eq!(a.skipped(), 2);
    assert!(a.frames[3].skipped && a.frames[5].skipped && !a.frames[2].skipped);
    assert_eq!(a.frames[3].pose, a.frames[2].pose, "keeps the pose of its predecessor");
    assert_eq!(a.frames[5].pose, a.frames[4].pose);
    assert!(a.notes.iter().any(|n| n.contains("image 4 was skipped")) && a.notes.iter().any(|n| n.contains("image 6 was skipped")), "{:?}", a.notes);
    assert!(a.frames.iter().filter(|f| !f.skipped).all(|f| f.registered), "the others match");
    // The node still works for the images that can be read, and every image carries the findings.
    let mut ev = Evaluator::new();
    let cancel = CancelToken::new();
    for i in [1, 2, 3, 5, 7, 8] {
        ev.eval_image(&g, st, ImageId(i), &p, &cancel).unwrap_or_else(|e| panic!("image {i}: {e}"));
    }
    let n4 = ev.current_notes(&g, st, ImageId(4));
    assert!(n4.iter().any(|n| n.contains("could not use this image")), "{n4:?}");
    assert!(!ev.current_notes(&g, st, ImageId(3)).iter().any(|n| n.contains("could not use this image")));
    assert_eq!(stabilize_status(&g, st, &p).unwrap().skipped, 2);
    // Nothing usable at all is the one error.
    let mut none = SeqProvider::new(1);
    none.broken = Some(1);
    assert!(analyze_stabilize(&g, st, &none, &CancelToken::new(), &mut |_, _| {}, None).is_err());
}

#[test]
fn an_old_project_without_an_analysis_loads_and_passes_through() {
    let p = SeqProvider::new(3);
    let (mut g, _, st) = graph();
    let mut old = TrackSet::default();
    old.add_point([0.4, 0.5]).unwrap();
    assert!(g.node_mut(st).unwrap().set_data(ImageId(1), Some(NodeData::Tracking(old))));
    let json = g.to_json();
    assert!(!json.contains("\"analysis\""), "nothing stored, nothing written");
    let back = Graph::from_json(&json).unwrap();
    assert!(stored(&back, st).is_none());
    let mut ev = Evaluator::new();
    assert!(ev.eval_image(&back, st, ImageId(2), &p, &CancelToken::new()).is_ok());
    assert_eq!(stabilize_status(&back, st, &p).unwrap().state, StabilizeState::NotAnalysed);
    // With an analysis the project file round-trips and stays current after loading.
    analyse(&mut g, st, &p);
    let back = Graph::from_json(&g.to_json()).unwrap();
    assert_eq!(stored(&back, st), stored(&g, st));
    assert_eq!(stabilize_status(&back, st, &p).unwrap().state, StabilizeState::Current);
}

#[test]
fn the_data_image_is_the_reference_image() {
    let p = SeqProvider::new(5);
    let (mut g, _, st) = graph();
    assert_eq!(stabilize_data_image(&g, st, &p), Some(ImageId(1)));
    set(&mut g, st, "reference", 1.0);
    assert_eq!(stabilize_data_image(&g, st, &p), Some(ImageId(3)));
}

