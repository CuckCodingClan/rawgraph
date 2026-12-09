//! Stabilize node.
//!
//! Two separate parts:
//!
//! * [`analyze_stabilize`] is an explicit job (the app runs it on a worker thread, with progress, a real
//!   stop and "continue"). It looks at every image of the sequence at a fixed size (long edge at most
//!   [`stab::ANALYSIS_SIZE`], fetched through [`ImageProvider::image_at_most`]), registers it against its
//!   neighbours, tracks the points and lines, forgets the pixels again and returns one pose per image in
//!   units of the long side. The result is kept in the node ([`rawgraph_core::StabilizeAnalysis`]).
//! * Evaluating the node only reads those stored poses: path smoothing, the uniform crop and one warp per
//!   image. Without a (current) analysis the image passes through unchanged and the node says so. The
//!   poses do not depend on the size of the picture being evaluated, so the preview, the thumbnails and the
//!   export move every image identically and use the same crop factor.
//!
//! Which image's data counts: the points, lines and the analysis are read from the reference image's entry
//! of the node, and the settings from the first image of the sequence. In Individual mode the entries of
//! the other images are therefore not used by this node.

use rawgraph_core::{AnalysedFrame, AnalysedPose, Fnv, StabilizeAnalysis, TrackSet, MAX_ANALYSIS_NOTES};

use super::*;
use fx::stabilize as stab;

/// `QueryMemo` slot of the fingerprint of an analysis' inputs.
const SCRATCH_INPUTS: u8 = 1;

/// Settings of a Stabilize node, read once per evaluation.
struct Settings {
    rotation: bool,
    scale: bool,
    roi: stab::Roi,
    use_angles: bool,
    auto_points: usize,
    /// 0 fixed, 1 smoothed.
    mode: usize,
    width: usize,
    filter: stab::SmoothFilter,
    /// 0 uniform crop, 1 mirror edges, 2 none.
    crop: usize,
    reference_choice: usize,
    keyframe: usize,
}

fn settings(node: &rawgraph_core::Node, any: ImageId) -> Settings {
    let p = |name: &str| node.param(name, any);
    let roi = if node.toggle("roi_on", any) {
        stab::Roi { x0: p("roi_left") / 100.0, y0: p("roi_top") / 100.0, x1: p("roi_right") / 100.0, y1: p("roi_bottom") / 100.0 }
    } else {
        stab::Roi::FULL
    };
    Settings {
        rotation: node.toggle("rotation", any),
        scale: node.toggle("scale", any),
        roi,
        use_angles: node.toggle("use_angles", any),
        auto_points: p("auto_points").round().max(0.0) as usize,
        mode: node.choice("mode", any),
        width: p("smooth_frames").round().max(3.0) as usize,
        filter: if node.choice("smooth_filter", any) == 1 { stab::SmoothFilter::SavitzkyGolay } else { stab::SmoothFilter::Gaussian },
        crop: node.choice("crop", any),
        reference_choice: node.choice("reference", any),
        keyframe: p("keyframe").round().max(1.0) as usize,
    }
}

impl Settings {
    fn reference(&self, n: usize) -> usize {
        match self.reference_choice {
            1 => n / 2,
            2 => self.keyframe.saturating_sub(1).min(n.saturating_sub(1)),
            _ => 0,
        }
    }

    fn reg_options(&self) -> stab::RegOptions {
        stab::RegOptions { rotation: self.rotation, scale: self.scale, roi: self.roi, use_angles: self.use_angles }
    }
}

/// The node's tracking data (points, lines, stored analysis) lives in the entry of the reference image.
fn tracks_of(node: &rawgraph_core::Node, image: ImageId) -> Option<&TrackSet> {
    match node.data(image) {
        Some(NodeData::Tracking(t)) => Some(t),
        _ => None,
    }
}

