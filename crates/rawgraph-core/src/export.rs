//! Export node: what to write and how, resolved per image.

use serde::{Deserialize, Serialize};

use crate::color::OutputSpace;
use crate::graph::{ImageId, Node, NodeData, NodeKind};

/// One entry per file format (graph format 11; older projects are converted by `migrate`): the bit
/// depth is its own choice (see [`ExportFileFormat::depth_param`]).
pub const EXPORT_FORMATS: [&str; 8] = ["JPEG", "PNG", "TIFF", "EXR", "AVIF", "WebP", "HEIC", "Adobe XMP sidecar"];
/// The Bit depth choices of the formats that have one (stored per format, so switching the format
/// back and forth keeps each choice). Only depths the writers really produce are offered.
pub const PNG_DEPTHS: [&str; 2] = ["8-bit", "16-bit"];
pub const TIFF_DEPTHS: [&str; 3] = ["8-bit", "16-bit", "32-bit float"];
pub const AVIF_DEPTHS: [&str; 2] = ["8-bit", "10-bit"];
pub const EXR_DEPTHS: [&str; 2] = ["16-bit half float", "32-bit float"];
/// Indices 0..=2 keep their meaning for old projects; the rest are appended.
pub const EXPORT_SIZES: [&str; 8] = ["Original", "Long edge", "Percent", "Short edge", "Width", "Height", "Fit inside", "Megapixels"];
pub const EXPORT_COLLISIONS: [&str; 3] = ["Skip", "Overwrite", "Rename"];

/// Limit of every Export text field, in characters.
pub const MAX_EXPORT_TEXT_CHARS: usize = 1024;
/// Limits of every pixel-edge parameter (long/short edge, width, height, fit box), per edge.
pub const EXPORT_PX_MIN: u32 = 16;
pub const EXPORT_PX_MAX: u32 = 65_535;
/// Hard sanity cap of the written image: a larger target is reduced proportionally to it.
pub const EXPORT_MAX_PIXELS: u64 = 500_000_000;
/// Upper limit of the `percent` parameter.
pub const EXPORT_PERCENT_MAX: f32 = 1000.0;
/// Limits of the `megapixels` parameter.
pub const EXPORT_MP_MIN: f32 = 0.01;
pub const EXPORT_MP_MAX: f32 = 500.0;
/// Live codec preview never produces more pixels than this.
pub const PREVIEW_MAX_PIXELS: u64 = 16_000_000;

/// Text settings of an Export node (the node's structured data).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportText {
    /// Output folder; empty = not set.
    pub out_dir: String,
    /// File name template, default `{name}`.
    pub name_template: String,
    /// Empty = no override of the artist from the file.
    pub artist: String,
    /// Empty = no override.
    pub copyright: String,
    /// Empty = no override.
    pub description: String,
}

impl Default for ExportText {
    fn default() -> Self {
        ExportText {
            out_dir: String::new(),
            name_template: "{name}".to_owned(),
            artist: String::new(),
            copyright: String::new(),
            description: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExportFileFormat {
    Jpeg,
    Png,
    Tiff,
    Exr,
    Avif,
    Webp,
    /// 8-bit HEIC through the operating system's encoder.
    Heic,
    Xmp,
}

impl ExportFileFormat {
    /// In the order of [`EXPORT_FORMATS`] (the stored `format` choice).
    pub const ALL: [ExportFileFormat; 8] = [
        ExportFileFormat::Jpeg,
        ExportFileFormat::Png,
        ExportFileFormat::Tiff,
        ExportFileFormat::Exr,
        ExportFileFormat::Avif,
        ExportFileFormat::Webp,
        ExportFileFormat::Heic,
        ExportFileFormat::Xmp,
    ];

    /// Format with this index in [`EXPORT_FORMATS`]; out of range gives JPEG.
    pub fn from_index(i: usize) -> ExportFileFormat {
        Self::ALL.get(i).copied().unwrap_or(ExportFileFormat::Jpeg)
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|f| *f == self).unwrap_or(0)
    }

    pub fn label(self) -> &'static str {
        EXPORT_FORMATS[self.index()]
    }

    /// The Bit depth parameter of the format with its choices in order; `None`: one depth only
    /// (JPEG, WebP and HEIC 8-bit; XMP has no pixels).
    pub fn depth_param(self) -> Option<(&'static str, &'static [ExportDepth])> {
        use ExportDepth::*;
        match self {
            ExportFileFormat::Png => Some(("png_depth", &[Eight, Sixteen])),
            ExportFileFormat::Tiff => Some(("tiff_depth", &[Eight, Sixteen, Float32])),
            ExportFileFormat::Avif => Some(("avif_depth", &[Eight, Ten])),
            ExportFileFormat::Exr => Some(("exr_depth", &[Half, Float32])),
            _ => None,
        }
    }

    /// The depth a node without a stored Bit depth writes (EXR: 32-bit float, as before the choice).
    pub fn default_depth(self) -> ExportDepth {
        match self {
            ExportFileFormat::Exr => ExportDepth::Float32,
            _ => ExportDepth::Eight,
        }
    }

    /// Whether "Raw values (no colour conversion)" applies: the formats that can hold data maps.
    pub fn has_raw_values(self) -> bool {
        matches!(self, ExportFileFormat::Png | ExportFileFormat::Tiff | ExportFileFormat::Exr)
    }
}

/// Bits per channel of a written file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExportDepth {
    Eight,
    /// AVIF only: 10-bit samples in the AV1 stream.
    Ten,
    Sixteen,
    /// EXR only: 16-bit half float.
    Half,
    Float32,
}

