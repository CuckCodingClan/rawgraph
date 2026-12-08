//! Timelapse nodes: the data of a Timelapse node, the sequence order, and keyframe interpolation of
//! the parameters of every node behind it.
//!
//! # Where interpolation sits
//!
//! `Node::param` only knows its own node, but interpolation needs the sequence (capture order of the
//! Timelapse Source's images) and the keyframes of the Timelapse node upstream. So the graph resolves
//! it: [`Graph::resolved_node`] hands the evaluator a node whose per-image values already contain the
//! interpolated numbers for that image; every `node.param(name, image)` call of the engine, the
//! fingerprints and the GPU tail planner then see them without being changed. A node that nothing
//! interpolates (no Timelapse upstream, mode All, no keyframe value, the image is a keyframe or has its
//! own value) comes back borrowed and unchanged, so graphs without a Timelapse node behave exactly as before.
//!
//! Rules for a node behind a Timelapse node, in Individual mode, for an image that is in the sequence:
//! * The image is a keyframe, or has its own value for the parameter: that value (nothing changes).
//! * Otherwise, if at least one keyframe has its own value for the parameter, the value is interpolated
//!   over all keyframes in sequence order, each taking its effective value (own value, else the All value).
//!   Before the first and after the last keyframe the value is held.
//! * Continuous parameters use the Timelapse node's interpolation and smoothing on a scale from the
//!   parameter spec (EV stays EV, kelvin goes through mired, logarithmic sliders through log, else
//!   linear); Choice and Toggle parameters hold the value of the previous keyframe.
//! * Structured data (curves, masks, ...) is not interpolated.
//! * A bypassed Timelapse node does not interpolate (its nodes keep their plain values); a bypassed node
//!   between the Timelapse node and the node in question does not stop it.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::OnceLock;

use rawgraph_timelapse::{sample, series, Interp, Scale};
use serde::{Deserialize, Serialize};

use super::{Catalog, Ctx, Graph, ImageId, Issue, Mode, Node, NodeData, NodeId, NodeKind, ParamKind};

/// Most keyframes a Timelapse node keeps.
pub const MAX_TIMELAPSE_KEYFRAMES: usize = 10_000;
/// Most stored offsets per list (Holy Grail, Deflicker).
pub const MAX_TIMELAPSE_OFFSETS: usize = 200_000;
/// Largest stored exposure offset in EV (either sign).
pub const TIMELAPSE_OFFSET_LIMIT_EV: f32 = 12.0;
/// Widest deflicker Gaussian (sigma, in frames).
pub const MAX_DEFLICKER_WIDTH: f32 = 500.0;

/// Settings and results of a Timelapse node (stored as node data, always for all images).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimelapseData {
    /// Keyframe images. The order here does not matter; the sequence order does.
    pub keyframes: Vec<ImageId>,
    pub interp: Interp,
    /// 0..1, see `rawgraph_timelapse::interp`.
    pub smoothing: f32,
    /// Luminance reference area `[left, top, right, bottom]`, 0..1 of the image; `None` = whole image.
    pub reference_rect: Option<[f32; 4]>,
    /// Apply the stored Holy Grail offsets.
    pub holy_grail: bool,
    /// Holy Grail tilt in EV over the sequence (pivot at the reference).
    pub hg_rotate: f32,
    /// Holy Grail compensation scale (1 = full).
    pub hg_stretch: f32,
    /// Holy Grail reference image; `None` = first of the sequence.
    pub hg_reference: Option<ImageId>,
    /// Apply the stored deflicker offsets.
    pub deflicker: bool,
    /// Deflicker Gaussian width (sigma) in frames.
    pub deflicker_width: f32,
    /// Exposure offset per image in EV from the Holy Grail analysis.
    pub holy_grail_offsets: BTreeMap<ImageId, f32>,
    /// Exposure offset per image in EV from the deflicker analysis (measured on top of the Holy Grail offsets).
    pub deflicker_offsets: BTreeMap<ImageId, f32>,
}