/// The image whose entry of the node holds the points, lines and the analysis (the reference image).
pub fn stabilize_data_image(graph: &Graph, node: NodeId, provider: &dyn ImageProvider) -> Option<ImageId> {
    let n = graph.node(node).filter(|n| n.kind == NodeKind::Stabilize)?;
    let images = provider.images();
    let memo = QueryMemo::default();
    let env = Env { provider, images: &images, view_tone: ToneMap::Aces2, control: false, memo: &memo };
    let frames = env.cat(|c| graph.stabilize_frames(node, c));
    let first = *frames.first()?;
    frames.get(settings(n, first).reference(frames.len())).copied()
}

/// What the analysis job and the fingerprint of its inputs see of the provider: the same, except that the
/// revision is 0 (a preview size change must not make an analysis out of date) and, for the job, the pictures
/// come at analysis size.
struct StabProvider<'a> {
    inner: &'a dyn ImageProvider,
    edge: Option<u32>,
}

/// The capture without the level angles: whether a file's roll / pitch were read (a project scanned
/// before they existed, or an export reading the file afresh) must not make an analysis out of date.
fn without_angles(mut c: CaptureInfo) -> CaptureInfo {
    c.roll_deg = None;
    c.pitch_deg = None;
    c.angles_read = false;
    c.body_serial = None;
    c.lens_serial = None;
    c.exposure_program = None;
    c.exposure_mode = None;
    c.metering_mode = None;
    c.wb_mode = None;
    c.light_source = None;
    c.exposure_bias = None;
    c.software = None;
    c.extra_read = false;
    c
}

impl ImageProvider for StabProvider<'_> {
    fn image(&self, id: ImageId) -> Result<Arc<ImageBuf>, String> {
        match self.edge {
            Some(edge) => self.inner.image_at_most(id, edge),
            None => self.inner.image(id),
        }
    }
    fn capture(&self, id: ImageId) -> Option<CaptureInfo> {
        // The analysis job reads the angles; the fingerprint of the inputs leaves them out.
        let c = self.inner.capture(id);
        if self.edge.is_some() { c } else { c.map(without_angles) }
    }
    fn images(&self) -> Vec<ImageId> {
        self.inner.images()
    }
    // `full_size` is not passed on: an export provider decodes the full file to answer it (all N files
    // over the sequence), and a preview provider knows it only after loading, which would make the
    // analysis out of date for nothing.
    fn lens_profile(&self, id: ImageId) -> Option<LensProfile> {
        self.inner.lens_profile(id)
    }
}

fn hash_tracks(t: Option<&TrackSet>, h: &mut Fnv) {
    // No data and data without points and lines (what holds only a stored analysis) are the same input.
    let Some(t) = t.filter(|t| t.reference.is_some() || !t.points.is_empty() || !t.lines.is_empty()) else {
        h.write_u8(0);
        return;
    };
    h.write_u8(1);
    t.reference.map(|r| r.0).hash(h);
    h.write_usize(t.points.len());
    for p in &t.points {
        h.write_u32(p.id);
        p.pos.map(f32::to_bits).hash(h);
    }
    h.write_usize(t.lines.len());
    for l in &t.lines {
        h.write_u32(l.id);
        l.a.map(f32::to_bits).hash(h);
        l.b.map(f32::to_bits).hash(h);
        l.kind.hash(h);
    }
}

