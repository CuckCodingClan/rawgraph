//! Picture frames along the graph (port of the egui `frames.rs`, pure): the size of the image entering a
//! node through all upstream Crop / Rotate nodes, and how a node's own frame lies on the picture the viewer
//! shows when Crop / Rotate nodes sit between the node and the viewed (pinned) node. Handles, the brush and
//! the white-balance picker map pointer positions through [`NodeFrame`].
//!
//! Only Crop / Rotate (Transform) nodes can be mapped; any other geometry node (Lens (manual), Stabilize)
//! between the node and the viewed picture gives no frame, and the tools stay off (the white-balance
//! picker then replays the geometry instead, see [`replay_bypass`]). A viewed group is resolved to the
//! node behind its output first ([`view_leaf`]).

use rawgraph_core::{Graph, ImageId, Node, NodeId, NodeKind};
use rawgraph_fx::{transform_input_to_output, transform_output_to_input, transform_size, TransformParams};

/// The Crop / Rotate settings of a Transform node for `image`.
pub fn transform_params(node: &Node, image: ImageId) -> TransformParams {
    TransformParams {
        left: node.param("left", image),
        top: node.param("top", image),
        right: node.param("right", image),
        bottom: node.param("bottom", image),
        angle_deg: node.param("angle", image),
        quarter_turns: node.choice("rotate", image) as u8,
        flip_h: node.toggle("flip_h", image),
        flip_v: node.toggle("flip_v", image),
    }
}

/// The node feeding the first connected image input of `id`.
pub fn image_parent(graph: &Graph, id: NodeId) -> Option<NodeId> {
    let node = graph.node(id)?;
    (0..node.builtin_input_len()).find_map(|port| graph.input_edge(id, port).map(|(up, _)| up))
}

/// Nodes upstream of `id` along the image input, nearest first (never loops).
fn ancestors(graph: &Graph, id: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut cur = image_parent(graph, id);
    while let Some(n) = cur {
        if out.contains(&n) || n == id {
            break;
        }
        out.push(n);
        cur = image_parent(graph, n);
    }
    out
}

/// Nodes that change the picture geometry.
pub fn is_geometry(kind: NodeKind) -> bool {
    matches!(kind, NodeKind::Transform | NodeKind::LensManual | NodeKind::Stabilize | NodeKind::Displace)
}

/// Crop / Rotate nodes upstream of `id`, source first.
pub fn transforms_upstream(graph: &Graph, id: NodeId) -> Vec<NodeId> {
    let mut v: Vec<NodeId> = ancestors(graph, id).into_iter().filter(|n| graph.node(*n).is_some_and(|n| n.kind == NodeKind::Transform)).collect();
    v.reverse();
    v
}

/// Size of the image after one Crop / Rotate node (other nodes keep the size).
pub fn size_after(graph: &Graph, node: NodeId, image: ImageId, size: (u32, u32)) -> (u32, u32) {
    match graph.node(node) {
        Some(n) if n.kind == NodeKind::Transform => transform_size(size.0, size.1, &transform_params(n, image)),
        _ => size,
    }
}

/// Size of the image entering `node` when the source image has `source` pixels.
pub fn size_into(graph: &Graph, node: NodeId, image: ImageId, source: (u32, u32)) -> (u32, u32) {
    transforms_upstream(graph, node).into_iter().fold(source, |s, t| size_after(graph, t, image, s))
}

/// Maps a point of the viewed picture (normalised) back into the frame of a node and back.
#[derive(Clone, Debug, PartialEq)]
pub struct Mapper {
    /// Parameters and input size of every Crop / Rotate between the node and the viewed picture, node side first.
    stages: Vec<(TransformParams, (u32, u32))>,
    /// Size of the node's frame.
    pub consumer_size: (u32, u32),
}

impl Mapper {
    pub fn from_stages(consumer_size: (u32, u32), params: &[TransformParams]) -> Self {
        let mut cur = consumer_size;
        let mut stages = Vec::with_capacity(params.len());
        for p in params {
            stages.push((*p, cur));
            cur = transform_size(cur.0, cur.1, p);
        }
        Self { stages, consumer_size }
    }

