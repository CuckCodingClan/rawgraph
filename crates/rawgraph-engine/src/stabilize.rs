//! Stabilize node: analysis of the whole incoming sequence (cached per node), then a warp per image.

use super::*;
use fx::stabilize as stab;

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

/// What a finished analysis and plan are keyed by: (frames and registration, plus tracks and reference, plus path settings).
pub(crate) struct Keys {
    push: u64,
    fin: u64,
    plan: u64,
}

pub(crate) struct StabPlan {
    frames: Vec<ImageId>,
    corr: Vec<stab::Sim>,
    crop: stab::Crop,
    edge: stab::Edge,
}

pub(crate) struct StabCache {
    push_key: u64,
    tracker: Arc<stab::Tracker>,
    fin_key: u64,
    analysis: Arc<stab::Analysis>,
    plan_key: u64,
    plan: Arc<StabPlan>,
}

fn tracks_of(node: &rawgraph_core::Node, image: ImageId) -> Option<&rawgraph_core::TrackSet> {
    match node.data(image) {
        Some(NodeData::Tracking(t)) => Some(t),
        _ => None,
    }
}

/// The three cache keys of a Stabilize node for its current frame list.
pub(crate) fn keys(graph: &Graph, node: &rawgraph_core::Node, frames: &[ImageId], env: &Env, visiting: &mut Vec<NodeId>) -> Result<Keys, EvalError> {
    let Some(&first) = frames.first() else { return Ok(Keys { push: 0, fin: 0, plan: 0 }) };
    let st = settings(node, first);
    let mut h = DefaultHasher::new();
    (st.rotation, st.scale, st.use_angles).hash(&mut h);
    for v in [st.roi.x0, st.roi.y0, st.roi.x1, st.roi.y1] {
        v.to_bits().hash(&mut h);
    }
    frames.hash(&mut h);
    for &m in frames {
        let (up, port) = env.input_edge(graph, node.id, 0, m).ok_or(EvalError::MissingInput { node: node.id, port: 0 })?;
        port.hash(&mut h);
        node_fingerprint(graph, up, m, env, &mut FingerprintMemo::new(), visiting)?.hash(&mut h);
        if st.use_angles {
            env.provider.capture(m).and_then(|c| c.roll_deg).map(f32::to_bits).hash(&mut h);
        }
    }
    let push = h.finish();
    let mut h = DefaultHasher::new();
    push.hash(&mut h);
    let ref_idx = st.reference(frames.len());
    ref_idx.hash(&mut h);
    st.auto_points.hash(&mut h);
    hash_node_data(node.data(frames[ref_idx]), &mut h);
    let fin = h.finish();
    let mut h = DefaultHasher::new();
    fin.hash(&mut h);
    (st.mode, st.width, st.filter == stab::SmoothFilter::SavitzkyGolay, st.crop).hash(&mut h);
    Ok(Keys { push, fin, plan: h.finish() })
}

impl Keys {
    pub(crate) fn hash_all(&self, h: &mut DefaultHasher) {
        self.push.hash(h);
        self.fin.hash(h);
        self.plan.hash(h);
    }
}

impl Evaluator {
    /// The per-frame result of the last analysis of `node` (points, lines, confidence), if it is cached.
    pub fn stabilize_analysis(&self, node: NodeId) -> Option<Arc<stab::Analysis>> {
        self.stab.get(&node).map(|c| Arc::clone(&c.analysis))
    }