/// What an analysis of this node depends on: the image list, what each image looks like at the node's input
/// (the fingerprints of the upstream nodes, with the provider revision left out), the registration settings,
/// the reference image and the points and lines. Smoothing and crop settings are not part of it. The value
/// is kept in the project, so it uses a hash that is stable between runs.
fn analysis_inputs(graph: &Graph, node: &rawgraph_core::Node, frames: &[ImageId], env: &Env, visiting: &mut Vec<NodeId>) -> Result<u64, EvalError> {
    if let Some(v) = env.memo.scratch(node.id, SCRATCH_INPUTS) {
        return Ok(v);
    }
    let Some(&first) = frames.first() else { return Ok(0) };
    let st = settings(node, first);
    let ref_idx = st.reference(frames.len());
    let stable = StabProvider { inner: env.provider, edge: None };
    let senv = Env { provider: &stable, ..*env };
    let mut h = Fnv::default();
    h.write(b"stabilize-analysis-1");
    h.write_usize(frames.len());
    (st.rotation, st.scale, st.use_angles, st.auto_points, ref_idx).hash(&mut h);
    for v in [st.roi.x0, st.roi.y0, st.roi.x1, st.roi.y1] {
        v.to_bits().hash(&mut h);
    }
    hash_tracks(tracks_of(node, frames[ref_idx]), &mut h);
    for &m in frames {
        let (up, port) = env.input_edge(graph, node.id, 0, m).ok_or(EvalError::MissingInput { node: node.id, port: 0 })?;
        h.write_u64(m.0);
        port.hash(&mut h);
        h.write_u64(node_fingerprint(graph, up, m, &senv, &mut FingerprintMemo::new(), visiting)?);
    }
    let v = h.finish();
    env.memo.set_scratch(node.id, SCRATCH_INPUTS, v);
    Ok(v)
}

/// How the stored analysis relates to the node as it is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StabilizeState {
    /// No analysis has been run.
    NotAnalysed,
    /// A stopped run: the images done are kept, the job can continue.
    Partial,
    /// The images or settings changed since the analysis.
    OutOfDate,
    Current,
}

fn state_of(stored: Option<&StabilizeAnalysis>, inputs_now: u64) -> StabilizeState {
    match stored {
        None => StabilizeState::NotAnalysed,
        Some(a) if a.inputs != inputs_now => StabilizeState::OutOfDate,
        Some(a) if !a.complete => StabilizeState::Partial,
        Some(_) => StabilizeState::Current,
    }
}

/// What the evaluation needs of a current analysis; one per node, rebuilt when the analysis or the smoothing
/// and crop settings change.
pub(crate) struct StabPlan {
    index: HashMap<ImageId, usize>,
    corr: Vec<stab::Sim>,
    crop: stab::Crop,
    edge: stab::Edge,
}

/// The findings and the plan of the last evaluation of a node.
pub(crate) struct StabCache {
    key: u64,
    pub(crate) plan: Option<Arc<StabPlan>>,
    notes: Vec<String>,
    skipped: HashSet<ImageId>,
}

fn sim_of(p: &AnalysedPose) -> stab::Sim {
    stab::Sim { tx: p.tx, ty: p.ty, rot: p.rot, scale: p.scale }
}

fn pose_of(s: &stab::Sim) -> AnalysedPose {
    AnalysedPose { tx: s.tx, ty: s.ty, rot: s.rot, scale: s.scale }
}

fn path_mode(st: &Settings) -> stab::PathMode {
    if st.mode == 1 {
        stab::PathMode::Smoothed { width: st.width, filter: st.filter }
    } else {
        stab::PathMode::Fixed
    }
}

/// Builds the plan from a current analysis: path, crop, findings.
fn build_plan(analysis: &StabilizeAnalysis, st: &Settings) -> (StabPlan, Vec<String>) {
    let poses: Vec<stab::Sim> = analysis.frames.iter().map(|f| sim_of(&f.pose)).collect();
    let corr = stab::corrections(&poses, path_mode(st));
    let mut notes: Vec<String> = analysis.notes.clone();
    let (crop, edge) = match st.crop {
        0 => {
            let plan = stab::plan_crop(&corr, analysis.aspect.max(1e-3));
            if plan.limited {
                notes.push(if plan.possible <= 0.0 {
                    format!("the images have no common area: the crop is limited to {:.0} % of the width and empty edges show", stab::MIN_CROP * 100.0)
                } else {
                    format!(
                        "the sequence moves too much for a uniform crop (it would keep {:.0} %): limited to {:.0} % of the width, empty edges show",
                        plan.possible * 100.0,
                        stab::MIN_CROP * 100.0
                    )
                });
            } else if plan.crop.k < 1.0 {
                notes.push(format!("the uniform crop keeps {:.0} % of the image width", plan.crop.k * 100.0));
            }
            if !plan.outliers.is_empty() {
                let list: Vec<String> = plan.outliers.iter().take(5).map(|i| (i + 1).to_string()).collect();
                notes.push(format!(
                    "{} far-off image(s) (no. {}{}) are left out of the crop and show empty edges",
                    plan.outliers.len(),
                    list.join(", "),
                    if plan.outliers.len() > 5 { ", ..." } else { "" }
                ));
            }
            (plan.crop, stab::Edge::Transparent)
        }
        1 => (stab::Crop::FULL, stab::Edge::Mirror),
        _ => (stab::Crop::FULL, stab::Edge::Transparent),
    };
    let index = analysis.frames.iter().enumerate().map(|(i, f)| (f.image, i)).collect();
    (StabPlan { index, corr, crop, edge }, notes)
}

