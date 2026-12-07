//! Timelapse analysis for the UI (TL-3 builds its panels on this).
//!
//! Two entry points, both pure functions of a graph and an image provider (no state is changed):
//!
//! * [`analyze_timelapse`] measures every frame of a Timelapse node's sequence once and returns a
//!   [`TimelapseAnalysis`]: capture time, camera EV, luminance before and after the edits, the
//!   deflicker target, the Holy Grail compensation, one-pass deflicker proposal and keyframe markers.
//! * [`run_deflicker`] repeats render, measure and [`rawgraph_timelapse::deflicker_pass`] on a private
//!   copy of the graph until the curve is smooth enough, and returns the offsets.
//!
//! The caller writes results back with [`TimelapseAnalysis::apply_holy_grail`] /
//! [`DeflickerRun::apply`] and [`rawgraph_core::Graph::set_timelapse_data`].
//!
//! Luminance is measured on whatever size the provider's `image()` returns, so hand in a provider
//! that serves thumbnails (small proxies) for the many renderings this needs.
//!
//! "Before" is measured at the node feeding the Timelapse node (the untouched frames), "after" at
//! `after_node` (default: the Timelapse node itself, i.e. including its stored offsets when they are
//! switched on). Pick a node further down to measure the finished look.

use std::collections::BTreeMap;

use rawgraph_core::{Catalog, Graph, ImageId, NodeId, NodeKind, TimelapseData};
use rawgraph_timelapse as tl;

use crate::{CancelToken, EvalError, Evaluator, ImageProvider, SharedQuery};

/// What to analyse.
#[derive(Clone, Debug)]
pub struct AnalysisRequest {
    /// The Timelapse node.
    pub node: NodeId,
    /// Restrict to these images (a gallery selection); `None` = the whole sequence. They are always
    /// processed in sequence order; images that are not in the sequence are ignored.
    pub images: Option<Vec<ImageId>>,
    /// Node whose output is measured for "after"; `None` = the Timelapse node.
    pub after_node: Option<NodeId>,
    /// Tolerance (EV) of the automatic keyframe suggestion, see [`rawgraph_timelapse::auto_keyframes_tolerance`].
    pub keyframe_tolerance_ev: f32,
    /// A neighbour further away than this many intervals counts as a gap.
    pub gap_factor: f64,
}

impl AnalysisRequest {
    pub fn new(node: NodeId) -> Self {
        AnalysisRequest { node, images: None, after_node: None, keyframe_tolerance_ev: 0.15, gap_factor: 1.5 }
    }
}

/// The analysis of one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameAnalysis {
    pub image: ImageId,
    /// Capture time in Unix milliseconds (camera-local), when known.
    pub time_ms: Option<i64>,
    /// Camera exposure setting from EXIF in EV (`log2(t) - 2 log2(N) + log2(ISO/100)`); higher = brighter picture.
    pub camera_ev: Option<f32>,
    /// log2 of the mean linear luma inside the reference area of the untouched frame.
    pub luma_before: Option<f32>,
    /// The same after the edits (see the module docs).
    pub luma_after: Option<f32>,
    /// Smoothed copy of `luma_after`: where deflicker wants the frame.
    pub deflicker_target: Option<f32>,
    /// Holy Grail compensation proposal in EV (0 without camera EV).
    pub holy_grail_ev: f32,
    /// What one deflicker pass would set as the offset in EV (current offset + target - measured).
    pub deflicker_ev: f32,
    /// The frame is a keyframe of the node.
    pub is_keyframe: bool,
    /// The automatic keyframe suggestion marks the frame.
    pub suggested_keyframe: bool,
    /// The camera EV jumps here compared to the previous frame with a known EV.
    pub ev_jump: Option<f32>,
}

