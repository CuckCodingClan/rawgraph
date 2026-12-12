//! Texts of the Controls column that say what a node does to the selected image, ported from the
//! egui inspector (`develop.rs`, `groups.rs`, `inspector.rs`): the White Balance "As shot" line and
//! the rendered-file note, the colour-profile line of a JPEG / PNG / TIFF, the Noise Reduction ISO
//! line, the Sharpen / Clarity / Filter notes and the result sizes of a Crop / Rotate node (through
//! every Crop / Rotate node upstream). Pure functions; `source_controls/sections.rs` shows them.

use rawgraph_core::{CaptureInfo, Graph, ImageId, Node, NodeId, NodeKind};
use rawgraph_fx::{transform_size, TransformParams};

/// Temperature assumed when a file has no as-shot white balance.
pub const ASSUMED_KELVIN: f32 = 6500.0;

/// "As shot: 5250 K, tint +8", or "As shot: unknown — using 6500 K".
pub fn as_shot_line(capture: Option<&CaptureInfo>) -> String {
    match capture.and_then(|c| c.as_shot_kelvin).filter(|k| k.is_finite() && *k > 0.0) {
        Some(k) => {
            let tint = capture.and_then(|c| c.as_shot_tint).filter(|t| t.is_finite()).unwrap_or(0.0);
            format!("As shot: {k:.0} K, tint {tint:+.0}")
        }
        None => format!("As shot: unknown \u{2014} using {ASSUMED_KELVIN:.0} K"),
    }
}

/// Note of the White Balance node for JPEG / PNG / TIFF sources.
pub const RENDERED_NOTE: &str = "Rendered file: the white balance is already baked in. The temperature here is relative to an assumed 6500 K.";

/// "Colour profile: …" of a rendered file and whether it is a warning.
pub fn profile_text(profile: &rawgraph_io::InputProfile) -> (String, bool) {
    use rawgraph_io::InputProfile;
    match profile {
        InputProfile::Untagged => ("Colour profile: untagged \u{2014} treated as sRGB".to_owned(), false),
        InputProfile::Srgb => ("Colour profile: sRGB".to_owned(), false),
        InputProfile::Matrix(name) => (format!("Colour profile: {name}"), false),
        InputProfile::UnsupportedTreatedAsSrgb(why) => (format!("Warning: the embedded colour profile cannot be used ({why}); the file is read as sRGB, so its colours may be off"), true),
    }
}

/// The line under Noise Reduction's "ISO adaptive" switch: what the strength is multiplied by for
/// the selected image.
pub fn iso_scale_line(iso: Option<f32>) -> String {
    let scale = rawgraph_core::iso_noise_scale(iso);
    match iso.filter(|v| v.is_finite() && *v > 0.0) {
        Some(v) => format!("ISO {v:.0} -> strength x {scale:.2}"),
        None => format!("ISO unknown -> x {scale:.2}"),
    }
}

pub const ISO_NOTE: &str = "The strength is scaled with the capture ISO of this image (tuned at ISO 2500).";
pub const SHARPEN_NOTE: &str = "Radius is in pixels of the full-size file; a reduced preview scales it, so the picture is judged at the same detail as the export. Zoom to 100 % to check the result.";
pub const CLARITY_NOTE: &str = "Clarity and Texture are calculated on the CPU; nodes after them still use the GPU.";
pub const HIGH_PASS_NOTE: &str = "High pass: 0.5 + input \u{2212} low pass (unclipped RGB); alpha is unchanged.";
pub const FILTER_INPUT_NOTE: &str = "Add Input can expose Radius as a full-range intensity map, or Direction (hue) for Motion blur.";

// ------------------------------------------------------------------------------ Crop / Rotate sizes

/// The parameters of a Crop / Rotate node for one image (the same mapping as the engine's).
pub fn transform_params(n: &Node, image: ImageId) -> TransformParams {
    TransformParams {
        left: n.param("left", image),
        top: n.param("top", image),
        right: n.param("right", image),
        bottom: n.param("bottom", image),
        angle_deg: n.param("angle", image),
        quarter_turns: (n.choice("rotate", image) % 4) as u8,
        flip_h: n.toggle("flip_h", image),
        flip_v: n.toggle("flip_v", image),
    }
}

/// The node feeding the first connected image input of `id`.
fn image_parent(graph: &Graph, id: NodeId) -> Option<NodeId> {
    let node = graph.node(id)?;
    (0..node.builtin_input_len()).find_map(|port| graph.input_edge(id, port).map(|(up, _)| up))
}

/// Crop / Rotate nodes upstream of `id` along the image input, source first (never loops).
pub fn transforms_upstream(graph: &Graph, id: NodeId) -> Vec<NodeId> {
    let mut chain = Vec::new();
    let mut cur = image_parent(graph, id);
    while let Some(n) = cur {
        if chain.contains(&n) || n == id {
            break;
        }
        chain.push(n);
        cur = image_parent(graph, n);
    }
    let mut v: Vec<NodeId> = chain.into_iter().filter(|n| graph.node(*n).is_some_and(|n| n.kind == NodeKind::Transform)).collect();
    v.reverse();
    v
}

/// Size of the picture after node `node` (only a Crop / Rotate node changes it).
pub fn size_after(graph: &Graph, node: NodeId, image: ImageId, size: (u32, u32)) -> (u32, u32) {
    match graph.node(node) {
        Some(n) if n.kind == NodeKind::Transform => transform_size(size.0, size.1, &transform_params(n, image)),
        _ => size,
    }
}

/// Size of the picture entering `node` when the source has `source` pixels.
pub fn size_into(graph: &Graph, node: NodeId, image: ImageId, source: (u32, u32)) -> (u32, u32) {
    transforms_upstream(graph, node).into_iter().fold(source, |s, t| size_after(graph, t, image, s))
}