/// Summary of a Stabilize node for the user interface.
#[derive(Clone, Debug, PartialEq)]
pub struct StabilizeStatus {
    pub state: StabilizeState,
    /// Images in the sequence.
    pub images: usize,
    /// Images the stored analysis has done (all of them when current).
    pub analysed: usize,
    /// Images the analysis could not use.
    pub skipped: usize,
    /// Crop factor (share of the width kept) the uniform crop gives; `None` if there is no current analysis or no crop.
    pub crop: Option<f64>,
    pub notes: Vec<String>,
}

/// The state of the analysis of `node` and what the evaluation will tell about it. Hashes the images of the
/// sequence once, so ask when something changed, not for every redraw. `None` for other node kinds.
pub fn stabilize_status(graph: &Graph, node: NodeId, provider: &dyn ImageProvider) -> Option<StabilizeStatus> {
    let n = graph.node(node).filter(|n| n.kind == NodeKind::Stabilize)?;
    let images = provider.images();
    let memo = QueryMemo::default();
    let env = Env { provider, images: &images, view_tone: ToneMap::Aces2, control: false, memo: &memo };
    let frames = env.cat(|c| graph.stabilize_frames(node, c));
    let mut out = StabilizeStatus { state: StabilizeState::NotAnalysed, images: frames.len(), analysed: 0, skipped: 0, crop: None, notes: Vec::new() };
    let Some(&first) = frames.first() else { return Some(out) };
    let st = settings(n, first);
    let stored = tracks_of(n, frames[st.reference(frames.len())]).and_then(|t| t.analysis.as_ref());
    let inputs = analysis_inputs(graph, n, &frames, &env, &mut vec![node]).ok()?;
    out.state = state_of(stored, inputs);
    if let Some(a) = stored {
        out.analysed = a.frames.len();
        out.skipped = a.skipped();
        if out.state == StabilizeState::Current && a.frames.len() == frames.len() {
            let (plan, notes) = build_plan(a, &st);
            out.crop = (st.crop == 0).then_some(plan.crop.k);
            out.notes = notes;
        } else {
            out.notes = a.notes.clone();
        }
    }
    Some(out)
}

/// The text a node without a usable analysis shows.
fn passthrough_note(state: StabilizeState) -> &'static str {
    match state {
        StabilizeState::OutOfDate => "Stabilize: analysis out of date (images pass through unchanged; analyse again)",
        StabilizeState::Partial => "Stabilize: analysis incomplete (images pass through unchanged; continue the analysis)",
        _ => "Stabilize: analysis needed (images pass through unchanged)",
    }
}

/// Adds what decides the result of the node for any image to the fingerprint: whether an analysis is current
/// and, if so, which. Costs one pass over the sequence per evaluation call (not per image of a batch).
pub(crate) fn hash_state(
    graph: &Graph,
    node: &rawgraph_core::Node,
    frames: &[ImageId],
    env: &Env,
    visiting: &mut Vec<NodeId>,
    h: &mut DefaultHasher,
) -> Result<(), EvalError> {
    let Some(&first) = frames.first() else { return Ok(()) };
    let st = settings(node, first);
    let stored = tracks_of(node, frames[st.reference(frames.len())]).and_then(|t| t.analysis.as_ref());
    let state = state_of(stored, analysis_inputs(graph, node, frames, env, visiting)?);
    (state as u8).hash(h);
    if state == StabilizeState::Current {
        stored.map(|a| a.digest).hash(h);
    }
    Ok(())
}