impl Default for TimelapseData {
    fn default() -> Self {
        TimelapseData {
            keyframes: Vec::new(),
            interp: Interp::default(),
            smoothing: 0.0,
            reference_rect: None,
            holy_grail: false,
            hg_rotate: 0.0,
            hg_stretch: 1.0,
            hg_reference: None,
            deflicker: false,
            deflicker_width: 5.0,
            holy_grail_offsets: BTreeMap::new(),
            deflicker_offsets: BTreeMap::new(),
        }
    }
}

impl TimelapseData {
    /// Exposure offset the Timelapse node applies to `image` in EV: the enabled stored offsets added.
    pub fn exposure_offset(&self, image: ImageId) -> f32 {
        let get = |on: bool, m: &BTreeMap<ImageId, f32>| if on { m.get(&image).copied().filter(|v| v.is_finite()).unwrap_or(0.0) } else { 0.0 };
        get(self.holy_grail, &self.holy_grail_offsets) + get(self.deflicker, &self.deflicker_offsets)
    }

    pub(super) fn clamp(&mut self) {
        let fix = |v: &mut f32, lo: f32, hi: f32| {
            if v.is_finite() {
                *v = v.clamp(lo, hi);
            }
        };
        fix(&mut self.smoothing, 0.0, 1.0);
        fix(&mut self.hg_rotate, -TIMELAPSE_OFFSET_LIMIT_EV, TIMELAPSE_OFFSET_LIMIT_EV);
        fix(&mut self.hg_stretch, 0.0, 4.0);
        fix(&mut self.deflicker_width, 0.0, MAX_DEFLICKER_WIDTH);
        if let Some(r) = &mut self.reference_rect {
            for v in r.iter_mut() {
                fix(v, 0.0, 1.0);
            }
        }
        for m in [&mut self.holy_grail_offsets, &mut self.deflicker_offsets] {
            for v in m.values_mut() {
                fix(v, -TIMELAPSE_OFFSET_LIMIT_EV, TIMELAPSE_OFFSET_LIMIT_EV);
            }
        }
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        if self.keyframes.len() > MAX_TIMELAPSE_KEYFRAMES {
            return Err(format!("{} keyframes exceed the limit of {MAX_TIMELAPSE_KEYFRAMES}", self.keyframes.len()));
        }
        let mut seen = std::collections::BTreeSet::new();
        if let Some(d) = self.keyframes.iter().find(|k| !seen.insert(**k)) {
            return Err(format!("keyframe {} is listed twice", d.0));
        }
        let ranged = |name: &str, v: f32, lo: f32, hi: f32| {
            if v.is_finite() && (lo..=hi).contains(&v) { Ok(()) } else { Err(format!("{name} {v} is outside {lo}..{hi}")) }
        };
        ranged("smoothing", self.smoothing, 0.0, 1.0)?;
        ranged("rotate", self.hg_rotate, -TIMELAPSE_OFFSET_LIMIT_EV, TIMELAPSE_OFFSET_LIMIT_EV)?;
        ranged("stretch", self.hg_stretch, 0.0, 4.0)?;
        ranged("deflicker width", self.deflicker_width, 0.0, MAX_DEFLICKER_WIDTH)?;
        if let Some(r) = self.reference_rect {
            for v in r {
                ranged("reference area", v, 0.0, 1.0)?;
            }
        }
        for (name, m) in [("Holy Grail", &self.holy_grail_offsets), ("deflicker", &self.deflicker_offsets)] {
            if m.len() > MAX_TIMELAPSE_OFFSETS {
                return Err(format!("{} {name} offsets exceed the limit of {MAX_TIMELAPSE_OFFSETS}", m.len()));
            }
            for v in m.values() {
                ranged(&format!("{name} offset"), *v, -TIMELAPSE_OFFSET_LIMIT_EV, TIMELAPSE_OFFSET_LIMIT_EV)?;
            }
        }
        Ok(())
    }
}

fn default_data() -> &'static TimelapseData {
    static D: OnceLock<TimelapseData> = OnceLock::new();
    D.get_or_init(TimelapseData::default)
}

/// The sequence of a Timelapse node and its keyframes as positions in that sequence.
#[derive(Debug, Default)]
pub(super) struct TimelapsePlan {
    pub order: Vec<ImageId>,
    pub pos: HashMap<ImageId, usize>,
    /// Keyframe positions, ascending, only keyframes that are in the sequence.
    pub keys: Vec<usize>,
}