    /// `source`: pixel size of the decoded source picture.
    pub fn new(graph: &Graph, consumer: NodeId, chain: &[NodeId], image: ImageId, source: (u32, u32)) -> Self {
        let params: Vec<TransformParams> = chain.iter().filter_map(|id| graph.node(*id)).map(|n| transform_params(n, image)).collect();
        Self::from_stages(size_into(graph, consumer, image, source), &params)
    }

    /// Size of the viewed picture.
    #[cfg(test)]
    pub fn viewed_size(&self) -> (u32, u32) {
        self.stages.last().map_or(self.consumer_size, |(p, s)| transform_size(s.0, s.1, p))
    }

    /// Normalised point of the viewed picture -> normalised point of the node's frame.
    pub fn to_consumer(&self, p: [f32; 2]) -> [f32; 2] {
        let mut q = (p[0], p[1]);
        for (params, size) in self.stages.iter().rev() {
            q = transform_output_to_input(size.0, size.1, params, q.0, q.1);
        }
        [q.0, q.1]
    }

    /// Inverse of [`Mapper::to_consumer`] (outside 0..1 where the point is cropped away).
    pub fn to_viewed(&self, p: [f32; 2]) -> [f32; 2] {
        let mut q = (p[0], p[1]);
        for (params, size) in &self.stages {
            q = transform_input_to_output(size.0, size.1, params, q.0, q.1);
        }
        [q.0, q.1]
    }
}

/// Crop / Rotate nodes between `node` and `viewed`, `node` side first, when the picture of `viewed` shows
/// what leaves `node` through nothing but Crop / Rotate nodes. `None`: `node` is not upstream of (or equal
/// to) `viewed` along the image inputs, or another geometry node lies in between.
pub fn handle_chain(graph: &Graph, node: NodeId, viewed: NodeId) -> Option<Vec<NodeId>> {
    if node == viewed {
        return Some(Vec::new());
    }
    let mut down = vec![viewed];
    down.extend(ancestors(graph, viewed));
    let at = down.iter().position(|n| *n == node)?;
    let geometry: Vec<NodeId> = down[..at].iter().copied().filter(|n| graph.node(*n).is_some_and(|n| is_geometry(n.kind))).collect();
    if geometry.iter().any(|n| graph.node(*n).is_none_or(|n| n.kind != NodeKind::Transform)) {
        return None;
    }
    let mut chain = geometry;
    chain.reverse();
    Some(chain)
}

/// The real node (and port) the viewer renders when it views `node`: a group shows the inner node behind
/// its first output port (as the evaluator does), every other node itself. Group nodes have no wires of
/// their own, so chains must start from this node, never from the group.
pub fn view_leaf(graph: &Graph, node: NodeId) -> (NodeId, usize) {
    graph.view_target(node).unwrap_or((node, 0))
}

/// The nodes to bypass so that rendering `viewed` shows the INPUT of `node` through the same geometry as
/// the picture on screen: `node` and every non-geometry node between it and `viewed` (`viewed` side
/// first). Works through Lens Correction and Stabilize, which [`handle_chain`] cannot invert. `None`:
/// `node` is not upstream of (or equal to) `viewed` along the image inputs. The walk follows the first
/// connected image input, the same input a bypassed node passes through.
pub fn replay_bypass(graph: &Graph, node: NodeId, viewed: NodeId) -> Option<Vec<NodeId>> {
    let mut down = vec![viewed];
    down.extend(ancestors(graph, viewed));
    let at = down.iter().position(|n| *n == node)?;
    Some(down[..=at].iter().copied().filter(|n| graph.node(*n).is_some_and(|n| !is_geometry(n.kind))).collect())
}

/// The node whose frame `node` is drawn in and the Crop / Rotate chain from it to `viewed`. A node on the
/// viewed picture's image path is its own anchor; a node off that path (a Draw or Generator feeding a control
/// input) takes the frame of the first consumer that lies on it.
pub fn frame_chain(graph: &Graph, node: NodeId, viewed: NodeId) -> Option<(NodeId, Vec<NodeId>)> {
    if let Some(chain) = handle_chain(graph, node, viewed) {
        return Some((node, chain));
    }
    graph
        .edges()
        .iter()
        .filter(|e| e.from == node && graph.node(e.to).is_some_and(|n| n.is_control_input(e.to_port) || (n.kind == NodeKind::Displace && e.to_port == 1)))
        .find_map(|e| handle_chain(graph, e.to, viewed).map(|chain| (e.to, chain)))
}