    #[allow(clippy::too_many_arguments)]
    fn stabilize_plan(
        &mut self,
        graph: &Graph,
        node: &rawgraph_core::Node,
        image: ImageId,
        frames: &[ImageId],
        keys: &Keys,
        env: &Env,
        cancel: &CancelToken,
        visiting: &mut Vec<NodeId>,
    ) -> Result<Arc<StabPlan>, EvalError> {
        if let Some(c) = self.stab.get(&node.id) {
            if c.push_key == keys.push && c.fin_key == keys.fin && c.plan_key == keys.plan {
                return Ok(Arc::clone(&c.plan));
            }
        }
        let st = settings(node, frames[0]);
        let ref_idx = st.reference(frames.len());
        let mut notes: Vec<String> = Vec::new();
        let tracker = match self.stab.get(&node.id) {
            Some(c) if c.push_key == keys.push => Arc::clone(&c.tracker),
            _ => {
                let mut tr = stab::Tracker::new(st.reg_options());
                for &member in frames {
                    if cancel.is_cancelled() {
                        return Err(EvalError::Cancelled);
                    }
                    let (up, port) = env.input_edge(graph, node.id, 0, member).ok_or(EvalError::MissingInput { node: node.id, port: 0 })?;
                    let mut memo = FingerprintMemo::new();
                    let (_, value) = self.eval_node(graph, up, member, env, cancel, visiting, &mut memo)?;
                    self.release(&[up], member);
                    let Value::Images(img) = output_value(graph, up, port, value);
                    let roll = if st.use_angles { env.provider.capture(member).and_then(|c| c.roll_deg) } else { None };
                    tr.push(&img, roll).map_err(|message| EvalError::Failed { node: node.id, message })?;
                }
                Arc::new(tr)
            }
        };
        let analysis = match self.stab.get(&node.id) {
            Some(c) if c.push_key == keys.push && c.fin_key == keys.fin => Arc::clone(&c.analysis),
            _ => {
                let tracks = tracks_of(node, frames[ref_idx]);
                let track_ref = tracks.and_then(|t| t.reference).and_then(|r| frames.iter().position(|f| *f == r));
                let a = tracker.finish(ref_idx, tracks, track_ref, st.auto_points);
                notes.extend(a.notes.iter().cloned());
                Arc::new(a)
            }
        };
        let poses = analysis.poses();
        let mode = if st.mode == 1 { stab::PathMode::Smoothed { width: st.width, filter: st.filter } } else { stab::PathMode::Fixed };
        let corr = stab::corrections(&poses, mode);
        let (crop, edge) = match st.crop {
            0 => (stab::unified_crop(&corr, analysis.aspect), stab::Edge::Transparent),
            1 => (stab::Crop::FULL, stab::Edge::Mirror),
            _ => (stab::Crop::FULL, stab::Edge::Transparent),
        };
        if st.crop == 0 && crop.k < 0.999 {
            notes.push(format!("the uniform crop keeps {:.0} % of the image width", crop.k * 100.0));
        }
        for note in notes {
            self.push_note(node.id, image, note);
        }
        let plan = Arc::new(StabPlan { frames: frames.to_vec(), corr, crop, edge });
        self.stab.insert(
            node.id,
            StabCache { push_key: keys.push, tracker, fin_key: keys.fin, analysis, plan_key: keys.plan, plan: Arc::clone(&plan) },
        );
        Ok(plan)
    }

    /// Stabilize: the image is moved by the correction its position in the sequence asks for.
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
        let idx = frames.iter().position(|f| *f == image).ok_or(EvalError::NotInCollection { node: node.id })?;
        let k = keys(graph, node, &frames, env, visiting)?;
        let plan = self.stabilize_plan(graph, node, image, &frames, &k, env, cancel, visiting)?;
        if cancel.is_cancelled() {
            return Err(EvalError::Cancelled);
        }
        let (up, port) = env.input_edge(graph, node.id, 0, image).ok_or(EvalError::MissingInput { node: node.id, port: 0 })?;
        let (_, value) = self.eval_node(graph, up, image, env, cancel, visiting, memo)?;
        self.release(&[up], image);
        let Value::Images(src) = output_value(graph, up, port, value);
        let corr = plan.corr.get(idx).copied().unwrap_or(stab::Sim::IDENTITY);
        let identity = corr.tx.abs() < 1e-9 && corr.ty.abs() < 1e-9 && corr.rot.abs() < 1e-9 && (corr.scale - 1.0).abs() < 1e-9;
        let out = if identity && plan.crop == stab::Crop::FULL {
            src
        } else {
            Arc::new(stab::warp(&src, &corr, &plan.crop, plan.edge, stab::Interp::Bicubic))
        };
        let _ = &plan.frames;
        let value = Value::Images(out);
        self.misses += 1;
        self.cache.insert(key, Entry { fingerprint, value: value.clone() });
        Ok((fingerprint, value))
    }
}