/// Capture-time order used everywhere a Timelapse lists images: time, untimed last, then id.
pub(super) fn time_sorted(ctx: &Ctx, mut list: Vec<ImageId>) -> Vec<ImageId> {
    list.sort_by_cached_key(|i| {
        let t = ctx.cap(*i).and_then(|c| c.captured_unix_ms);
        (t.is_none(), t.unwrap_or(0), i.0)
    });
    list
}

impl Node {
    /// The Timelapse settings of a [`NodeKind::Timelapse`] node (defaults when none are stored).
    pub fn timelapse(&self) -> Option<&TimelapseData> {
        if self.kind != NodeKind::Timelapse {
            return None;
        }
        Some(match self.all_data() {
            Some(NodeData::Timelapse(t)) => t,
            _ => default_data(),
        })
    }

    /// A copy that carries only what evaluating `image` needs: its own values plus `extra` (values
    /// resolved for it), so copying a node with thousands of per-image entries stays cheap.
    fn resolved_copy(&self, image: ImageId, extra: BTreeMap<String, f32>) -> Node {
        let mut own = self.individual.get(&image).cloned().unwrap_or_default();
        own.extend(extra);
        Node {
            individual: BTreeMap::from([(image, own)]),
            individual_data: self.individual_data.get(&image).map(|d| BTreeMap::from([(image, d.clone())])).unwrap_or_default(),
            ..self.clone_without_individuals()
        }
    }

    fn clone_without_individuals(&self) -> Node {
        Node {
            id: self.id,
            kind: self.kind,
            mode: self.mode,
            bypassed: self.bypassed,
            all: self.all.clone(),
            individual: BTreeMap::new(),
            data: self.data.clone(),
            individual_data: BTreeMap::new(),
            exposed_inputs: self.exposed_inputs.clone(),
            exposed_outputs: self.exposed_outputs.clone(),
            pos: self.pos,
            name: self.name.clone(),
            group: self.group.clone(),
            layers: self.layers.clone(),
            next_layer: self.next_layer,
        }
    }
}

impl Graph {
    /// Timelapse settings of node `node` (`None` for any other kind).
    pub fn timelapse_data(&self, node: NodeId) -> Option<&TimelapseData> {
        self.node(node)?.timelapse()
    }

    /// Replaces the settings of a Timelapse node (always its All data; the node has no per-image
    /// settings). Rejected (`false`) for another kind or invalid data; values are clamped first.
    pub fn set_timelapse_data(&mut self, node: NodeId, mut data: TimelapseData) -> bool {
        data.clamp();
        if data.validate().is_err() {
            return false;
        }
        match self.node_mut(node) {
            Some(n) if n.kind == NodeKind::Timelapse => {
                n.data = Some(NodeData::Timelapse(data));
                true
            }
            _ => false,
        }
    }

    /// The Timelapse Source behind `node`: the first one found walking up through any input.
    pub fn timelapse_source_of(&self, node: NodeId) -> Option<NodeId> {
        let mut seen = std::collections::BTreeSet::from([node]);
        let mut queue = std::collections::VecDeque::from([node]);
        while let Some(cur) = queue.pop_front() {
            for e in self.edges.iter().filter(|e| e.to == cur) {
                if !seen.insert(e.from) {
                    continue;
                }
                match self.node(e.from) {
                    Some(n) if n.kind == NodeKind::TimelapseSource => return Some(e.from),
                    Some(_) => queue.push_back(e.from),
                    None => {}
                }
            }
        }
        None
    }

    /// The nearest Timelapse node upstream of `node` (not `node` itself), breadth first.
    fn timelapse_upstream(&self, node: NodeId) -> Option<NodeId> {
        let mut seen = std::collections::BTreeSet::from([node]);
        let mut queue = std::collections::VecDeque::from([node]);
        while let Some(cur) = queue.pop_front() {
            let mut next: Vec<NodeId> = self.edges.iter().filter(|e| e.to == cur).map(|e| e.from).collect();
            next.sort();
            for up in next {
                if !seen.insert(up) {
                    continue;
                }
                // A bypassed Timelapse node passes its images through and interpolates nothing.
                if self.node(up).is_some_and(|n| n.kind == NodeKind::Timelapse && !n.is_bypassed()) {
                    return Some(up);
                }
                queue.push_back(up);
            }
        }
        None
    }