/// How a node's frame lies on the viewed picture.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeFrame {
    /// Pixel size of the node's frame.
    pub size: [f32; 2],
    /// `None`: the viewed picture is the node's frame.
    mapper: Option<Mapper>,
}

impl NodeFrame {
    /// The viewed picture itself (`size` pixels, nothing mapped).
    pub fn unmapped(size: [f32; 2]) -> Self {
        Self { size, mapper: None }
    }

    /// Normalised frame point -> normalised point of the viewed picture.
    pub fn to_viewed(&self, p: [f32; 2]) -> [f32; 2] {
        self.mapper.as_ref().map_or(p, |m| m.to_viewed(p))
    }

    /// Normalised point of the viewed picture -> normalised frame point.
    pub fn to_frame(&self, p: [f32; 2]) -> [f32; 2] {
        self.mapper.as_ref().map_or(p, |m| m.to_consumer(p))
    }

    #[cfg(test)]
    pub fn mapped(&self) -> bool {
        self.mapper.is_some()
    }
}

/// The frame of `node` while the viewer shows `viewed` for `image` at `shown` pixels. `source` gives the
/// decoded source size of a node (only asked when Crop / Rotate nodes lie in between).
pub fn node_frame(graph: &Graph, node: NodeId, viewed: NodeId, image: ImageId, shown: [f32; 2], source: impl FnOnce(NodeId) -> Option<(u32, u32)>) -> Option<NodeFrame> {
    if !shown.iter().all(|v| v.is_finite() && *v > 0.0) {
        return None;
    }
    let (anchor, chain) = frame_chain(graph, node, viewed)?;
    if chain.is_empty() {
        return Some(NodeFrame { size: shown, mapper: None });
    }
    let n = graph.node(anchor)?;
    let generated = matches!(n.kind, NodeKind::Generator | NodeKind::Draw) && graph.input_edge(anchor, 0).is_none();
    let src = if generated {
        let own = ImageId(u64::MAX - anchor.0);
        (n.param("width", own).round().max(1.0) as u32, n.param("height", own).round().max(1.0) as u32)
    } else {
        source(anchor)?
    };
    let mapper = Mapper::new(graph, anchor, &chain, image, src);
    let (w, h) = mapper.consumer_size;
    if w == 0 || h == 0 {
        return None;
    }
    Some(NodeFrame { size: [w as f32, h as f32], mapper: Some(mapper) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_core::ImageBuf;

    const IMG: ImageId = ImageId(1);

    /// source -> [before] -> exposure (draw as a control) -> [after] -> output; returns (graph, draw, exposure, after nodes, last).
    fn chain(after: &[NodeKind]) -> (Graph, NodeId, NodeId, Vec<NodeId>, NodeId) {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exposure = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        g.connect(src, exposure, 0).unwrap();
        let draw = g.add_node(NodeKind::Draw, [0.0, 0.0]);
        g.connect(src, draw, 0).unwrap();
        let port = g.expose_parameter(exposure, "ev", rawgraph_core::PortType::Images).unwrap();
        g.connect(draw, exposure, port).unwrap();
        let mut prev = exposure;
        let mut post = Vec::new();
        for k in after {
            let n = g.add_node(*k, [0.0, 0.0]);
            g.connect(prev, n, 0).unwrap();
            prev = n;
            post.push(n);
        }
        (g, draw, exposure, post, prev)
    }

    #[test]
    fn only_crop_and_rotate_between_are_mapped_node_side_first() {
        let (g, draw, exposure, post, last) = chain(&[NodeKind::Transform, NodeKind::Contrast, NodeKind::Transform]);
        assert_eq!(handle_chain(&g, exposure, last), Some(vec![post[0], post[2]]));
        assert_eq!(handle_chain(&g, exposure, post[1]), Some(vec![post[0]]), "viewing between the crops maps through one");
        assert_eq!(handle_chain(&g, exposure, exposure), Some(Vec::new()));
        // The Draw feeds a control input: it takes its consumer's frame.
        assert_eq!(frame_chain(&g, draw, last), Some((exposure, vec![post[0], post[2]])));
        assert_eq!(frame_chain(&g, draw, draw), Some((draw, Vec::new())));
    }

    #[test]
    fn a_lens_between_or_an_unrelated_view_gives_no_frame() {
        let (g, _, exposure, post, last) = chain(&[NodeKind::Transform, NodeKind::LensManual]);
        assert_eq!(handle_chain(&g, exposure, last), None);
        assert_eq!(handle_chain(&g, post[0], exposure), None, "a node downstream of the view");
        let f = node_frame(&g, exposure, last, IMG, [100.0, 50.0], |_| Some((400, 200)));
        assert!(f.is_none());
    }

    #[test]
    fn a_replay_bypasses_the_colour_nodes_and_keeps_every_geometry_node() {
        let (g, _, exposure, post, last) = chain(&[NodeKind::Transform, NodeKind::Contrast, NodeKind::LensManual, NodeKind::Exposure]);
        assert_eq!(handle_chain(&g, exposure, last), None, "the lens cannot be inverted");
        // Viewed side first: the last Exposure, the Contrast, the node itself; Crop and Lens stay.
        assert_eq!(replay_bypass(&g, exposure, last), Some(vec![post[3], post[1], exposure]));
        assert_eq!(replay_bypass(&g, exposure, post[2]), Some(vec![post[1], exposure]), "viewing the lens itself");
        assert_eq!(replay_bypass(&g, exposure, exposure), Some(vec![exposure]));
        assert_eq!(replay_bypass(&g, post[0], exposure), None, "a node downstream of the view");
    }

    #[test]
    fn a_viewed_group_resolves_to_the_node_behind_its_output() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let con = g.add_node(NodeKind::Contrast, [0.0, 0.0]);
        g.connect(src, exp, 0).unwrap();
        g.connect(exp, con, 0).unwrap();
        let grp = g.group_nodes(&[exp, con], "Pair").unwrap();
        assert_eq!(view_leaf(&g, grp), (con, 0));
        assert_eq!(view_leaf(&g, exp), (exp, 0), "an ordinary node is its own leaf");
        // The group itself has no wires: nothing is upstream of it.
        assert_eq!(handle_chain(&g, exp, grp), None);
        assert_eq!(handle_chain(&g, exp, view_leaf(&g, grp).0), Some(Vec::new()));
        assert!(node_frame(&g, exp, view_leaf(&g, grp).0, IMG, [100.0, 50.0], |_| None).is_some());
    }

    #[test]
    fn the_node_frame_maps_through_a_crop_and_back() {
        let (mut g, _, exposure, post, last) = chain(&[NodeKind::Transform]);
        {
            let n = g.node_mut(post[0]).unwrap();
            n.set_param("left", IMG, 0.5);
            n.set_param("right", IMG, 1.0);
        }
        let f = node_frame(&g, exposure, last, IMG, [200.0, 200.0], |_| Some((400, 200))).unwrap();
        assert!(f.mapped());
        assert_eq!(f.size, [400.0, 200.0], "the frame is the uncropped picture entering the crop");
        let v = f.to_viewed([0.75, 0.5]);
        assert!((v[0] - 0.5).abs() < 1e-3 && (v[1] - 0.5).abs() < 1e-3, "{v:?}");
        let back = f.to_frame(v);
        assert!((back[0] - 0.75).abs() < 1e-3 && (back[1] - 0.5).abs() < 1e-3, "{back:?}");
        // Without a chain the viewed picture is the frame.
        let own = node_frame(&g, exposure, exposure, IMG, [120.0, 80.0], |_| None).unwrap();
        assert!(!own.mapped());
        assert_eq!((own.size, own.to_frame([0.3, 0.4])), ([120.0, 80.0], [0.3, 0.4]));
        assert!(node_frame(&g, exposure, exposure, IMG, [0.0, 80.0], |_| None).is_none(), "no picture yet");
    }

    #[test]
    fn sizes_run_through_all_upstream_crop_nodes() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let a = g.add_node(NodeKind::Transform, [0.0, 0.0]);
        let mid = g.add_node(NodeKind::Contrast, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Transform, [0.0, 0.0]);
        let end = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        g.connect(src, a, 0).unwrap();
        g.connect(a, mid, 0).unwrap();
        g.connect(mid, b, 0).unwrap();
        g.connect(b, end, 0).unwrap();
        g.node_mut(a).unwrap().set_param("left", IMG, 0.1);
        g.node_mut(a).unwrap().set_param("right", IMG, 0.9);
        g.node_mut(b).unwrap().set_param("rotate", IMG, 1.0);
        let first = transform_size(5632, 3755, &transform_params(g.node(a).unwrap(), IMG));
        let second = transform_size(first.0, first.1, &transform_params(g.node(b).unwrap(), IMG));
        assert_eq!(size_into(&g, end, IMG, (5632, 3755)), second);
        assert_eq!(second.0, first.1, "the quarter turn swaps the sides");
        assert_eq!(size_into(&g, a, IMG, (5632, 3755)), (5632, 3755));
        assert_eq!(size_after(&g, mid, IMG, (10, 20)), (10, 20), "other nodes keep the size");
    }

    fn marker_image(w: u32, h: u32, cx: u32, cy: u32) -> ImageBuf {
        let mut img = ImageBuf::new(w, h);
        for y in cy.saturating_sub(2)..=(cy + 2).min(h - 1) {
            for x in cx.saturating_sub(2)..=(cx + 2).min(w - 1) {
                let i = ((y * w + x) * 4) as usize;
                img.data_mut()[i..i + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
            }
        }
        img
    }

    fn centroid(img: &ImageBuf) -> [f32; 2] {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let (mut sx, mut sy, mut sum) = (0.0f64, 0.0f64, 0.0f64);
        for y in 0..h {
            for x in 0..w {
                let v = f64::from(img.data()[(y * w + x) * 4]);
                if v > 0.05 {
                    sx += v * (x as f64 + 0.5);
                    sy += v * (y as f64 + 0.5);
                    sum += v;
                }
            }
        }
        assert!(sum > 0.0, "the marker was lost");
        [(sx / sum / w as f64) as f32, (sy / sum / h as f64) as f32]
    }

    /// A point picked on the viewed picture at the marker lands on the marker in the node's frame, and back.
    fn marker_lands(consumer: (u32, u32), marker: (u32, u32), stages: &[TransformParams]) {
        let mut viewed = marker_image(consumer.0, consumer.1, marker.0, marker.1);
        let truth = [(marker.0 as f32 + 0.5) / consumer.0 as f32, (marker.1 as f32 + 0.5) / consumer.1 as f32];
        for p in stages {
            viewed = rawgraph_fx::transform(&viewed, p);
        }
        let mapper = Mapper::from_stages(consumer, stages);
        assert_eq!(mapper.viewed_size(), (viewed.width(), viewed.height()));
        let seen = centroid(&viewed);
        let back = mapper.to_consumer(seen);
        let (tx, ty) = (1.5 / consumer.0 as f32, 1.5 / consumer.1 as f32);
        assert!((back[0] - truth[0]).abs() < tx && (back[1] - truth[1]).abs() < ty, "marker {truth:?} came back as {back:?} ({stages:?})");
        let again = mapper.to_viewed(back);
        assert!((again[0] - seen[0]).abs() < 1e-3 && (again[1] - seen[1]).abs() < 1e-3, "round trip {again:?} vs {seen:?}");
    }

    #[test]
    fn points_map_through_crops_turns_flips_and_fine_rotation() {
        let crop = TransformParams { left: 0.25, top: 0.2, right: 0.9, bottom: 0.8, ..TransformParams::default() };
        marker_lands((240, 160), (150, 70), &[crop]);
        for quarter in 1..=3u8 {
            marker_lands((240, 160), (60, 40), &[TransformParams { quarter_turns: quarter, ..TransformParams::default() }]);
        }
        marker_lands((240, 160), (60, 40), &[TransformParams { quarter_turns: 1, flip_h: true, ..TransformParams::default() }]);
        marker_lands((240, 160), (120, 80), &[TransformParams { angle_deg: 7.0, ..TransformParams::default() }]);
        let turn = TransformParams { quarter_turns: 1, ..TransformParams::default() };
        let fine = TransformParams { angle_deg: 5.0, ..TransformParams::default() };
        marker_lands((300, 200), (120, 90), &[crop, turn, fine]);
    }
}