/// What the Crop / Rotate node makes of the picture, at preview resolution and for the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ResultSizes {
    /// (result, source) at preview resolution.
    pub preview: Option<((u32, u32), (u32, u32))>,
    /// Result at full resolution.
    pub full: Option<(u32, u32)>,
}

pub fn result_sizes(graph: &Graph, node: NodeId, image: ImageId, proxy: Option<(u32, u32)>, full: Option<(u32, u32)>) -> ResultSizes {
    let through = |src: (u32, u32)| size_after(graph, node, image, size_into(graph, node, image, src));
    ResultSizes { preview: proxy.map(|p| (through(p), p)), full: full.map(through) }
}

/// The two lines under the Crop / Rotate parameters.
pub fn size_lines(sizes: &ResultSizes) -> Vec<String> {
    let preview = match sizes.preview {
        Some(((w, h), (sw, sh))) => format!("Resulting size: {w} x {h} px (preview; source {sw} x {sh} px)"),
        None => "Resulting size: shown once the image is loaded".to_owned(),
    };
    let full = match sizes.full {
        Some((w, h)) => format!("Full size: {w} x {h} px"),
        None => "Full size: shown once the image is loaded".to_owned(),
    };
    vec![preview, full]
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMG: ImageId = ImageId(1);

    fn capture(kelvin: Option<f32>, tint: Option<f32>) -> CaptureInfo {
        CaptureInfo { as_shot_kelvin: kelvin, as_shot_tint: tint, ..Default::default() }
    }

    #[test]
    fn as_shot_texts() {
        assert_eq!(as_shot_line(Some(&capture(Some(5250.0), Some(8.0)))), "As shot: 5250 K, tint +8");
        assert_eq!(as_shot_line(Some(&capture(Some(3200.4), Some(-12.0)))), "As shot: 3200 K, tint -12");
        assert_eq!(as_shot_line(Some(&capture(Some(5000.0), None))), "As shot: 5000 K, tint +0");
        assert_eq!(as_shot_line(Some(&capture(None, None))), "As shot: unknown \u{2014} using 6500 K");
        assert_eq!(as_shot_line(None), "As shot: unknown \u{2014} using 6500 K");
        assert!(as_shot_line(Some(&capture(Some(0.0), Some(1.0)))).contains("unknown"));
        assert!(RENDERED_NOTE.contains("baked in") && RENDERED_NOTE.contains("6500 K"));
    }

    #[test]
    fn profile_lines_warn_only_for_unusable_profiles() {
        use rawgraph_io::InputProfile;
        assert_eq!(profile_text(&InputProfile::Srgb), ("Colour profile: sRGB".to_owned(), false));
        assert!(profile_text(&InputProfile::Untagged).0.contains("untagged"));
        assert_eq!(profile_text(&InputProfile::Matrix("Adobe RGB (1998)".into())).0, "Colour profile: Adobe RGB (1998)");
        let (text, warn) = profile_text(&InputProfile::UnsupportedTreatedAsSrgb("CMYK".into()));
        assert!(warn && text.starts_with("Warning") && text.contains("CMYK"));
    }

    #[test]
    fn the_iso_line_shows_the_factor_or_says_unknown() {
        assert_eq!(iso_scale_line(Some(2500.0)), "ISO 2500 -> strength x 1.00");
        assert_eq!(iso_scale_line(Some(10000.0)), "ISO 10000 -> strength x 2.00");
        assert_eq!(iso_scale_line(Some(100.0)), "ISO 100 -> strength x 0.25");
        assert_eq!(iso_scale_line(None), "ISO unknown -> x 1.00");
        assert_eq!(iso_scale_line(Some(0.0)), "ISO unknown -> x 1.00");
        assert_eq!(iso_scale_line(Some(f32::NAN)), "ISO unknown -> x 1.00");
    }

    #[test]
    fn size_lines_say_when_the_sizes_are_not_known_yet() {
        let lines = size_lines(&ResultSizes { preview: Some(((800, 600), (1600, 1067))), full: Some((4000, 3000)) });
        assert_eq!(lines, ["Resulting size: 800 x 600 px (preview; source 1600 x 1067 px)", "Full size: 4000 x 3000 px"]);
        let unknown = size_lines(&ResultSizes::default());
        assert!(unknown.iter().all(|l| l.contains("shown once the image is loaded")));
    }

    #[test]
    fn result_sizes_run_through_every_upstream_crop() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let a = g.add_node(NodeKind::Transform, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Transform, [0.0, 0.0]);
        g.connect(src, a, 0).unwrap();
        g.connect(a, exp, 0).unwrap();
        g.connect(exp, b, 0).unwrap();
        // a keeps the left half, b the top half of what reaches it.
        g.node_mut(a).unwrap().set_param("right", IMG, 0.5);
        g.node_mut(b).unwrap().set_param("bottom", IMG, 0.5);
        assert_eq!(transforms_upstream(&g, b), [a]);
        assert!(transforms_upstream(&g, a).is_empty());
        assert_eq!(size_into(&g, b, IMG, (1000, 500)), (500, 500));
        let s = result_sizes(&g, b, IMG, Some((1000, 500)), Some((6000, 3000)));
        assert_eq!(s.preview, Some(((500, 250), (1000, 500))));
        assert_eq!(s.full, Some((3000, 1500)));
        // The first crop on its own: only its own change.
        assert_eq!(result_sizes(&g, a, IMG, None, Some((6000, 3000))).full, Some((3000, 3000)));
        // A quarter turn swaps the sides.
        g.node_mut(a).unwrap().set_param("rotate", IMG, 1.0);
        assert_eq!(size_after(&g, a, IMG, (1000, 500)), (250, 1000));
    }
}