impl ExportDepth {
    pub fn label(self) -> &'static str {
        match self {
            ExportDepth::Eight => "8-bit",
            ExportDepth::Ten => "10-bit",
            ExportDepth::Sixteen => "16-bit",
            ExportDepth::Half => "16-bit half float",
            ExportDepth::Float32 => "32-bit float",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ExportSize {
    Original,
    /// Pixels of the long edge.
    LongEdge(u32),
    /// 1..=[`EXPORT_PERCENT_MAX`] percent of both edges.
    Percent(f32),
    /// Pixels of the short edge.
    ShortEdge(u32),
    /// Pixels of the width (height follows the aspect).
    Width(u32),
    /// Pixels of the height (width follows the aspect).
    Height(u32),
    /// The largest size inside a width x height box, aspect kept.
    Fit { width: u32, height: u32 },
    /// Total size in megapixels (millions of pixels), aspect kept.
    Megapixels(f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExportCollision {
    Skip,
    Overwrite,
    Rename,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExportSpec {
    pub format: ExportFileFormat,
    /// The Bit depth of the format ([`ExportFileFormat::depth_param`]); the format's only depth otherwise.
    pub depth: ExportDepth,
    /// PNG, TIFF and EXR: write the stored values without display transform, colour conversion,
    /// profile or metadata (data maps: normal maps, depth, generator data), at the chosen depth.
    pub raw_values: bool,
    /// 1..=100 (lossy formats).
    pub quality: u8,
    pub webp_lossless: bool,
    pub size: ExportSize,
    /// Allow the export to be larger than the source (default: never enlarge).
    pub enlarge: bool,
    pub space: OutputSpace,
    pub embed_profile: bool,
    pub collision: ExportCollision,
    pub text: ExportText,
}

impl Default for ExportSpec {
    /// A fresh Export node.
    fn default() -> Self {
        ExportSpec {
            format: ExportFileFormat::Jpeg,
            depth: ExportDepth::Eight,
            raw_values: false,
            quality: 92,
            webp_lossless: false,
            size: ExportSize::Original,
            enlarge: false,
            space: OutputSpace::Srgb,
            embed_profile: true,
            collision: ExportCollision::Skip,
            text: ExportText::default(),
        }
    }
}

impl ExportSpec {
    /// The format as the node summary and the codec line name it: `JPEG`, `PNG 16-bit`,
    /// `TIFF 32-bit float`, `PNG 16-bit raw values`, `EXR 16-bit half float`.
    pub fn format_label(&self) -> String {
        let mut s = self.format.label().to_owned();
        if self.format.depth_param().is_some() {
            s.push(' ');
            s.push_str(self.depth.label());
        }
        if self.raw_values && self.format.has_raw_values() {
            s.push_str(" raw values");
        }
        s
    }
}

/// Everything an Export node says about writing `image`. Other node kinds give
/// the defaults of a fresh Export node. Non-finite numbers read as the defaults.
pub fn export_spec(node: &Node, image: ImageId) -> ExportSpec {
    if node.kind != NodeKind::Export {
        return ExportSpec::default();
    }
    let finite = |name: &str, default: f32| {
        let v = node.param(name, image);
        if v.is_finite() {
            v
        } else {
            default
        }
    };
    let px = |name: &str, default: f32| finite(name, default).round().clamp(EXPORT_PX_MIN as f32, EXPORT_PX_MAX as f32) as u32;
    let size = match node.choice("size", image) {
        1 => ExportSize::LongEdge(px("long_edge", 2048.0)),
        2 => ExportSize::Percent(finite("percent", 100.0).clamp(1.0, EXPORT_PERCENT_MAX)),
        3 => ExportSize::ShortEdge(px("short_edge", 2048.0)),
        4 => ExportSize::Width(px("width", 3000.0)),
        5 => ExportSize::Height(px("height", 2000.0)),
        6 => ExportSize::Fit { width: px("fit_width", 3840.0), height: px("fit_height", 2160.0) },
        7 => ExportSize::Megapixels(finite("megapixels", 12.0).clamp(EXPORT_MP_MIN, EXPORT_MP_MAX)),
        _ => ExportSize::Original,
    };
    let text = match node.data(image) {
        Some(NodeData::Export(t)) => t.clone(),
        _ => ExportText::default(),
    };
    let format = ExportFileFormat::from_index(node.choice("format", image));
    let depth = match format.depth_param() {
        Some((name, depths)) => depths.get(node.choice(name, image)).copied().unwrap_or(format.default_depth()),
        None => format.default_depth(),
    };
    ExportSpec {
        format,
        depth,
        raw_values: format.has_raw_values() && node.toggle("raw_values", image),
        quality: finite("quality", 92.0).round().clamp(1.0, 100.0) as u8,
        webp_lossless: node.toggle("webp_lossless", image),
        size,
        enlarge: node.toggle("enlarge", image),
        space: OutputSpace::from_index(node.choice("color_space", image)),
        embed_profile: node.toggle("profile", image),
        collision: match node.choice("collision", image) {
            1 => ExportCollision::Overwrite,
            2 => ExportCollision::Rename,
            _ => ExportCollision::Skip,
        },
        text,
    }
}