/// Result of [`analyze_timelapse`]; `frames` are in sequence order.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelapseAnalysis {
    pub node: NodeId,
    pub frames: Vec<FrameAnalysis>,
    /// Median time between frames.
    pub interval_ms: Option<f64>,
    pub gaps: Vec<tl::Gap>,
    pub jumps: Vec<tl::EvJump>,
    /// Index into `frames` of the Holy Grail reference.
    pub reference: usize,
    /// Largest |target - measured| of `luma_after` in EV; `None` without measurements.
    pub deflicker_residual: Option<f32>,
}

impl TimelapseAnalysis {
    /// The Holy Grail proposal as a map for [`TimelapseData::holy_grail_offsets`].
    pub fn holy_grail_offsets(&self) -> BTreeMap<ImageId, f32> {
        self.frames.iter().map(|f| (f.image, f.holy_grail_ev)).collect()
    }

    /// The one-pass deflicker proposal as a map for [`TimelapseData::deflicker_offsets`].
    pub fn deflicker_offsets(&self) -> BTreeMap<ImageId, f32> {
        self.frames.iter().map(|f| (f.image, f.deflicker_ev)).collect()
    }

    /// The suggested keyframes, in sequence order.
    pub fn suggested_keyframes(&self) -> Vec<ImageId> {
        self.frames.iter().filter(|f| f.suggested_keyframe).map(|f| f.image).collect()
    }

    /// Stores the Holy Grail proposal and switches Holy Grail on.
    pub fn apply_holy_grail(&self, data: &mut TimelapseData) {
        data.holy_grail_offsets.extend(self.holy_grail_offsets());
        data.holy_grail = true;
    }

    /// Stores the suggested keyframes (replacing the old ones).
    pub fn apply_suggested_keyframes(&self, data: &mut TimelapseData) {
        data.keyframes = self.suggested_keyframes();
    }
}

fn setup(graph: &Graph, node: NodeId) -> Result<&TimelapseData, EvalError> {
    match graph.node(node) {
        None => Err(EvalError::UnknownNode(node)),
        Some(n) if n.kind != NodeKind::Timelapse => Err(EvalError::WrongType { node, port: 0 }),
        Some(n) => {
            if graph.input_of(node, 0).is_none() {
                return Err(EvalError::MissingInput { node, port: 0 });
            }
            n.timelapse().ok_or(EvalError::WrongType { node, port: 0 })
        }
    }
}

/// The frames of the request: sequence order, optionally restricted.
fn frames_of(graph: &Graph, provider: &dyn ImageProvider, request: &AnalysisRequest) -> Vec<ImageId> {
    let images = provider.images();
    let capture = |i: ImageId| provider.capture(i);
    let catalog = Catalog { images: &images, capture: &capture, memo: None };
    let seq = graph.timelapse_sequence(request.node, &catalog);
    match &request.images {
        None => seq,
        Some(want) => {
            let want: std::collections::HashSet<ImageId> = want.iter().copied().collect();
            seq.into_iter().filter(|i| want.contains(i)).collect()
        }
    }
}

/// log2 luma of `image` at `node`; `Ok(None)` when it cannot be rendered (not in the collection,
/// provider error); only cancelling is an error.
#[allow(clippy::too_many_arguments)]
fn measure_at(
    ev: &mut Evaluator,
    query: &SharedQuery,
    graph: &Graph,
    node: NodeId,
    image: ImageId,
    provider: &dyn ImageProvider,
    cancel: &CancelToken,
    rect: Option<[f32; 4]>,
) -> Result<Option<f32>, EvalError> {
    let result = ev.eval_image_shared(graph, node, image, provider, cancel, query);
    ev.retain_image(image);
    match result {
        Ok(img) => Ok(Some(tl::measure_luma(img.width(), img.height(), img.data(), rect))),
        Err(EvalError::Cancelled) => Err(EvalError::Cancelled),
        Err(_) => Ok(None),
    }
}