impl Evaluator {
    /// Findings of the Stabilize nodes at or above `node` for `image` that were evaluated: the analysis' notes, the
    /// crop, and whether this image was skipped by the analysis. Unlike [`Evaluator::notes`] they are there for every
    /// image once the node has been evaluated.
    pub(crate) fn stabilize_notes(&self, graph: &Graph, node: NodeId, image: ImageId) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = Some(node);
        for _ in 0..16 {
            let Some(id) = cur else { break };
            if graph.node(id).is_some_and(|n| n.kind == NodeKind::Stabilize) {
                if let Some(c) = self.stab.get(&id) {
                    out.extend(c.notes.iter().cloned());
                    if c.skipped.contains(&image) {
                        out.push("Stabilize: the analysis could not use this image; it keeps the position of the one before".to_owned());
                    }
                }
            }
            cur = graph.input_of(id, 0);
        }
        out
    }

    /// The plan of `node` for its stored analysis, or `None` when there is no current one. Cached; rebuilt when the
    /// analysis or the path and crop settings change.
    fn stabilize_plan(
        &mut self,
        graph: &Graph,
        node: &rawgraph_core::Node,
        image: ImageId,
        frames: &[ImageId],
        env: &Env,
        visiting: &mut Vec<NodeId>,
    ) -> Result<Option<Arc<StabPlan>>, EvalError> {
        let st = settings(node, frames[0]);
        let stored = tracks_of(node, frames[st.reference(frames.len())]).and_then(|t| t.analysis.as_ref());
        let inputs = match self.stab_inputs.as_ref().and_then(|m| m.get(&node.id)) {
            Some(v) => *v,
            None => {
                let v = analysis_inputs(graph, node, frames, env, visiting)?;
                if let Some(m) = self.stab_inputs.as_mut() {
                    m.insert(node.id, v);
                }
                v
            }
        };
        let state = state_of(stored, inputs);
        let mut h = Fnv::default();
        h.write_u8(state as u8);
        if let Some(a) = stored.filter(|_| state == StabilizeState::Current) {
            h.write_u64(a.digest);
            (st.mode, st.width, st.filter == stab::SmoothFilter::SavitzkyGolay, st.crop).hash(&mut h);
        }
        let key = h.finish();
        if let Some(c) = self.stab.get(&node.id).filter(|c| c.key == key) {
            return Ok(c.plan.clone());
        }
        let current = stored.filter(|a| state == StabilizeState::Current && a.frames.len() == frames.len() && a.frames.iter().zip(frames).all(|(f, m)| f.image == *m));
        let (plan, notes, skipped) = match current {
            Some(a) => {
                let (plan, notes) = build_plan(a, &st);
                (Some(Arc::new(plan)), notes, a.frames.iter().filter(|f| f.skipped).map(|f| f.image).collect())
            }
            None => {
                let state = if state == StabilizeState::Current { StabilizeState::OutOfDate } else { state };
                (None, vec![passthrough_note(state).to_owned()], HashSet::new())
            }
        };
        for note in &notes {
            self.push_note(node.id, image, note.clone());
        }
        self.stab.insert(node.id, StabCache { key, plan: plan.clone(), notes, skipped });
        Ok(plan)
    }

    /// Stabilize: the image is moved by the correction its position in the sequence asks for (from the stored analysis).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn eval_stabilize(
        &mut self,
        graph: &Graph,
        node: &rawgraph_core::Node,
        image: ImageId,
        fingerprint: u64,
        env: &Env,
        cancel: &CancelToken,
        visiting: &mut Vec<NodeId>,
        memo: &mut FingerprintMemo,
    ) -> Result<(u64, Value), EvalError> {
        let key: Key = (node.id, image, env.control);
        if let Some(entry) = self.cache.get(&key) {
            if entry.fingerprint == fingerprint {
                self.hits += 1;
                if let Some(hit) = self.timing_hit.last_mut() {
                    *hit = true;
                }
                return Ok((fingerprint, entry.value.clone()));
            }
        }
        let frames = env.cat(|c| graph.stabilize_frames(node.id, c));
        if !frames.contains(&image) {
            return Err(EvalError::NotInCollection { node: node.id });
        }
        let plan = self.stabilize_plan(graph, node, image, &frames, env, visiting)?;
        if cancel.is_cancelled() {
            return Err(EvalError::Cancelled);
        }
        let (up, port) = env.input_edge(graph, node.id, 0, image).ok_or(EvalError::MissingInput { node: node.id, port: 0 })?;
        let (_, value) = self.eval_node(graph, up, image, env, cancel, visiting, memo)?;
        self.release(&[up], image);
        let Value::Images(src) = output_value(graph, up, port, value);
        let out = match plan.as_ref().and_then(|p| p.index.get(&image).map(|&i| (p, i))) {
            Some((plan, idx)) => {
                let corr = plan.corr.get(idx).copied().unwrap_or(stab::Sim::IDENTITY);
                let identity = corr.tx.abs() < 1e-9 && corr.ty.abs() < 1e-9 && corr.rot.abs() < 1e-9 && (corr.scale - 1.0).abs() < 1e-9;
                if identity && plan.crop == stab::Crop::FULL {
                    src
                } else {
                    Arc::new(stab::warp(&src, &corr, &plan.crop, plan.edge, stab::Interp::Bicubic))
                }
            }
            None => src,
        };
        let value = Value::Images(out);
        self.misses += 1;
        self.cache.insert(key, Entry { fingerprint, value: value.clone() });
        Ok((fingerprint, value))
    }
}