    /// The images of a Timelapse node in sequence order (capture time). Empty for another kind.
    pub fn timelapse_sequence(&self, node: NodeId, catalog: &Catalog) -> Vec<ImageId> {
        if !self.node(node).is_some_and(|n| n.kind == NodeKind::Timelapse) {
            return Vec::new();
        }
        self.members(node, 0, catalog)
    }

    pub(super) fn timelapse_plan(&self, ctx: &Ctx, node: NodeId) -> Rc<TimelapsePlan> {
        if let Some(p) = ctx.m().timelapse.borrow().get(&node) {
            return Rc::clone(p);
        }
        let order: Vec<ImageId> = self.members_ctx(ctx, node, 0).to_vec();
        let pos: HashMap<ImageId, usize> = order.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        let mut keys: Vec<usize> = self.timelapse_data(node).map(|d| d.keyframes.iter().filter_map(|k| pos.get(k).copied()).collect()).unwrap_or_default();
        keys.sort_unstable();
        keys.dedup();
        let plan = Rc::new(TimelapsePlan { order, pos, keys });
        ctx.m().timelapse.borrow_mut().insert(node, Rc::clone(&plan));
        plan
    }

    /// The node as the evaluator must see it for `image`: borrowed unchanged, or (behind a Timelapse
    /// node, see the module docs) a copy whose per-image values carry the interpolated parameters.
    pub fn resolved_node<'g>(&'g self, id: NodeId, image: ImageId, catalog: &Catalog) -> Option<Cow<'g, Node>> {
        let n = self.node(id)?;
        // Cheap exits first: nothing to interpolate without per-image values (a keyframe needs one).
        if n.mode != Mode::Individual || n.individual.is_empty() || n.kind == NodeKind::Group || (n.kind.params().is_empty() && n.layers.is_empty()) {
            return Some(Cow::Borrowed(n));
        }
        if !self.nodes.values().any(|x| x.kind == NodeKind::Timelapse) {
            return Some(Cow::Borrowed(n));
        }
        let Some(tl) = self.timelapse_upstream(id) else { return Some(Cow::Borrowed(n)) };
        let data = self.timelapse_data(tl)?;
        let ctx = Ctx::new(catalog);
        let plan = self.timelapse_plan(&ctx, tl);
        let Some(&at) = plan.pos.get(&image) else { return Some(Cow::Borrowed(n)) };
        if plan.keys.is_empty() || plan.keys.binary_search(&at).is_ok() {
            return Some(Cow::Borrowed(n));
        }
        let own = n.individual.get(&image);
        let mut extra = BTreeMap::new();
        let key_images: Vec<ImageId> = plan.keys.iter().map(|k| plan.order[*k]).collect();
        // Smoothed curves are built once per parameter for the whole sequence (kept in the query memo).
        for spec in n.param_specs() {
            if own.is_some_and(|m| m.contains_key(spec.name)) {
                continue;
            }
            if !key_images.iter().any(|k| n.individual.get(k).is_some_and(|m| m.contains_key(spec.name))) {
                continue;
            }
            let keys: Vec<(usize, f32)> = plan.keys.iter().zip(&key_images).map(|(p, k)| (*p, n.param(spec.name, *k))).collect();
            let value = match spec.kind {
                ParamKind::Continuous => {
                    let scale = Scale::for_param(spec.unit, spec.logarithmic);
                    let v = if data.smoothing > 0.0 {
                        let cached = ctx.m().curves.borrow().get(&(id, spec.name)).cloned();
                        let curve = cached.unwrap_or_else(|| {
                            let c = Rc::new(series(&keys, plan.order.len(), data.interp, scale, data.smoothing));
                            ctx.m().curves.borrow_mut().insert((id, spec.name), Rc::clone(&c));
                            c
                        });
                        curve[at]
                    } else {
                        sample(&keys, plan.order.len(), at, data.interp, scale, 0.0)
                    };
                    if v.is_finite() { v.clamp(spec.min, spec.max) } else { spec.default }
                }
                ParamKind::Choice(_) | ParamKind::Toggle => sample(&keys, plan.order.len(), at, Interp::Hold, Scale::Linear, 0.0).round().clamp(spec.min, spec.max),
            };
            extra.insert(spec.name.to_owned(), value);
        }
        if extra.is_empty() {
            return Some(Cow::Borrowed(n));
        }
        Some(Cow::Owned(n.resolved_copy(image, extra)))
    }

    /// Problems of Timelapse nodes for [`Graph::validate`].
    pub(super) fn timelapse_issues(&self, node: &Node) -> Vec<Issue> {
        let mut out = Vec::new();
        if node.kind == NodeKind::Timelapse && self.input_of(node.id, 0).is_some() && self.timelapse_source_of(node.id).is_none() {
            out.push(Issue {
                node: node.id,
                message: "Timelapse: the input must come from a Timelapse Source (a plain Source has no capture order)".to_owned(),
                per_item: false,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QueryMemo;

    const A: ImageId = ImageId(1);

    #[test]
    fn data_round_trips_and_old_json_still_loads() {
        let mut g = Graph::new();
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        let mut d = TimelapseData { keyframes: vec![ImageId(3), ImageId(9)], smoothing: 0.5, holy_grail: true, ..Default::default() };
        d.holy_grail_offsets.insert(ImageId(3), -0.5);
        d.reference_rect = Some([0.1, 0.2, 0.8, 0.9]);
        assert!(g.set_timelapse_data(tl, d.clone()));
        let back = Graph::from_json(&g.to_json()).unwrap();
        assert_eq!(back.timelapse_data(tl), Some(&d));
        // A node saved with only some fields (an older or hand-written file) fills in the defaults.
        let partial: TimelapseData = serde_json::from_str("{\"smoothing\": 0.25}").unwrap();
        assert_eq!((partial.smoothing, partial.hg_stretch, partial.deflicker_width), (0.25, 1.0, 5.0));
        // Graphs without any Timelapse node are byte-identical in kind names.
        assert_eq!(serde_json::to_string(&NodeKind::Timelapse).unwrap(), "\"Timelapse\"");
        assert_eq!(serde_json::to_string(&NodeKind::TimelapseSource).unwrap(), "\"TimelapseSource\"");
    }

    #[test]
    fn data_is_clamped_validated_and_kind_checked() {
        let mut g = Graph::new();
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        let src = g.add_node(NodeKind::Source, [0.0; 2]);
        let tsrc = g.add_node(NodeKind::TimelapseSource, [0.0; 2]);
        assert_eq!(g.timelapse_data(tl), Some(&TimelapseData::default()));
        let wild = TimelapseData { smoothing: 7.0, hg_stretch: 99.0, deflicker_width: -3.0, ..Default::default() };
        assert!(g.set_timelapse_data(tl, wild));
        let d = g.timelapse_data(tl).unwrap();
        assert_eq!((d.smoothing, d.hg_stretch, d.deflicker_width), (1.0, 4.0, 0.0));
        assert!(!g.set_timelapse_data(tl, TimelapseData { smoothing: f32::NAN, ..Default::default() }));
        assert!(!g.set_timelapse_data(tl, TimelapseData { keyframes: vec![A, A], ..Default::default() }));
        assert!(!g.set_timelapse_data(tl, TimelapseData { reference_rect: Some([0.0, 0.0, f32::INFINITY, 1.0]), ..Default::default() }));
        assert!(!g.set_timelapse_data(src, TimelapseData::default()));
        assert!(!g.node_mut(src).unwrap().set_data(A, Some(NodeData::Timelapse(TimelapseData::default()))));
        assert!(g.node_mut(tsrc).unwrap().set_data(A, Some(NodeData::Folder("C:/x".into()))));
        assert!(!g.node_mut(tl).unwrap().set_data(A, Some(NodeData::Folder("C:/x".into()))));
        assert_eq!(g.timelapse_data(src), None);
    }

    #[test]
    fn exposure_offset_adds_the_enabled_lists() {
        let mut d = TimelapseData::default();
        d.holy_grail_offsets.insert(A, -1.0);
        d.deflicker_offsets.insert(A, 0.25);
        assert_eq!(d.exposure_offset(A), 0.0);
        d.holy_grail = true;
        assert_eq!(d.exposure_offset(A), -1.0);
        d.deflicker = true;
        assert_eq!(d.exposure_offset(A), -0.75);
        assert_eq!(d.exposure_offset(ImageId(2)), 0.0);
    }

    #[test]
    fn members_come_in_capture_order() {
        let caps = |i: ImageId| Some(crate::CaptureInfo { captured_unix_ms: [Some(300), Some(100), None, Some(200)][(i.0 - 1) as usize], ..Default::default() });
        let images = [ImageId(1), ImageId(2), ImageId(3), ImageId(4)];
        let catalog = Catalog { images: &images, capture: &caps, memo: None };
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::TimelapseSource, [0.0; 2]);
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        g.connect(src, tl, 0).unwrap();
        let want = vec![ImageId(2), ImageId(4), ImageId(1), ImageId(3)];
        assert_eq!(g.members(src, 0, &catalog), want);
        assert_eq!(g.timelapse_sequence(tl, &catalog), want);
        assert!(g.timelapse_sequence(src, &catalog).is_empty());
        // A plain Source keeps catalog order.
        let plain = g.add_node(NodeKind::Source, [0.0; 2]);
        assert_eq!(g.members(plain, 0, &catalog), images.to_vec());
        assert!(g.contains(tl, ImageId(3), &caps));
    }

    #[test]
    fn resolved_node_borrows_when_nothing_applies() {
        let caps = |_: ImageId| None;
        let images = [ImageId(1), ImageId(2), ImageId(3)];
        let catalog = Catalog { images: &images, capture: &caps, memo: None };
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::TimelapseSource, [0.0; 2]);
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        let exp = g.add_node(NodeKind::Exposure, [0.0; 2]);
        g.connect(src, tl, 0).unwrap();
        g.connect(tl, exp, 0).unwrap();
        g.node_mut(exp).unwrap().mode = Mode::Individual;
        g.node_mut(exp).unwrap().set_param("ev", ImageId(1), 1.0);
        g.node_mut(exp).unwrap().set_param("ev", ImageId(3), 3.0);
        let borrowed = |g: &Graph, id: NodeId, image: ImageId| matches!(g.resolved_node(id, image, &catalog).unwrap(), Cow::Borrowed(_));
        // No keyframes yet.
        assert!(borrowed(&g, exp, ImageId(2)));
        let mut d = g.timelapse_data(tl).unwrap().clone();
        d.keyframes = vec![ImageId(1), ImageId(3)];
        d.interp = Interp::Linear;
        g.set_timelapse_data(tl, d);
        let n = g.resolved_node(exp, ImageId(2), &catalog).unwrap();
        assert_eq!(n.param("ev", ImageId(2)), 2.0);
        assert!(!borrowed(&g, exp, ImageId(2)));
        assert!(borrowed(&g, exp, ImageId(1)), "a keyframe keeps its own value");
        assert!(borrowed(&g, tl, ImageId(2)), "the Timelapse node itself is not interpolated");
        assert!(borrowed(&g, src, ImageId(2)));
        // In All mode there is nothing per image.
        g.node_mut(exp).unwrap().mode = Mode::All;
        assert!(borrowed(&g, exp, ImageId(2)));
        // An image outside the sequence is left alone.
        g.node_mut(exp).unwrap().mode = Mode::Individual;
        assert!(borrowed(&g, exp, ImageId(77)));
        assert!(g.resolved_node(NodeId(999), A, &catalog).is_none());
    }

    #[test]
    fn choices_hold_and_unset_parameters_are_not_touched() {
        let caps = |_: ImageId| None;
        let images = [ImageId(1), ImageId(2), ImageId(3), ImageId(4)];
        let catalog = Catalog { images: &images, capture: &caps, memo: None };
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::TimelapseSource, [0.0; 2]);
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        let nr = g.add_node(NodeKind::NoiseReduction, [0.0; 2]);
        g.connect(src, tl, 0).unwrap();
        g.connect(tl, nr, 0).unwrap();
        let mut d = g.timelapse_data(tl).unwrap().clone();
        d.keyframes = vec![ImageId(1), ImageId(4)];
        g.set_timelapse_data(tl, d);
        let choice = nr_choice_param();
        g.node_mut(nr).unwrap().mode = Mode::Individual;
        g.node_mut(nr).unwrap().set_param(choice.name, ImageId(1), 0.0);
        g.node_mut(nr).unwrap().set_param(choice.name, ImageId(4), choice.max);
        let n = g.resolved_node(nr, ImageId(3), &catalog).unwrap();
        assert_eq!(n.param(choice.name, ImageId(3)), 0.0, "holds the previous keyframe");
        // Parameters nobody set on a keyframe keep the node default.
        let other = NodeKind::NoiseReduction.params().iter().find(|s| s.name != choice.name).unwrap();
        assert_eq!(n.param(other.name, ImageId(3)), other.default);
    }

    fn nr_choice_param() -> &'static crate::graph::ParamSpec {
        NodeKind::NoiseReduction.params().iter().find(|s| matches!(s.kind, ParamKind::Choice(_) | ParamKind::Toggle)).expect("noise reduction has a switch")
    }

    #[test]
    fn settings_are_stored_for_all_images_whatever_the_mode() {
        let mut g = Graph::new();
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        g.node_mut(tl).unwrap().mode = Mode::Individual;
        let d = TimelapseData { keyframes: vec![A], smoothing: 0.4, ..Default::default() };
        assert!(g.set_timelapse_data(tl, d.clone()));
        assert_eq!(g.timelapse_data(tl), Some(&d));
        // A file with an Individual Timelapse node still loads: the mode goes back to All, the data stays.
        let (loaded, notes) = Graph::from_json_with_notes(&g.to_json()).unwrap();
        assert_eq!(loaded.node(tl).unwrap().mode, Mode::All);
        assert_eq!(loaded.timelapse_data(tl), Some(&d));
        assert!(notes.iter().any(|n| n.contains("switched back to All")), "{notes:?}");
    }

    #[test]
    fn a_group_switch_leaves_the_timelapse_node_on_all_and_the_project_loads() {
        let mut g = Graph::new();
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        g.set_group_mode(tl, Mode::Individual);
        assert_eq!(g.node(tl).unwrap().mode, Mode::All);
        assert!(Graph::from_json(&g.to_json()).is_ok());
    }

    #[test]
    fn a_bypassed_timelapse_node_interpolates_nothing() {
        let caps = |_: ImageId| None;
        let images = [ImageId(1), ImageId(2), ImageId(3)];
        let catalog = Catalog { images: &images, capture: &caps, memo: None };
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::TimelapseSource, [0.0; 2]);
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        let mid = g.add_node(NodeKind::Contrast, [0.0; 2]);
        let exp = g.add_node(NodeKind::Exposure, [0.0; 2]);
        g.connect(src, tl, 0).unwrap();
        g.connect(tl, mid, 0).unwrap();
        g.connect(mid, exp, 0).unwrap();
        g.node_mut(exp).unwrap().mode = Mode::Individual;
        g.node_mut(exp).unwrap().set_param("ev", ImageId(1), 0.0);
        g.node_mut(exp).unwrap().set_param("ev", ImageId(3), 2.0);
        let mut d = g.timelapse_data(tl).unwrap().clone();
        d.keyframes = vec![ImageId(1), ImageId(3)];
        d.interp = Interp::Linear;
        g.set_timelapse_data(tl, d);
        // A node in between (even bypassed) does not stop the interpolation ...
        g.node_mut(mid).unwrap().bypassed = true;
        assert_eq!(g.resolved_node(exp, ImageId(2), &catalog).unwrap().param("ev", ImageId(2)), 1.0);
        // ... a bypassed Timelapse node does.
        g.node_mut(tl).unwrap().bypassed = true;
        assert_eq!(g.resolved_node(exp, ImageId(2), &catalog).unwrap().param("ev", ImageId(2)), 0.0);
    }

    #[test]
    fn smoothed_curves_come_from_one_series_and_stay_in_range() {
        let caps = |_: ImageId| None;
        let images: Vec<ImageId> = (1..=30).map(ImageId).collect();
        let memo = QueryMemo::default();
        let catalog = Catalog { images: &images, capture: &caps, memo: Some(&memo) };
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::TimelapseSource, [0.0; 2]);
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        let exp = g.add_node(NodeKind::Exposure, [0.0; 2]);
        g.connect(src, tl, 0).unwrap();
        g.connect(tl, exp, 0).unwrap();
        g.node_mut(exp).unwrap().mode = Mode::Individual;
        for (k, v) in [(1u64, 0.0f32), (10, 2.0), (20, 2.0), (30, 2.0)] {
            g.node_mut(exp).unwrap().set_param("ev", ImageId(k), v);
        }
        let mut d = g.timelapse_data(tl).unwrap().clone();
        d.keyframes = vec![ImageId(1), ImageId(10), ImageId(20), ImageId(30)];
        d.smoothing = 0.9;
        g.set_timelapse_data(tl, d);
        let want = series(&[(0, 0.0), (9, 2.0), (19, 2.0), (29, 2.0)], 30, Interp::Pchip, Scale::Ev, 0.9);
        for (i, w) in want.iter().enumerate() {
            let got = g.resolved_node(exp, ImageId(i as u64 + 1), &catalog).unwrap().param("ev", ImageId(i as u64 + 1));
            assert!((got - w).abs() < 1e-6 && got <= 2.0 + 1e-6, "{i}: {got} {w}");
        }
        assert_eq!(memo.curves.borrow().len(), 1, "one curve for the whole sequence");
    }

    #[test]
    fn unknown_node_kinds_say_the_project_may_be_newer() {
        let mut g = Graph::new();
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        let mut v: serde_json::Value = serde_json::from_str(&g.to_json()).unwrap();
        v["nodes"][tl.0.to_string()]["kind"] = serde_json::json!("FromTheFuture");
        let err = Graph::from_json(&v.to_string()).unwrap_err().to_string();
        assert!(err.contains("unknown variant") && err.contains("newer version of RawGraph"), "{err}");
    }

    #[test]
    fn five_thousand_frames_resolve_quickly_with_a_shared_memo() {
        let n = 5000u64;
        let caps = |i: ImageId| Some(crate::CaptureInfo { captured_unix_ms: Some(((i.0 * 7919) % n) as i64 * 1000), ..Default::default() });
        let images: Vec<ImageId> = (1..=n).map(ImageId).collect();
        let memo = QueryMemo::default();
        let catalog = Catalog { images: &images, capture: &caps, memo: Some(&memo) };
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::TimelapseSource, [0.0; 2]);
        let tl = g.add_node(NodeKind::Timelapse, [0.0; 2]);
        let exp = g.add_node(NodeKind::Exposure, [0.0; 2]);
        g.connect(src, tl, 0).unwrap();
        g.connect(tl, exp, 0).unwrap();
        g.node_mut(exp).unwrap().mode = Mode::Individual;
        let seq = g.timelapse_sequence(tl, &catalog);
        let keys: Vec<ImageId> = seq.iter().copied().step_by(250).collect();
        for (i, k) in keys.iter().enumerate() {
            g.node_mut(exp).unwrap().set_param("ev", *k, (i as f32 * 0.7).sin());
        }
        let mut d = g.timelapse_data(tl).unwrap().clone();
        d.keyframes = keys;
        d.smoothing = 0.5;
        g.set_timelapse_data(tl, d);
        let start = std::time::Instant::now();
        for image in &images {
            let v = g.resolved_node(exp, *image, &catalog).unwrap().param("ev", *image);
            assert!(v.is_finite());
        }
        let elapsed = start.elapsed();
        eprintln!("5000 frames resolved in {elapsed:?}");
        // Quadratic work (a sequence plan per frame) would take minutes here.
        assert!(elapsed.as_secs() < 20, "{elapsed:?}");
    }
}