/// Measures and analyses the frames of a Timelapse node. `progress(done, total)` is called per measured rendering.
pub fn analyze_timelapse(
    graph: &Graph,
    request: &AnalysisRequest,
    provider: &dyn ImageProvider,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<TimelapseAnalysis, EvalError> {
    let data = setup(graph, request.node)?.clone();
    let before_node = graph.input_of(request.node, 0).ok_or(EvalError::MissingInput { node: request.node, port: 0 })?;
    let after_node = request.after_node.unwrap_or(request.node);
    let images = frames_of(graph, provider, request);
    let n = images.len();

    let caps: Vec<_> = images.iter().map(|i| provider.capture(*i)).collect();
    let times: Vec<Option<i64>> = caps.iter().map(|c| c.as_ref().and_then(|c| c.captured_unix_ms)).collect();
    let evs: Vec<Option<f32>> = caps
        .iter()
        .map(|c| c.as_ref().and_then(|c| tl::camera_ev(c.iso, c.shutter_s, c.aperture)))
        .collect();
    let seq = tl::Sequence::new(images.iter().zip(&times).map(|(i, t)| tl::Frame { id: i.0, time_ms: *t }).collect());

    let reference = data.hg_reference.and_then(|r| images.iter().position(|i| *i == r)).unwrap_or(0);
    let comp = tl::holy_grail(&evs, tl::HolyGrail { reference, rotate: data.hg_rotate, stretch: data.hg_stretch });

    let mut ev = Evaluator::new();
    let query = ev.shared_query(provider);
    let (mut before, mut after) = (Vec::with_capacity(n), Vec::with_capacity(n));
    for (k, image) in images.iter().enumerate() {
        before.push(measure_at(&mut ev, &query, graph, before_node, *image, provider, cancel, data.reference_rect)?);
        after.push(measure_at(&mut ev, &query, graph, after_node, *image, provider, cancel, data.reference_rect)?);
        progress(k + 1, n);
    }

    let after_f: Vec<f32> = after.iter().map(|v| v.unwrap_or(f32::NAN)).collect();
    let target = tl::deflicker_target(&after_f, data.deflicker_width);
    // The offsets that are inside the measured renderings.
    let applied: Vec<f32> = images.iter().map(|i| if data.deflicker { data.deflicker_offsets.get(i).copied().unwrap_or(0.0) } else { 0.0 }).collect();
    let next = tl::deflicker_pass(&after_f, &applied, data.deflicker_width);
    let residual = after.iter().any(Option::is_some).then(|| tl::deflicker_residual(&after_f, data.deflicker_width));

    // Keyframes follow the brightness the frames would have after Holy Grail compensation.
    let mut last = 0.0;
    let curve: Vec<f32> = (0..n)
        .map(|i| {
            if let Some(v) = before[i] {
                last = v + comp[i];
            }
            last
        })
        .collect();
    let suggested = tl::auto_keyframes_tolerance(&curve, request.keyframe_tolerance_ev);
    let jumps = tl::ev_jumps(&evs, tl::JUMP_MIN_EV);

    let frames = (0..n)
        .map(|i| FrameAnalysis {
            image: images[i],
            time_ms: times[i],
            camera_ev: evs[i],
            luma_before: before[i],
            luma_after: after[i],
            deflicker_target: after[i].map(|_| target[i]),
            holy_grail_ev: comp[i],
            deflicker_ev: next[i],
            is_keyframe: data.keyframes.contains(&images[i]),
            suggested_keyframe: suggested.binary_search(&i).is_ok(),
            ev_jump: jumps.iter().find(|j| j.index == i).map(|j| j.delta),
        })
        .collect();
    Ok(TimelapseAnalysis {
        node: request.node,
        frames,
        interval_ms: seq.interval_ms(),
        gaps: seq.gaps(request.gap_factor),
        jumps,
        reference,
        deflicker_residual: residual,
    })
}

/// Settings of [`run_deflicker`].
#[derive(Clone, Debug)]
pub struct DeflickerOptions {
    pub request: AnalysisRequest,
    /// Most passes (each renders the whole selection once).
    pub max_passes: usize,
    /// Stop when the residual is at most this many EV.
    pub threshold_ev: f32,
}

impl DeflickerOptions {
    pub fn new(node: NodeId) -> Self {
        DeflickerOptions { request: AnalysisRequest::new(node), max_passes: 4, threshold_ev: tl::DEFLICKER_THRESHOLD_EV }
    }
}

/// Result of [`run_deflicker`].
#[derive(Clone, Debug, PartialEq)]
pub struct DeflickerRun {
    /// Offsets in EV for the analysed images.
    pub offsets: BTreeMap<ImageId, f32>,
    /// Renderings of the whole selection that were measured.
    pub passes: usize,
    /// Largest |target - measured| of the last measurement in EV.
    pub residual: f32,
    pub converged: bool,
}

impl DeflickerRun {
    /// Stores the offsets (other images keep theirs) and switches deflicker on.
    pub fn apply(&self, data: &mut TimelapseData) {
        data.deflicker_offsets.extend(self.offsets.iter().map(|(k, v)| (*k, *v)));
        data.deflicker = true;
    }
}

/// Iterative deflicker: render, measure, pass; repeat until converged. Works on a copy of `graph`
/// that has deflicker on and starts from zero offsets for the analysed images (Holy Grail and every
/// other edit stay as they are, so the result flattens the curve the user actually sees).
pub fn run_deflicker(
    graph: &Graph,
    options: &DeflickerOptions,
    provider: &dyn ImageProvider,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<DeflickerRun, EvalError> {
    let node = options.request.node;
    let mut data = setup(graph, node)?.clone();
    let images = frames_of(graph, provider, &options.request);
    let after_node = options.request.after_node.unwrap_or(node);
    let width = data.deflicker_width;
    let max_passes = options.max_passes.max(1);
    let mut work = graph.clone();
    let mut offsets = vec![0.0f32; images.len()];
    let mut target: Vec<f32> = Vec::new();
    data.deflicker = true;
    let mut ev = Evaluator::new();
    // Only the offsets change between passes, never the membership or the keyframe curves.
    let query = ev.shared_query(provider);
    let (mut residual, mut passes) = (f32::INFINITY, 0usize);
    for pass in 0..max_passes {
        for (i, o) in images.iter().zip(&offsets) {
            data.deflicker_offsets.insert(*i, *o);
        }
        if !work.set_timelapse_data(node, data.clone()) {
            return Err(EvalError::WrongType { node, port: 0 });
        }
        let mut measured = Vec::with_capacity(images.len());
        for (k, image) in images.iter().enumerate() {
            measured.push(measure_at(&mut ev, &query, &work, after_node, *image, provider, cancel, data.reference_rect)?.unwrap_or(f32::NAN));
            progress(pass * images.len() + k + 1, max_passes * images.len());
        }
        passes += 1;
        // The target is fixed from the first measurement (no offsets yet) and kept for every pass.
        if pass == 0 {
            target = tl::deflicker_target(&measured, width);
        }
        residual = tl::deflicker_residual_to(&measured, &target);
        if tl::is_converged(residual, options.threshold_ev) || pass + 1 == max_passes {
            break;
        }
        offsets = tl::deflicker_step(&measured, &offsets, &target);
    }
    Ok(DeflickerRun {
        offsets: images.iter().copied().zip(offsets).collect(),
        passes,
        residual,
        converged: tl::is_converged(residual, options.threshold_ev),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rawgraph_core::{CaptureInfo, ImageBuf, Mode};

    use super::*;

    /// Flat grey frames: frame `k` (capture second `k`) has the brightness `gain[k]`; the catalog
    /// lists the frames scrambled so the sequence order has to come from the capture times.
    struct Synth {
        gain: Vec<f32>,
        shutter: Vec<f32>,
    }

    impl Synth {
        fn new(gain: Vec<f32>) -> Self {
            let shutter = vec![0.01; gain.len()];
            Synth { gain, shutter }
        }
        fn id(k: usize) -> ImageId {
            ImageId(100 + k as u64)
        }
    }

    impl ImageProvider for Synth {
        fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
            let g = *self.gain.get((id.0 - 100) as usize).ok_or("unknown image")?;
            let mut img = ImageBuf::new(4, 4);
            for p in img.data_mut().as_chunks_mut::<4>().0 {
                p.copy_from_slice(&[g, g, g, 1.0]);
            }
            Ok(Arc::new(img))
        }
        fn capture(&self, id: ImageId) -> Option<CaptureInfo> {
            let k = (id.0 - 100) as usize;
            Some(CaptureInfo {
                iso: Some(100.0),
                shutter_s: Some(self.shutter[k]),
                aperture: Some(4.0),
                captured_unix_ms: Some(k as i64 * 1000),
                ..Default::default()
            })
        }
        fn images(&self) -> Vec<ImageId> {
            let n = self.gain.len();
            (0..n).map(|k| Synth::id((k * 7) % n)).collect() // 7 is coprime to the sizes used below
        }
    }

    fn graph() -> (Graph, NodeId, NodeId) {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::TimelapseSource, [0.0; 2]);
        let tl = g.add_node(NodeKind::Timelapse, [1.0, 0.0]);
        g.connect(src, tl, 0).unwrap();
        (g, src, tl)
    }

    fn luma_of(img: &ImageBuf) -> f32 {
        img.pixel(0, 0)[0]
    }

    #[test]
    fn analysis_lists_the_sequence_in_time_order_with_ev_and_luma() {
        let n = 10;
        // Exposure doubles from frame 5 on and the pictures get twice as bright.
        let gain: Vec<f32> = (0..n).map(|k| if k < 5 { 0.1 } else { 0.2 }).collect();
        let mut p = Synth::new(gain);
        p.shutter[5..n].fill(0.02);
        let (g, _, tl) = graph();
        let a = analyze_timelapse(&g, &AnalysisRequest::new(tl), &p, &CancelToken::new(), &mut |_, _| {}).unwrap();
        assert_eq!(a.frames.len(), n);
        assert_eq!(a.frames.iter().map(|f| f.image).collect::<Vec<_>>(), (0..n).map(Synth::id).collect::<Vec<_>>());
        assert_eq!(a.interval_ms, Some(1000.0));
        assert!(a.gaps.is_empty());
        assert_eq!(a.jumps.len(), 1);
        assert_eq!(a.jumps[0].index, 5);
        assert_eq!(a.frames[5].ev_jump.map(|d| d.round()), Some(1.0));
        let l0 = a.frames[0].luma_before.unwrap();
        assert!((l0 - 0.1f32.log2()).abs() < 1e-5);
        assert!((a.frames[7].luma_before.unwrap() - 0.2f32.log2()).abs() < 1e-5);
        // Holy Grail: later frames are one stop too bright.
        assert!(a.frames[0].holy_grail_ev.abs() < 1e-6);
        assert!((a.frames[6].holy_grail_ev + 1.0).abs() < 1e-5);
        // The compensated brightness is flat, so the suggestion needs only the ends.
        assert_eq!(a.suggested_keyframes(), vec![Synth::id(0), Synth::id(n - 1)]);
        assert_eq!(a.reference, 0);
    }

    #[test]
    fn holy_grail_offsets_flatten_the_rendered_curve() {
        let n = 10;
        let gain: Vec<f32> = (0..n).map(|k| if k < 5 { 0.1 } else { 0.2 }).collect();
        let mut p = Synth::new(gain);
        p.shutter[5..n].fill(0.02);
        let (mut g, _, tl) = graph();
        let a = analyze_timelapse(&g, &AnalysisRequest::new(tl), &p, &CancelToken::new(), &mut |_, _| {}).unwrap();
        let mut data = g.timelapse_data(tl).unwrap().clone();
        a.apply_holy_grail(&mut data);
        assert!(g.set_timelapse_data(tl, data));
        let mut ev = Evaluator::new();
        let out: Vec<f32> = (0..n).map(|k| luma_of(&ev.eval_image(&g, tl, Synth::id(k), &p, &CancelToken::new()).unwrap())).collect();
        assert!(out.iter().all(|v| (v - 0.1).abs() < 1e-5), "{out:?}");
        // Switched off, the node passes the frames through.
        let mut data = g.timelapse_data(tl).unwrap().clone();
        data.holy_grail = false;
        g.set_timelapse_data(tl, data);
        let raw = luma_of(&ev.eval_image(&g, tl, Synth::id(7), &p, &CancelToken::new()).unwrap());
        assert!((raw - 0.2).abs() < 1e-6);
    }

    #[test]
    fn deflicker_run_smooths_the_flicker() {
        let n = 20;
        let gain: Vec<f32> = (0..n).map(|k| 0.1 * 2f32.powf(if k % 2 == 0 { 0.4 } else { -0.4 })).collect();
        let p = Synth::new(gain);
        let (mut g, _, tl) = graph();
        let mut data = g.timelapse_data(tl).unwrap().clone();
        data.deflicker_width = 3.0;
        g.set_timelapse_data(tl, data);
        let steps = |g: &Graph| {
            let mut ev = Evaluator::new();
            let l: Vec<f32> = (0..n).map(|k| luma_of(&ev.eval_image(g, tl, Synth::id(k), &p, &CancelToken::new()).unwrap()).log2()).collect();
            l.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
        };
        let before = steps(&g);
        assert!(before > 0.7, "{before}");
        let mut calls = 0;
        let run = run_deflicker(&g, &DeflickerOptions::new(tl), &p, &CancelToken::new(), &mut |_, _| calls += 1).unwrap();
        assert!(run.converged, "residual {}", run.residual);
        assert!(run.passes >= 2 && calls >= n * 2);
        assert_eq!(run.offsets.len(), n);
        let mut data = g.timelapse_data(tl).unwrap().clone();
        run.apply(&mut data);
        g.set_timelapse_data(tl, data);
        let after = steps(&g);
        assert!(after < 0.15, "{after}");
        // The analysis now sees an almost flat curve and offers no big correction.
        let a = analyze_timelapse(&g, &AnalysisRequest::new(tl), &p, &CancelToken::new(), &mut |_, _| {}).unwrap();
        assert!(a.deflicker_residual.unwrap() < 0.05);
    }

    #[test]
    fn subset_cancel_and_errors() {
        let p = Synth::new(vec![0.1; 9]);
        let (g, src, tl) = graph();
        let mut req = AnalysisRequest::new(tl);
        req.images = Some(vec![Synth::id(4), Synth::id(2), ImageId(1)]);
        let a = analyze_timelapse(&g, &req, &p, &CancelToken::new(), &mut |_, _| {}).unwrap();
        assert_eq!(a.frames.iter().map(|f| f.image).collect::<Vec<_>>(), vec![Synth::id(2), Synth::id(4)]);
        let cancel = CancelToken::new();
        cancel.cancel();
        assert_eq!(analyze_timelapse(&g, &AnalysisRequest::new(tl), &p, &cancel, &mut |_, _| {}), Err(EvalError::Cancelled));
        assert_eq!(analyze_timelapse(&g, &AnalysisRequest::new(src), &p, &CancelToken::new(), &mut |_, _| {}), Err(EvalError::WrongType { node: src, port: 0 }));
        assert!(matches!(analyze_timelapse(&g, &AnalysisRequest::new(NodeId(99)), &p, &CancelToken::new(), &mut |_, _| {}), Err(EvalError::UnknownNode(_))));
        let mut lone = Graph::new();
        let t = lone.add_node(NodeKind::Timelapse, [0.0; 2]);
        assert_eq!(analyze_timelapse(&lone, &AnalysisRequest::new(t), &p, &CancelToken::new(), &mut |_, _| {}), Err(EvalError::MissingInput { node: t, port: 0 }));
    }

    fn exposure_graph(keyframes: &[usize]) -> (Graph, NodeId, NodeId) {
        let (mut g, _, tl) = graph();
        let exp = g.add_node(NodeKind::Exposure, [2.0, 0.0]);
        g.connect(tl, exp, 0).unwrap();
        g.node_mut(exp).unwrap().mode = Mode::Individual;
        let mut data = g.timelapse_data(tl).unwrap().clone();
        data.keyframes = keyframes.iter().map(|k| Synth::id(*k)).collect();
        data.interp = rawgraph_timelapse::Interp::Linear;
        assert!(g.set_timelapse_data(tl, data));
        (g, tl, exp)
    }

    #[test]
    fn keyframe_values_are_interpolated_behind_a_timelapse_node() {
        let p = Synth::new(vec![0.1; 11]);
        let (mut g, _, exp) = exposure_graph(&[0, 10]);
        g.node_mut(exp).unwrap().set_param("ev", Synth::id(0), 0.0);
        g.node_mut(exp).unwrap().set_param("ev", Synth::id(10), 2.0);
        let mut ev = Evaluator::new();
        let out = |ev: &mut Evaluator, g: &Graph, k: usize| luma_of(&ev.eval_image(g, exp, Synth::id(k), &p, &CancelToken::new()).unwrap());
        assert!((out(&mut ev, &g, 0) - 0.1).abs() < 1e-6);
        assert!((out(&mut ev, &g, 10) - 0.4).abs() < 1e-5);
        // Frame 5 is halfway: +1 EV.
        assert!((out(&mut ev, &g, 5) - 0.2).abs() < 1e-5);
        assert!((out(&mut ev, &g, 3) - 0.1 * 2f32.powf(0.6)).abs() < 1e-5);
        // Its own value wins over the interpolation.
        g.node_mut(exp).unwrap().set_param("ev", Synth::id(5), -1.0);
        assert!((out(&mut ev, &g, 5) - 0.05).abs() < 1e-5);
        // Moving a keyframe value re-renders the frames between (the caches see it).
        g.node_mut(exp).unwrap().set_param("ev", Synth::id(10), 0.0);
        assert!((out(&mut ev, &g, 3) - 0.1).abs() < 1e-5);
    }

    #[test]
    fn graphs_without_keyframes_or_without_a_timelapse_node_do_not_interpolate() {
        let p = Synth::new(vec![0.1; 11]);
        // Timelapse node without keyframes.
        let (mut g, _, exp) = exposure_graph(&[]);
        g.node_mut(exp).unwrap().set_param("ev", Synth::id(0), 2.0);
        let mut ev = Evaluator::new();
        let v = luma_of(&ev.eval_image(&g, exp, Synth::id(4), &p, &CancelToken::new()).unwrap());
        assert!((v - 0.1).abs() < 1e-6);
        // Plain Source graph: Individual values stay with their image.
        let mut plain = Graph::new();
        let s = plain.add_node(NodeKind::Source, [0.0; 2]);
        let e = plain.add_node(NodeKind::Exposure, [0.0; 2]);
        plain.connect(s, e, 0).unwrap();
        plain.node_mut(e).unwrap().mode = Mode::Individual;
        plain.node_mut(e).unwrap().set_param("ev", Synth::id(0), 2.0);
        plain.node_mut(e).unwrap().set_param("ev", Synth::id(10), 2.0);
        let v = luma_of(&ev.eval_image(&plain, e, Synth::id(4), &p, &CancelToken::new()).unwrap());
        assert!((v - 0.1).abs() < 1e-6);
    }

    #[test]
    fn temperature_goes_through_mired_and_choices_hold() {
        let p = Synth::new(vec![0.1; 11]);
        let (mut g, tl, _) = exposure_graph(&[0, 10]);
        let dev = g.add_node(NodeKind::Develop, [3.0, 0.0]);
        g.connect(tl, dev, 0).unwrap();
        g.node_mut(dev).unwrap().mode = Mode::Individual;
        g.node_mut(dev).unwrap().set_param("temperature", Synth::id(0), 2000.0);
        g.node_mut(dev).unwrap().set_param("temperature", Synth::id(10), 10000.0);
        let cap = |i: ImageId| p.capture(i);
        let images = p.images();
        let catalog = Catalog { images: &images, capture: &cap, memo: None };
        let at5 = g.resolved_node(dev, Synth::id(5), &catalog).unwrap();
        let t = at5.param("temperature", Synth::id(5));
        assert!((t - 1.0e6 / 300.0).abs() < 1.0, "{t}");
        // A node outside the Timelapse chain is untouched.
        let own = g.resolved_node(dev, Synth::id(0), &catalog).unwrap();
        assert!(matches!(own, std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn validation_requires_a_timelapse_source() {
        let mut g = Graph::new();
        let plain = g.add_node(NodeKind::Source, [0.0; 2]);
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        g.connect(plain, tl, 0).unwrap();
        let issues = g.validate();
        assert!(issues.iter().any(|i| i.node == tl && i.message.contains("Timelapse Source")), "{issues:?}");
        let ts = g.add_node(NodeKind::TimelapseSource, [0.0; 2]);
        g.connect(ts, tl, 0).unwrap();
        // A second wire keeps the plain source too, but a Timelapse Source is now upstream.
        assert!(g.validate().iter().all(|i| !i.message.contains("Timelapse Source")));
        // Through other nodes it still counts.
        let exp = g.add_node(NodeKind::Exposure, [0.0; 2]);
        let tl2 = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        g.connect(ts, exp, 0).unwrap();
        g.connect(exp, tl2, 0).unwrap();
        assert_eq!(g.timelapse_source_of(tl2), Some(ts));
        assert!(g.validate().iter().all(|i| i.node != tl2));
    }

    #[test]
    fn deflicker_on_a_ramp_converges_with_a_fixed_target_and_keeps_the_ends() {
        let n = 40;
        // A steady brightening (+2 EV over the sequence) with flicker on top.
        let gain: Vec<f32> = (0..n).map(|k| 0.05 * 2f32.powf(k as f32 * 2.0 / n as f32 + if k % 2 == 0 { 0.3 } else { -0.3 })).collect();
        let p = Synth::new(gain.clone());
        let (mut g, _, tl) = graph();
        let mut data = g.timelapse_data(tl).unwrap().clone();
        data.deflicker_width = 3.0;
        g.set_timelapse_data(tl, data);
        let run = run_deflicker(&g, &DeflickerOptions::new(tl), &p, &CancelToken::new(), &mut |_, _| {}).unwrap();
        assert!(run.converged, "{}", run.residual);
        // The ends are only corrected by the flicker (about 0.3 EV), never dragged flat.
        let first = run.offsets[&Synth::id(0)];
        let last = run.offsets[&Synth::id(n - 1)];
        assert!(first.abs() < 0.6 && last.abs() < 0.6, "{first} {last}");
        let mut data = g.timelapse_data(tl).unwrap().clone();
        run.apply(&mut data);
        g.set_timelapse_data(tl, data);
        let mut ev = Evaluator::new();
        let l: Vec<f32> = (0..n).map(|k| luma_of(&ev.eval_image(&g, tl, Synth::id(k), &p, &CancelToken::new()).unwrap()).log2()).collect();
        let steps: Vec<f32> = l.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(steps.iter().all(|s| *s > 0.0 && *s < 0.15), "{steps:?}");
        // The ramp survives: about +2 EV from the first to the last frame.
        assert!((l[n - 1] - l[0] - 2.0 * (n - 1) as f32 / n as f32).abs() < 0.35, "{}", l[n - 1] - l[0]);
    }

    #[test]
    fn analysing_five_thousand_frames_is_not_quadratic() {
        let n = 5000;
        let gain: Vec<f32> = (0..n).map(|k| 0.1 + (k % 5) as f32 * 0.01).collect();
        let p = Synth::new(gain);
        let (g, _, tl) = graph();
        let start = std::time::Instant::now();
        let a = analyze_timelapse(&g, &AnalysisRequest::new(tl), &p, &CancelToken::new(), &mut |_, _| {}).unwrap();
        let elapsed = start.elapsed();
        eprintln!("analysis of {n} frames took {elapsed:?}");
        assert_eq!(a.frames.len(), n);
        assert!(elapsed.as_secs() < 60, "{elapsed:?}");
    }
}