// ---- the analysis job -------------------------------------------------------------------

/// Runs the analysis of a Stabilize node over its whole input sequence.
///
/// Every image is fetched through the node's input at analysis size (the provider's
/// [`ImageProvider::image_at_most`] with [`stab::ANALYSIS_SIZE`]), registered, and released again; nothing but
/// small grey copies (only when points or lines are wanted) is kept between images. `progress(done, total)` is
/// called for every image. A stop through `cancel` returns `Ok` with an incomplete analysis (`complete == false`)
/// holding the images done so far: pass it back as `resume` to continue with the next image, and the final result
/// equals that of one uninterrupted run. A `resume` that was made for other inputs is ignored.
///
/// Images that cannot be read or differ in shape from the first usable one are skipped (they keep the pose of
/// their predecessor, flagged in the result and named in its notes); only a node without input or without any
/// usable image is an error.
pub fn analyze_stabilize(
    graph: &Graph,
    node: NodeId,
    provider: &dyn ImageProvider,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(usize, usize),
    resume: Option<StabilizeAnalysis>,
) -> Result<StabilizeAnalysis, EvalError> {
    let n = graph.node(node).filter(|n| n.kind == NodeKind::Stabilize).ok_or(EvalError::UnknownNode(node))?;
    let images = provider.images();
    let memo = QueryMemo::default();
    let analysis_provider = StabProvider { inner: provider, edge: Some(stab::ANALYSIS_SIZE) };
    let env = Env { provider: &analysis_provider, images: &images, view_tone: ToneMap::Aces2, control: false, memo: &memo };
    let frames = env.cat(|c| graph.stabilize_frames(node, c));
    let total = frames.len();
    let Some(&first) = frames.first() else { return Err(EvalError::MissingInput { node, port: 0 }) };
    let st = settings(n, first);
    let ref_idx = st.reference(total);
    let tracks = tracks_of(n, frames[ref_idx]).cloned().map(|mut t| {
        t.analysis = None;
        t
    });
    let wants_tracks = tracks.as_ref().is_some_and(|t| !t.is_empty()) || st.auto_points > 0;
    let inputs = analysis_inputs(graph, n, &frames, &env, &mut Vec::new())?;
    let opt = st.reg_options();

    let mut ev = Evaluator::new();
    ev.set_keep_intermediates(false);
    let mut load = |i: usize| -> Result<Arc<ImageBuf>, EvalError> {
        let m = frames[i];
        let (up, port) = env.input_edge(graph, node, 0, m).ok_or(EvalError::MissingInput { node, port: 0 })?;
        let result = ev.eval_node(graph, up, m, &env, cancel, &mut Vec::new(), &mut FingerprintMemo::new());
        ev.cache.clear();
        ev.pre_tone.clear();
        ev.grids.clear();
        let (_, value) = result?;
        let Value::Images(img) = output_value(graph, up, port, value);
        Ok(img)
    };
    let roll_of = |i: usize| if st.use_angles { provider.capture(frames[i]).and_then(|c| c.roll_deg) } else { None };

    // Where the run stands: one entry per image done (skipped ones carry the previous pose), the positions of the
    // usable ones, and the tracker over those.
    let mut done: Vec<AnalysedFrame> = Vec::new();
    let mut accepted: Vec<usize> = Vec::new();
    let mut aspect = 0.0;
    let mut notes: Vec<String> = Vec::new();
    let mut tracker: Option<stab::Tracker> = None;

    if let Some(r) = resume.filter(|r| r.inputs == inputs && r.frames.len() <= total && r.frames.iter().zip(&frames).all(|(f, m)| f.image == *m)) {
        if r.complete {
            return Ok(r);
        }
        let usable: Vec<usize> = (0..r.frames.len()).filter(|&i| !r.frames[i].skipped).collect();
        let restored = (|| {
            let &last = usable.last()?;
            let anchor = usable.iter().position(|&i| i == r.anchor).unwrap_or(usable.len() - 1);
            let prev = stab::frame_of(load(last).ok()?.as_ref(), roll_of(last));
            let anchor_frame = if usable[anchor] == last { prev.clone() } else { stab::frame_of(load(usable[anchor]).ok()?.as_ref(), roll_of(usable[anchor])) };
            let state: Vec<(stab::Sim, f32, bool)> = usable.iter().map(|&i| (sim_of(&r.frames[i].pose), r.frames[i].confidence, r.frames[i].registered)).collect();
            Some(stab::Tracker::resume(opt, wants_tracks, r.aspect, state, prev, (anchor, anchor_frame)))
        })();
        match restored {
            Some(t) => {
                tracker = Some(t);
                aspect = r.aspect;
                accepted = usable;
                notes = r.notes.clone();
                done = r.frames;
            }
            None if cancel.is_cancelled() => return Ok(r),
            None => {}
        }
    }

    let mut cancelled = false;
    #[allow(clippy::needless_range_loop)] // `i` is the image number for the loader, the progress and the notes as well
    for i in done.len()..total {
        if cancel.is_cancelled() {
            cancelled = true;
            break;
        }
        progress(i, total);
        let skip = |done: &mut Vec<AnalysedFrame>, notes: &mut Vec<String>, why: String| {
            let pose = done.last().map_or(AnalysedPose::IDENTITY, |f| f.pose);
            done.push(AnalysedFrame { image: frames[i], pose, confidence: 0.0, registered: false, skipped: true });
            notes.push(format!("image {} was skipped: {why}", i + 1));
        };
        let img = match load(i) {
            Ok(img) => img,
            Err(EvalError::Cancelled) => {
                cancelled = true;
                break;
            }
            Err(e) => {
                skip(&mut done, &mut notes, e.to_string());
                continue;
            }
        };
        let t = tracker.get_or_insert_with(|| stab::Tracker::new(opt, wants_tracks));
        match t.push(&img, roll_of(i)) {
            Ok(()) => {
                if accepted.is_empty() {
                    aspect = img.width() as f64 / img.height() as f64;
                }
                accepted.push(i);
                let (sim, confidence, registered) = t.last_state().unwrap_or((stab::Sim::IDENTITY, 1.0, true));
                done.push(AnalysedFrame { image: frames[i], pose: pose_of(&sim), confidence, registered, skipped: false });
            }
            Err(why) => skip(&mut done, &mut notes, why),
        }
    }

    let partial = |done: Vec<AnalysedFrame>, notes: Vec<String>, tracker: &stab::Tracker| {
        let mut a = StabilizeAnalysis::new(inputs);
        a.aspect = aspect;
        a.anchor = accepted.get(tracker.anchor_index()).copied().unwrap_or(0);
        a.frames = done;
        a.notes = notes;
        a.notes.truncate(MAX_ANALYSIS_NOTES);
        a.seal();
        a
    };
    if accepted.is_empty() {
        if cancelled {
            let mut a = StabilizeAnalysis::new(inputs);
            a.frames = done;
            a.notes = notes;
            a.seal();
            return Ok(a);
        }
        return Err(EvalError::Failed { node, message: "no image could be analysed".to_owned() });
    }
    let Some(mut tracker) = tracker else { return Err(EvalError::Failed { node, message: "no image could be analysed".to_owned() }) };
    if cancelled {
        return Ok(partial(done, notes, &tracker));
    }

    // Points and lines look at every image again through its grey copy; a resumed run lacks those of the images done.
    if wants_tracks {
        for k in tracker.missing_small() {
            if cancel.is_cancelled() {
                return Ok(partial(done, notes, &tracker));
            }
            progress(accepted[k], total);
            match load(accepted[k]) {
                Ok(img) => tracker.set_small(k, stab::small_of(&stab::frame_of(img.as_ref(), None))),
                Err(EvalError::Cancelled) => return Ok(partial(done, notes, &tracker)),
                Err(e) => return Err(e),
            }
        }
    }
    progress(total, total);

    // Reference and track reference as positions among the usable images (the nearest one when the chosen one was skipped).
    let nearest = |idx: usize| (0..accepted.len()).min_by_key(|&a| accepted[a].abs_diff(idx)).unwrap_or(0);
    let ref_acc = nearest(ref_idx);
    if accepted[ref_acc] != ref_idx {
        notes.push(format!("the reference image (no. {}) was skipped; image no. {} is the reference instead", ref_idx + 1, accepted[ref_acc] + 1));
    }
    let track_ref = tracks.as_ref().and_then(|t| t.reference).and_then(|r| frames.iter().position(|f| *f == r)).and_then(|p| accepted.iter().position(|&a| a == p));
    let Some(result) = tracker.finish(ref_acc, tracks.as_ref(), track_ref, st.auto_points, &|| cancel.is_cancelled()) else {
        return Ok(partial(done, notes, &tracker));
    };

    // One entry per image of the sequence; a skipped one takes the pose of the usable image before it (or after it, at the start).
    let mut out: Vec<AnalysedFrame> = Vec::with_capacity(total);
    for (i, f) in frames.iter().enumerate() {
        let (src, skipped) = match accepted.iter().position(|&a| a == i) {
            Some(p) => (p, false),
            None => (accepted.iter().rposition(|&a| a < i).unwrap_or(0), true),
        };
        let fr = &result.frames[src];
        out.push(AnalysedFrame { image: *f, pose: pose_of(&fr.sim), confidence: if skipped { 0.0 } else { fr.confidence }, registered: !skipped && fr.registered, skipped });
    }
    notes.extend(result.notes.iter().cloned());
    let mut a = StabilizeAnalysis::new(inputs);
    a.complete = true;
    a.aspect = aspect;
    a.anchor = accepted.get(tracker.anchor_index()).copied().unwrap_or(0);
    a.frames = out;
    let skipped = a.skipped();
    if notes.len() > MAX_ANALYSIS_NOTES {
        notes.truncate(MAX_ANALYSIS_NOTES - 1);
        notes.push(format!("{skipped} images were skipped in all"));
    }
    a.notes = notes;
    a.seal();
    Ok(a)
}
