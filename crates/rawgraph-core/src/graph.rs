//! Typed node graph with All/Individual parameters.
//!
//! A wire of type [`PortType::Images`] carries the whole collection; the
//! evaluator renders it one image identity at a time. Nodes compose strictly
//! in graph order and never flatten into each other, so every edit stays
//! adjustable and reversible.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

mod group;
mod spots;
mod timelapse;

pub use spots::{Spot, SpotMode, MAX_SPOTS, SPOT_RADIUS_MAX, SPOT_RADIUS_MIN};

use timelapse::time_sorted;
pub use timelapse::{TimelapseData, MAX_DEFLICKER_WIDTH, MAX_TIMELAPSE_KEYFRAMES, MAX_TIMELAPSE_OFFSETS, TIMELAPSE_OFFSET_LIMIT_EV};
pub use group::{develop_preset, grain_preset, liquify_preset, vignette_preset, GroupDef, GroupPort, MacroFile, Published, PublishedTarget, ValueMap, LevelEdge, End, MAX_GROUP_DEPTH, MACRO_FORMAT_VERSION};
pub use crate::capture::path_in_folder;
use crate::capture::{name_key, normalize_path, CaptureInfo, KeyValue, Measure};
use crate::color::OUTPUT_SPACES;
use crate::export::{
    ExportText, AVIF_DEPTHS, EXPORT_COLLISIONS, EXPORT_FORMATS, EXPORT_MP_MAX, EXPORT_MP_MIN, EXPORT_PERCENT_MAX, EXPORT_PX_MAX,
    EXPORT_PX_MIN, EXPORT_SIZES, EXR_DEPTHS, PNG_DEPTHS, TIFF_DEPTHS,
    MAX_EXPORT_TEXT_CHARS,
};
use crate::layer::{layer_of_param, layer_param_spec, LayerId, DEFAULT_LAYERS, LAYER_MODES};
use crate::lens::LENS_MODES;
use crate::stack::{group_images, group_kind, GroupSettings, ImageGroup, GROUP_MAX_GAP_S, GROUP_MIN_SIZE};

/// Bumped whenever the serialized graph layout changes incompatibly. New node kinds and data variants that
/// only add to the format (Grain, Timelapse) do not bump it; an older build refuses such a file with an
/// "unknown variant" error.
/// Version 2 added the Layer and Export kinds, Source folders, curve sets and
/// the Develop tone parameters; version 1 files still load. Version 5 added the Export "Keywords"
/// toggle. Version 6 added node groups (see [`GroupDef`]); version 5 files contain none and load as they are. Version 8 moved the Export metadata settings into a Metadata node (see `migrate`). Version 9 changed the Sharpen parameters to Amount 0..150, Radius in px, Detail and Masking (`migrate::catalog_sharpen`; sub-graph version 8). Version 10 merged the Metadata Filter into Split by Metadata (kind `MetadataSplit`, now 12 ranges, Unmatched on port 12; `migrate::catalog_metadata_filter`; sub-graph version 9). Version 11 gave the Export node one format entry per file format plus a Bit depth choice and Raw values, and removed its metadata switches (`migrate::catalog_export_formats`; sub-graph version 10).
pub const GRAPH_FORMAT_VERSION: u32 = 11;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(pub u64);

/// Stable identity of one image inside a project. It is assigned once by the
/// project and survives renames and moves (relinking is the project's job),
/// which is what lets Individual-mode values persist per image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ImageId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PortType {
    /// A collection of images (a single image is a collection of one).
    Images,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Mode {
    /// One set of parameters for every incoming image.
    All,
    /// Parameters stored per image identity; images without a stored value
    /// inherit the node's All values.
    Individual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NodeKind {
    Source,
    Exposure,

    Blur,
    Output,
    Contrast,
    NoiseReduction,
    /// Unites up to four collections; an image comes from the first input that has it.
    Merge,
    /// Absolute white balance (as shot / custom) plus baseline exposure.
    Develop,
    /// Coupled scene-linear local tone controls.
    DevelopTone,
    HueSaturation,
    Sharpen,
    BlackWhite,
    LensManual,
    /// Crop, straighten, rotate and flip.
    Transform,

    /// Curve through (input, output) points on the perceptual axis `t = Y / (Y + 0.18)`.
    PointCurve,
    /// Painted mask built from brush strokes. Created in Individual mode:
    /// a painted mask belongs to one image.
    Draw,
    /// The Metadata Filter (#141): tests one metadata key and sends every image of the collection out of
    /// the output of the first range it falls into (up to [`SPLIT_RANGES`] ranges), or out of "Unmatched".
    /// The kind keeps its stored name `MetadataSplit`; the old `MetadataFilter` kind is migrated into it.
    MetadataSplit,
    /// Lift / gamma / gain colour wheels (ASC-CDL style, see [`cdl_params`]).
    ColorWheels,
    /// Local-contrast ("clarity") and fine-detail ("texture") control.
    Clarity,
    /// Stacks any number of collections as layers (two to start with, see [`Graph::add_layer`]);
    /// the layer with the most images drives the output collection.
    Layer,
    /// Writes the incoming images to files; passes the collection through.
    Export,
    /// Sort complete pixels over the whole image.
    PixelSort,
    /// Convert relative depth or luminance height to tangent-space normals.
    NormalMap,
    /// Relative depth estimated by an explicitly configured local worker.
    DepthMap,
    /// Generate pixels at the incoming image dimensions.
    Generator,
    /// Colour lookup table from a `.cube` file (path stored as node data).
    Lut,
    /// Merges each bracket of exposures (image group) into one HDR image.
    HdrMerge,
    /// Structural node: a named set of other nodes shown as one box (see [`GroupDef`]).
    /// It has no ports or parameters of its own kind; the ports and published
    /// parameters live in its group definition. Never evaluated.
    Group,
    /// Stitches each panorama sequence (image group) into one wide image.
    Panorama,
    /// Selects pixels by hue, saturation and luminance range; outputs a grayscale map (white = selected).
    ColourRange,
    /// Inputless Images source fed by an explicitly started local webcam or monitor capture.
    /// Device, region and frames are session-only (never saved).
    LiveCapture,
    /// Sink: publishes its input live as a Windows virtual camera (Teams, Zoom, OBS, browsers).
    /// Start / Stop and the camera itself are session-only (never saved).
    VirtualWebcam,
    /// Removes (or adds) atmospheric haze: dark channel prior with a guided-filter transmission.
    Dehaze,
    /// Aligns every image of the incoming collection (a timelapse) to a reference or to a smoothed
    /// camera path (see `rawgraph_fx::stabilize`); tracking points and lines are node data.
    Stabilize,
    /// Timelapse processing: exposure compensation (Holy Grail, deflicker) and keyframe interpolation of
    /// the parameters of every node behind it. Its input is sorted by capture time.
    Timelapse,
    /// Images in, the same images out: carries the metadata edits (include / exclude / edit per field)
    /// that the Export node downstream writes. Pixels and members are unchanged.
    Metadata,
    /// Removes purple and green colour fringes along high-contrast edges (see `rawgraph_fx::defringe`).
    Defringe,
    /// Subject / background / sky / person mask from a downloaded ONNX model; grayscale map (white = selected).
    AiMask,
    /// Heal / clone spots (sensor dust, blemishes): each spot replaces a disc with texture from a source disc.
    SpotRemoval,
    /// Moves the pixels of the image by an offset or direction map (second input); the base of Liquify.
    Displace,
}

/// How a parameter is edited and which values it accepts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParamKind {
    Continuous,
    /// Stored as an index into the option labels (0..len-1).
    Choice(&'static [&'static str]),
    /// Stored as 0.0 (off) or 1.0 (on).
    Toggle,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParamSpec {
    pub name: &'static str,
    pub label: &'static str,
    pub unit: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub kind: ParamKind,
    /// UI hint: the range is wide enough that a logarithmic slider fits better.
    pub logarithmic: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputSpec {
    pub label: &'static str,
    pub ty: PortType,
    pub required: bool,
}

/// One output port of a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputSpec {
    pub label: &'static str,
    pub ty: PortType,
}

/// Number of range outputs of a Metadata Filter (ports 0..=11). Up to graph format 9 there were 6 and the
/// Unmatched output was port 6 (the migration moves those wires to port 12).
pub const SPLIT_RANGES: usize = 12;
/// Output port of a Metadata Filter that carries everything no range matched.
pub const SPLIT_UNMATCHED_PORT: usize = SPLIT_RANGES;

/// Limits of the structured node data (enforced by `Node::set_data` and when loading).
pub const MAX_CURVE_POINTS: usize = 32;
pub const MIN_CURVE_POINTS: usize = 2;
pub const MAX_STROKES: usize = 2_000;
pub const MAX_STROKE_POINTS: usize = 20_000;
pub const MAX_RANGES: usize = SPLIT_RANGES;
pub const MAX_RANGE_NAME_CHARS: usize = 40;
/// Largest absolute `from` / `to` of a range (year 9999 in milliseconds is below this).
const MAX_RANGE_TIME: u64 = 400_000_000_000_000;
pub const BRUSH_RADIUS_MIN: f32 = 0.0005;
pub const BRUSH_RADIUS_MAX: f32 = 0.5;

/// Capture metadata lookup used for collection membership.
pub type CaptureFn<'a> = &'a dyn Fn(ImageId) -> Option<CaptureInfo>;

/// What collection queries know about the project: every image in project
/// order and the capture lookup (which should fill [`CaptureInfo::path`]).
#[derive(Clone, Copy)]
pub struct Catalog<'a> {
    /// All images of the project, in project order. May be empty: the `contains`
    /// family then answers per image without listing anything.
    pub images: &'a [ImageId],
    pub capture: CaptureFn<'a>,
    /// Answers shared by every query made with this catalog (see [`QueryMemo`]); `None` = every query starts fresh.
    pub memo: Option<&'a QueryMemo>,
}
/// Case-insensitive "contains" of the Text keys (`/` and `\` are the same separator; an empty pattern
/// matches every present value).
fn text_contains(value: &str, pattern: &str) -> bool {
    let norm = |s: &str| s.trim().to_lowercase().replace('\\', "/");
    let needle = norm(pattern);
    needle.is_empty() || norm(value).contains(&needle)
}

/// Whether `value` of a key falls into range `r`. Number: `min..=max`; Text: the name of the range is
/// contained in the value (`negate` = does not contain); Choice: the option is one of `choices`; DateTime:
/// `from..=to` (an open end is unbounded); TimeOfDay: `from..=to` in minutes of the day, a range whose
/// `from` lies after its `to` wraps past midnight (22:00 to 02:00). Num: `min..=max`; a range with
/// `min > max` wraps through the top (Hue: 330 to 30 = reds), which only the Hue key's editor creates.
pub fn range_matches(r: &NamedRange, value: &KeyValue<'_>, negate: bool) -> bool {
    match value {
        KeyValue::Num(v) => {
            if r.min <= r.max {
                r.min <= *v && *v <= r.max
            } else {
                *v >= r.min || *v <= r.max
            }
        }
        KeyValue::Text(t) => text_contains(t, &r.name) != negate,
        KeyValue::Choice(i) => u8::try_from(*i).is_ok_and(|i| r.choices.contains(&i)),
        KeyValue::Time(ms) => r.from.is_none_or(|f| f <= *ms) && r.to.is_none_or(|t| *ms <= t),
        KeyValue::Minute(m) => {
            let (from, to) = (r.from.unwrap_or(0), r.to.unwrap_or(1439));
            if from <= to {
                from <= *m && *m <= to
            } else {
                *m >= from || *m <= to
            }
        }
    }
}

const fn p(name: &'static str, label: &'static str, unit: &'static str, min: f32, max: f32, default: f32) -> ParamSpec {
    ParamSpec { name, label, unit, min, max, default, kind: ParamKind::Continuous, logarithmic: false }
}

const fn plog(name: &'static str, label: &'static str, unit: &'static str, min: f32, max: f32, default: f32) -> ParamSpec {
    ParamSpec { name, label, unit, min, max, default, kind: ParamKind::Continuous, logarithmic: true }
}

const fn choice(name: &'static str, label: &'static str, options: &'static [&'static str], default: usize) -> ParamSpec {
    ParamSpec {
        name,
        label,
        unit: "",
        min: 0.0,
        max: (options.len() - 1) as f32,
        default: default as f32,
        kind: ParamKind::Choice(options),
        logarithmic: false,
    }
}

const fn toggle(name: &'static str, label: &'static str, default: bool) -> ParamSpec {
    ParamSpec {
        name,
        label,
        unit: "",
        min: 0.0,
        max: 1.0,
        default: if default { 1.0 } else { 0.0 },
        kind: ParamKind::Toggle,
        logarithmic: false,
    }
}

const IMAGE_IN: InputSpec = InputSpec { label: "Images", ty: PortType::Images, required: true };

const IMAGE_INPUTS: &[InputSpec] = &[IMAGE_IN];

const OPTIONAL_IMAGE_INPUTS: &[InputSpec] = &[InputSpec { required: false, ..IMAGE_IN }];
const NORMALS_PARAMS: &[ParamSpec] = &[
    choice("source", "Source", &["Model", "From height"], 0),
    choice("detail", "Detail", &["Low", "Medium", "High"], 1),
    p("strength", "Strength", "", 0.0, 100.0, 1.0),
    p("smoothing", "Smoothing", "px", 0.0, 8.0, 0.0),
    toggle("flip_y", "Flip Y", false),
];

// Change to the capture-derived exposure value; +1 EV renders one stop brighter.
const PIXEL_SORT_PARAMS: &[ParamSpec] = &[
    choice("metric", "Sort by", &["Brightness", "Saturation", "Hue"], 0),
    toggle("reverse", "Reverse", false),
];
/// Input spaces of the LUT node (the choice index is stored; keep the order).
pub const LUT_SPACES: &[&str] = &["Display (view transform)", "sRGB / Rec.709 display (clamped)", "ACEScct (log)", "Linear ACEScg"];
const LUT_PARAMS: &[ParamSpec] = &[
    p("strength", "Strength", "", 0.0, 1.0, 1.0),
    choice("input_space", "Input space", LUT_SPACES, 0),
];
const GENERATOR_PARAMS: &[ParamSpec] = &[
    p("width", "Width", "px", 1.0, 8192.0, 1024.0),
    p("height", "Height", "px", 1.0, 8192.0, 1024.0),
    choice("type", "Type", &["Gradient", "Noise", "Pattern", "Solid", "Chart"], 0),
    choice("chart", "Chart", &["SMPTE HD bars (RP 219)", "EBU 75 % bars"], 0),
    p("solid_r", "Solid red", "", -4.0, 4.0, 1.0), p("solid_g", "Solid green", "", -4.0, 4.0, 1.0), p("solid_b", "Solid blue", "", -4.0, 4.0, 1.0),
    choice("gradient_style", "Gradient style", &["Linear", "Radial", "Angle", "Reflected", "Diamond"], 0),
    p("gradient_angle", "Gradient angle", "deg", -180.0, 180.0, 0.0),
    p("gradient_scale", "Gradient scale", "%", 1.0, 400.0, 100.0),
    p("gradient_scale_y", "Radial scale Y", "%", 1.0, 400.0, 100.0),
    toggle("gradient_frame_axes", "Radial axes follow frame width/height (migrated masks)", false),
    // Gradient origin in percent of the frame (50 / 50 = centre); may lie outside the frame.
    p("gradient_center_x", "Gradient center X", "%", -100.0, 200.0, 50.0),
    p("gradient_center_y", "Gradient center Y", "%", -100.0, 200.0, 50.0),
    toggle("gradient_reverse", "Reverse gradient", false),
    p("start_r", "Start red", "", -4.0, 4.0, 0.0), p("start_g", "Start green", "", -4.0, 4.0, 0.0), p("start_b", "Start blue", "", -4.0, 4.0, 0.0),
    p("end_r", "End red", "", -4.0, 4.0, 1.0), p("end_g", "End green", "", -4.0, 4.0, 1.0), p("end_b", "End blue", "", -4.0, 4.0, 1.0),
    toggle("ramp_middle_color", "Use middle colour stop", false),
    p("ramp_color_position", "Middle colour position", "%", 0.0, 100.0, 50.0),
    p("ramp_color_r", "Middle red", "", -4.0, 4.0, 0.5),
    p("ramp_color_g", "Middle green", "", -4.0, 4.0, 0.5),
    p("ramp_color_b", "Middle blue", "", -4.0, 4.0, 0.5),
    p("ramp_color_midpoint_1", "Colour midpoint 1", "%", 1.0, 99.0, 50.0),
    p("ramp_color_midpoint_2", "Colour midpoint 2", "%", 1.0, 99.0, 50.0),
    p("ramp_alpha_start", "Start opacity", "%", 0.0, 100.0, 100.0),
    toggle("ramp_middle_alpha", "Use middle opacity stop", false),
    p("ramp_alpha_position", "Middle opacity position", "%", 0.0, 100.0, 50.0),
    p("ramp_alpha_middle", "Middle opacity", "%", 0.0, 100.0, 100.0),
    p("ramp_alpha_end", "End opacity", "%", 0.0, 100.0, 100.0),
    p("ramp_alpha_midpoint_1", "Opacity midpoint 1", "%", 1.0, 99.0, 50.0),
    p("ramp_alpha_midpoint_2", "Opacity midpoint 2", "%", 1.0, 99.0, 50.0),
    choice("ramp_interpolation", "Ramp interpolation", &["Linear", "Smooth"], 0),
    p("ramp_smoothness", "Ramp smoothness", "%", 0.0, 100.0, 100.0),
    toggle("ramp_dither", "Ramp dither", false),
    p("seed", "Noise seed", "", 0.0, 65535.0, 0.0),
    // Noise type, style Grain (appended; "White" keeps every older Generator exactly as it was): the
    // film-grain field of `rawgraph_fx::grain_noise`, laid out in full-resolution pixels.
    choice("noise_style", "Noise style", &["White", "Grain"], 0),
    p("noise_size", "Noise size", "px", 0.5, 8.0, 1.0),
    p("noise_roughness", "Noise roughness", "", 0.0, 100.0, 50.0),
    toggle("noise_colour", "Noise colour", false),
    p("noise_seed", "Noise seed (grain)", "", 0.0, 65535.0, 0.0),
    p("cell_size", "Pattern cell size", "px", 1.0, 1024.0, 32.0),
    toggle("invert", "Invert pattern", false),
    choice("output", "Output", &["Display", "Data"], 0),
];
const EXPOSURE_PARAMS: &[ParamSpec] = &[p("ev", "Exposure", "stops", -6.0, 6.0, 0.0), choice("ev_mode", "Mode", &["Edit", "Capture correction"], 0)];
// Radius as per-mille of the long edge, so preview and export agree.
const BLUR_PARAMS: &[ParamSpec] = &[
    plog("radius", "Radius", "\u{2030} of long edge", 0.0, 1000.0, 5.0),
    choice("pass", "Pass", &["Low pass", "High pass"], 0),
    choice("kernel", "Kernel", &["Gaussian", "Box", "Lens (disk)", "Motion", "Radial zoom", "Radial spin", "Shape (diamond)", "Median", "Bilateral"], 0),
    p("angle", "Direction", "deg", 0.0, 360.0, 0.0),
];
const CONTRAST_PARAMS: &[ParamSpec] = &[
    p("amount", "Amount", "", -1.0, 1.0, 0.0),
    plog("pivot", "Pivot", "scene linear", 0.02, 1.0, 0.18),
];
const NOISE_REDUCTION_PARAMS: &[ParamSpec] = &[
    p("luma", "Luma", "", 0.0, 1.0, 0.0),
    p("chroma", "Chroma", "", 0.0, 1.0, 0.0),
    p("radius", "Radius", "\u{2030} of long edge", 0.05, 2.0, 0.3),
    // Scale the strength with the capture ISO (see `iso_noise_scale`).
    toggle("iso_adaptive", "ISO adaptive", false),
];
const COLOR_WHEELS_PARAMS: &[ParamSpec] = &[
    p("lift", "Lift", "", -0.5, 0.5, 0.0),
    p("lift_r", "Lift red", "", -0.5, 0.5, 0.0),
    p("lift_g", "Lift green", "", -0.5, 0.5, 0.0),
    p("lift_b", "Lift blue", "", -0.5, 0.5, 0.0),
    p("gamma", "Gamma", "", -1.0, 1.0, 0.0),
    p("gamma_r", "Gamma red", "", -1.0, 1.0, 0.0),
    p("gamma_g", "Gamma green", "", -1.0, 1.0, 0.0),
    p("gamma_b", "Gamma blue", "", -1.0, 1.0, 0.0),
    p("gain", "Gain", "EV", -2.0, 2.0, 0.0),
    p("gain_r", "Gain red", "EV", -2.0, 2.0, 0.0),
    p("gain_g", "Gain green", "EV", -2.0, 2.0, 0.0),
    p("gain_b", "Gain blue", "EV", -2.0, 2.0, 0.0),
];
// Colour Range: hue band (centre + full width, degrees, wraps at 360), saturation and luminance
// ranges (0..1 of the stored values) and a feather for each. Defaults select everything.
const COLOUR_RANGE_PARAMS: &[ParamSpec] = &[
    p("hue_center", "Hue centre", "deg", 0.0, 360.0, 0.0),
    p("hue_width", "Hue width", "deg", 0.0, 360.0, 360.0),
    p("hue_soft", "Hue softness", "deg", 0.0, 180.0, 0.0),
    p("sat_min", "Saturation min", "", 0.0, 1.0, 0.0),
    p("sat_max", "Saturation max", "", 0.0, 1.0, 1.0),
    p("sat_soft", "Saturation softness", "", 0.0, 1.0, 0.0),
    p("luma_min", "Luminance min", "", 0.0, 1.0, 0.0),
    p("luma_max", "Luminance max", "", 0.0, 1.0, 1.0),
    p("luma_soft", "Luminance softness", "", 0.0, 1.0, 0.0),
    toggle("invert", "Invert", false),
];
/// AI Mask: what to select, the model input size, edge refinement and the usual mask clean-up.
/// Pixel amounts are per 2048 px of long edge (they scale with the image).
pub const AI_MASK_TARGETS: &[&str] = &["Subject", "Background", "Sky", "Person"];
const AI_MASK_PARAMS: &[ParamSpec] = &[
    choice("target", "Target", AI_MASK_TARGETS, 0),
    choice("quality", "Quality", &["Low", "Medium", "High"], 1),
    p("refine", "Refine edges", "px", 0.0, 64.0, 4.0),
    toggle("invert", "Invert", false),
    p("expand", "Expand / contract", "px", -100.0, 100.0, 0.0),
    p("feather", "Feather", "px", 0.0, 100.0, 0.0),
];
const CLARITY_PARAMS: &[ParamSpec] = &[
    p("clarity", "Clarity", "", -1.0, 1.0, 0.0),
    p("texture", "Texture", "", -1.0, 1.0, 0.0),
];
const DEHAZE_PARAMS: &[ParamSpec] = &[p("amount", "Amount", "", -100.0, 100.0, 0.0)];
// Defringe (Lightroom scale): amounts 0..20, hue ranges in degrees (start above end wraps around 360),
// edge radius in pixels of the full-resolution picture.
const DEFRINGE_PARAMS: &[ParamSpec] = &[
    p("purple_amount", "Purple amount", "", 0.0, 20.0, 0.0),
    p("purple_hue_lo", "Purple hue start", "deg", 0.0, 360.0, 260.0),
    p("purple_hue_hi", "Purple hue end", "deg", 0.0, 360.0, 320.0),
    p("green_amount", "Green amount", "", 0.0, 20.0, 0.0),
    p("green_hue_lo", "Green hue start", "deg", 0.0, 360.0, 70.0),
    p("green_hue_hi", "Green hue end", "deg", 0.0, 360.0, 130.0),
    p("edge_radius", "Edge radius", "px", 0.0, 16.0, 2.0),
];
const MEASURE_OPTIONS: &[&str] = &Measure::LABELS;
/// The two tests of the Text keys (the stored param is still called `keyword_op`).
pub const KEYWORD_OPS: [&str; 2] = ["contains", "does not contain"];
const KEYWORD_OP_OPTIONS: &[&str] = &KEYWORD_OPS;
/// Where a Metadata Filter measures the content keys (Brightness ...): on the stored values of the source
/// picture, or on the edited picture at the filter's input (rendered in the background, see `edited_content`).
pub const MEASURE_ON_OPTIONS: &[&str] = &["Source picture", "Edited (this node's input)"];
const IMAGE_OUTPUTS: &[OutputSpec] = &[OutputSpec { label: "Images", ty: PortType::Images }];
const NO_OUTPUTS: &[OutputSpec] = &[];
const fn range_out(label: &'static str) -> OutputSpec {
    OutputSpec { label, ty: PortType::Images }
}
const SPLIT_OUTPUTS: &[OutputSpec] = &[
    range_out("Range 1"),
    range_out("Range 2"),
    range_out("Range 3"),
    range_out("Range 4"),
    range_out("Range 5"),
    range_out("Range 6"),
    range_out("Range 7"),
    range_out("Range 8"),
    range_out("Range 9"),
    range_out("Range 10"),
    range_out("Range 11"),
    range_out("Range 12"),
    range_out("Unmatched"),
];
const MERGE_INPUTS: &[InputSpec] = &[
    InputSpec { label: "A", ty: PortType::Images, required: false },
    InputSpec { label: "B", ty: PortType::Images, required: false },
    InputSpec { label: "C", ty: PortType::Images, required: false },
    InputSpec { label: "D", ty: PortType::Images, required: false },
];

/// White-balance modes of the Develop node, index = stored `wb` choice. 0 As shot and 1 Custom come
/// first (saved files keep their meaning); the presets are appended. Each entry is
/// (label, kelvin, tint); kelvin 0 marks the modes without fixed values (As shot, Custom).
pub const WB_PRESETS: &[(&str, f32, f32)] = &[
    ("As shot", 0.0, 0.0),
    ("Custom", 0.0, 0.0),
    ("Daylight", 5500.0, 10.0),
    ("Cloudy", 6500.0, 10.0),
    ("Shade", 7500.0, 10.0),
    ("Tungsten", 2850.0, 0.0),
    ("Fluorescent", 3800.0, 21.0),
    ("Flash", 5500.0, 0.0),
];
/// Labels of `WB_PRESETS`, same order (a const slice cannot be derived from it).
const WB_OPTIONS: &[&str] = &["As shot", "Custom", "Daylight", "Cloudy", "Shade", "Tungsten", "Fluorescent", "Flash"];
const DEVELOP_TONE_PARAMS: &[ParamSpec] = &[
    p("highlights", "Lights", "", -1.0, 1.0, 0.0),
    p("shadows", "Shadows", "", -1.0, 1.0, 0.0),
    p("whites", "White", "", -1.0, 1.0, 0.0),
    p("blacks", "Black", "", -1.0, 1.0, 0.0),
];
// Raw stage only: white balance (the RAW gain lives in the decoder). Tone and colour live in their own
// small nodes (Exposure, Contrast, Tone, Presence) composed by the Develop preset group.
const DEVELOP_PARAMS: &[ParamSpec] = &[
    choice("wb", "White balance", WB_OPTIONS, 0),
    plog("temperature", "Temperature", "K", 2000.0, 25000.0, 6500.0),
    p("tint", "Tint", "", -150.0, 150.0, 0.0),
    toggle("wb_relative", "Relative", false),
    p("shift_temp", "Temperature shift", "mired", -150.0, 150.0, 0.0),
    p("shift_tint", "Tint shift", "", -100.0, 100.0, 0.0),
];
const STABILIZE_MODES: &[&str] = &["Fix to reference", "Smoothed path"];
const STABILIZE_REFERENCES: &[&str] = &["First image", "Middle image", "Keyframe"];
const STABILIZE_CROPS: &[&str] = &["Uniform crop", "Mirror edges", "None"];
const STABILIZE_FILTERS: &[&str] = &["Gaussian", "Savitzky-Golay"];
const STABILIZE_PARAMS: &[ParamSpec] = &[
    choice("mode", "Mode", STABILIZE_MODES, 0),
    p("smooth_frames", "Smoothing width", "images", 3.0, 301.0, 25.0),
    choice("smooth_filter", "Smoothing filter", STABILIZE_FILTERS, 0),
    choice("reference", "Reference image", STABILIZE_REFERENCES, 0),
    p("keyframe", "Keyframe number", "image no.", 1.0, 100000.0, 1.0),
    toggle("rotation", "Rotation", true),
    toggle("scale", "Scale", false),
    choice("crop", "Edges", STABILIZE_CROPS, 0),
    toggle("roi_on", "Analysis area", false),
    p("roi_left", "Area left", "%", 0.0, 100.0, 0.0),
    p("roi_top", "Area top", "%", 0.0, 100.0, 0.0),
    p("roi_right", "Area right", "%", 0.0, 100.0, 100.0),
    p("roi_bottom", "Area bottom", "%", 0.0, 100.0, 100.0),
    toggle("use_angles", "Use camera roll", true),
    p("auto_points", "Automatic points", "count", 0.0, 200.0, 0.0),
];
const HUE_SATURATION_PARAMS: &[ParamSpec] = &[
    p("vibrance", "Vibrance", "", -1.0, 1.0, 0.0),
    p("saturation", "Saturation", "x", 0.0, 2.0, 1.0),
    p("red_h", "Red hue", "", -1.0, 1.0, 0.0),
    p("red_s", "Red saturation", "", -1.0, 1.0, 0.0),
    p("red_l", "Red luminance", "", -1.0, 1.0, 0.0),
    p("yellow_h", "Yellow hue", "", -1.0, 1.0, 0.0),
    p("yellow_s", "Yellow saturation", "", -1.0, 1.0, 0.0),
    p("yellow_l", "Yellow luminance", "", -1.0, 1.0, 0.0),
    p("green_h", "Green hue", "", -1.0, 1.0, 0.0),
    p("green_s", "Green saturation", "", -1.0, 1.0, 0.0),
    p("green_l", "Green luminance", "", -1.0, 1.0, 0.0),
    p("cyan_h", "Cyan hue", "", -1.0, 1.0, 0.0),
    p("cyan_s", "Cyan saturation", "", -1.0, 1.0, 0.0),
    p("cyan_l", "Cyan luminance", "", -1.0, 1.0, 0.0),
    p("blue_h", "Blue hue", "", -1.0, 1.0, 0.0),
    p("blue_s", "Blue saturation", "", -1.0, 1.0, 0.0),
    p("blue_l", "Blue luminance", "", -1.0, 1.0, 0.0),
    p("magenta_h", "Magenta hue", "", -1.0, 1.0, 0.0),
    p("magenta_s", "Magenta saturation", "", -1.0, 1.0, 0.0),
    p("magenta_l", "Magenta luminance", "", -1.0, 1.0, 0.0),
];
// Lightroom's defaults and ranges. Radius is in pixels of the full-size file (the engine scales it to
// the size of the picture it renders); see `rawgraph_fx::sharpen`. Formats before 9 stored Amount
// 0..3, Radius in per mille of the long edge and a Threshold: `migrate` converts them.
const SHARPEN_PARAMS: &[ParamSpec] = &[
    p("amount", "Amount", "", 0.0, 150.0, 40.0),
    p("radius", "Radius", "px", 0.5, 3.0, 1.0),
    p("detail", "Detail", "", 0.0, 100.0, 25.0),
    p("masking", "Masking", "", 0.0, 100.0, 0.0),
];
const BLACK_WHITE_PARAMS: &[ParamSpec] = &[
    p("red", "Red", "", -1.0, 2.0, 0.30),
    p("green", "Green", "", -1.0, 2.0, 0.59),
    p("blue", "Blue", "", -1.0, 2.0, 0.11),
];
const LENS_MODE_OPTIONS: &[&str] = &LENS_MODES;
const LENS_MANUAL_PARAMS: &[ParamSpec] = &[
    choice("mode", "Mode", LENS_MODE_OPTIONS, 0),
    p("distortion", "Distortion", "", -0.5, 0.5, 0.0),
    p("vignetting", "Vignetting", "EV at corner", 0.0, 3.0, 0.0),
    p("ca_red", "Red fringe", "\u{2030}", -5.0, 5.0, 0.0),
    p("ca_blue", "Blue fringe", "\u{2030}", -5.0, 5.0, 0.0),
    // Profile (lensfun) mode: what to correct and how much.
    toggle("lf_distortion", "Distortion", true),
    toggle("lf_ca", "Chromatic aberration", true),
    toggle("lf_vignetting", "Vignetting", true),
    p("lf_distortion_amount", "Distortion amount", "%", 0.0, 200.0, 100.0),
    p("lf_vignetting_amount", "Vignetting amount", "%", 0.0, 200.0, 100.0),
];
const ROTATE_OPTIONS: &[&str] = &["0\u{b0}", "90\u{b0}", "180\u{b0}", "270\u{b0}"];
/// Crop aspect presets of a Crop / Rotate node, in the stored order (index = stored value). Ratios are
/// written 1:x (long side / short side); the common ratio follows in brackets, oriented as stored
/// (unswapped). The viewer bar and the node card show the same list (`crop_logic::Aspect`).
pub const CROP_ASPECTS: &[&str] = &["Free", "Original", "1:1", "1:1.5 (3:2)", "1:1.33 (4:3)", "1:1.78 (16:9)", "1:1.25 (4:5)"];
// Names are stored in project files and never change; labels, units and order are display only.
// `aspect` / `aspect_swap` are the crop tool's ratio lock (shown as the card's Aspect row, not as rows).
// `show_all` is never set in a project: the viewer sets it on its own copy of the graph while the node
// is selected, so the whole rotated picture is shown around the crop (see `rawgraph_fx::transform_expanded`).
const TRANSFORM_PARAMS: &[ParamSpec] = &[
    p("angle", "Rotate", "", -45.0, 45.0, 0.0),
    choice("rotate", "Orientation", ROTATE_OPTIONS, 0),
    toggle("flip_h", "Flip horizontal", false),
    toggle("flip_v", "Flip vertical", false),
    choice("aspect", "Aspect", CROP_ASPECTS, 0),
    toggle("aspect_swap", "Aspect swapped", false),
    p("left", "Crop left", "", 0.0, 1.0, 0.0),
    p("top", "Crop top", "", 0.0, 1.0, 0.0),
    p("right", "Crop right", "", 0.0, 1.0, 1.0),
    p("bottom", "Crop bottom", "", 0.0, 1.0, 1.0),
    toggle("show_all", "Show the whole picture", false),
];

/// Channels a Curves node can edit, indexed by [`CurveEntry::channel`].
pub const CURVE_CHANNELS: [&str; 7] =
    ["Luminance", "Red", "Green", "Blue", "Sat vs Sat", "Hue vs Hue", "Hue vs Sat"];
/// Number of curve channels.
pub const CURVE_CHANNEL_COUNT: usize = CURVE_CHANNELS.len();
/// Order in which the channels of a curve set are applied.
const CURVE_APPLY_ORDER: [u8; 7] = [0, 1, 2, 3, 5, 6, 4];
const CURVE_CHANNEL_OPTIONS: &[&str] = &CURVE_CHANNELS;
const POINT_CURVE_PARAMS: &[ParamSpec] = &[
    choice("channel", "Channel", CURVE_CHANNEL_OPTIONS, 0),
    choice("curve_mode", "Mode", &["Points", "Parametric"], 0),
    p("shadows", "Shadows", "", -1.0, 1.0, 0.0),
    p("darks", "Darks", "", -1.0, 1.0, 0.0),
    p("lights", "Lights", "", -1.0, 1.0, 0.0),
    p("highlights", "Highlights", "", -1.0, 1.0, 0.0),
];

const HDR_GROUP_OPTIONS: &[&str] = &crate::stack::GROUP_RULES;
const HDR_EXPOSURE_OPTIONS: &[&str] = &["Measured", "Metadata"];
const HDR_MERGE_PARAMS: &[ParamSpec] = &[
    choice("group_by", "Group by", HDR_GROUP_OPTIONS, 1),
    p("gap_s", "Max gap", "s", 0.0, 60.0, 2.0),
    p("max_size", "Max group size", "images", 2.0, 25.0, 9.0),
    p("group", "Group number", "0 = none", 0.0, 999.0, 0.0),
    choice("exposure", "Exposure ratios", HDR_EXPOSURE_OPTIONS, 0),
    toggle("align", "Align frames", true),
    p("max_shift_pct", "Max shift", "% of long side", 0.0, 10.0, 3.0),
    p("deghost", "Deghost", "", 0.0, 1.0, 0.5),
    p("clip", "Clip level", "of white", 0.5, 1.0, 0.95),
];

const PANORAMA_GROUP_OPTIONS: &[&str] = &crate::stack::PANORAMA_GROUP_RULES;
const PANORAMA_PROJECTION_OPTIONS: &[&str] = &["Cylindrical", "Spherical", "Planar"];
const PANORAMA_BLEND_OPTIONS: &[&str] = &["Multiband", "Feather"];
const PANORAMA_FOCAL_OPTIONS: &[&str] = &["From metadata", "Estimate"];
const PANORAMA_PARAMS: &[ParamSpec] = &[
    choice("group_by", "Group by", PANORAMA_GROUP_OPTIONS, 0),
    p("gap_s", "Max gap", "s", 0.0, 120.0, 5.0),
    p("max_size", "Max group size", "images", 2.0, 25.0, 25.0),
    p("group", "Group number", "0 = none", 0.0, 999.0, 0.0),
    choice("projection", "Projection", PANORAMA_PROJECTION_OPTIONS, 0),
    choice("blend", "Blend", PANORAMA_BLEND_OPTIONS, 0),
    p("levels", "Blend levels", "", 2.0, 6.0, 5.0),
    toggle("exposure_comp", "Match exposure", true),
    toggle("crop", "Crop to content", true),
    choice("focal", "Focal length", PANORAMA_FOCAL_OPTIONS, 0),
    p("focal_mm_35", "Focal length (35 mm equiv.)", "mm, 0 = automatic", 0.0, 400.0, 0.0),
    toggle("focal_fixed", "Keep typed focal length fixed", false),
    p("work_px", "Feature resolution", "px", 600.0, 3000.0, 1200.0),
];

const SOURCE_PARAMS: &[ParamSpec] = &[toggle("subfolders", "Include subfolders", true), choice("order", "Order", &["File name", "Capture time"], 0)];
const MERGE_COLLISION_OPTIONS: &[&str] = &["Keep both", "First input wins", "Last input wins"];
const MERGE_PARAMS: &[ParamSpec] = &[choice("collision", "Same file name", MERGE_COLLISION_OPTIONS, 0)];

const LAYER_MODE_OPTIONS: &[&str] = &LAYER_MODES;

/// The settings of the node itself; every layer adds its own, see [`crate::layer::layer_key`].
const LAYER_PARAMS: &[ParamSpec] = &[choice("mode", "Mode", LAYER_MODE_OPTIONS, 0)];

/// What every layer input is. A Layer node has one such input per layer: use
/// [`Node::builtin_input_len`] for the count, not the length of this list.
const LAYER_INPUTS: &[InputSpec] = &[InputSpec { label: "Layer", ty: PortType::Images, required: false }];

const EXPORT_FORMAT_OPTIONS: &[&str] = &EXPORT_FORMATS;
const EXPORT_SIZE_OPTIONS: &[&str] = &EXPORT_SIZES;
const EXPORT_COLLISION_OPTIONS: &[&str] = &EXPORT_COLLISIONS;
const OUTPUT_SPACE_OPTIONS: &[&str] = &OUTPUT_SPACES;
const PNG_DEPTH_OPTIONS: &[&str] = &PNG_DEPTHS;
const TIFF_DEPTH_OPTIONS: &[&str] = &TIFF_DEPTHS;
const AVIF_DEPTH_OPTIONS: &[&str] = &AVIF_DEPTHS;
const EXR_DEPTH_OPTIONS: &[&str] = &EXR_DEPTHS;
/// In Controls order (rows are shown in this order; values are stored by name). Metadata is not an
/// Export setting: a Metadata Edit node in front of the Export decides what is written (graph 11
/// removed the old `meta_*` switches, see `migrate`). Each format with more than one depth has its
/// own Bit depth choice (only the current format's is shown), so switching formats keeps them.
const EXPORT_PARAMS: &[ParamSpec] = &[
    choice("format", "Format", EXPORT_FORMAT_OPTIONS, 0),
    choice("png_depth", "Bit depth", PNG_DEPTH_OPTIONS, 0),
    choice("tiff_depth", "Bit depth", TIFF_DEPTH_OPTIONS, 0),
    choice("avif_depth", "Bit depth", AVIF_DEPTH_OPTIONS, 0),
    choice("exr_depth", "Bit depth", EXR_DEPTH_OPTIONS, 1),
    toggle("raw_values", "Raw values (no colour conversion)", false),
    p("quality", "Quality", "", 1.0, 100.0, 92.0),
    toggle("webp_lossless", "WebP lossless", false),
    choice("size", "Size", EXPORT_SIZE_OPTIONS, 0),
    plog("long_edge", "Long edge", "px", EXPORT_PX_MIN as f32, EXPORT_PX_MAX as f32, 2048.0),
    plog("percent", "Percent", "%", 1.0, EXPORT_PERCENT_MAX, 100.0),
    plog("short_edge", "Short edge", "px", EXPORT_PX_MIN as f32, EXPORT_PX_MAX as f32, 2048.0),
    plog("width", "Width", "px", EXPORT_PX_MIN as f32, EXPORT_PX_MAX as f32, 3000.0),
    plog("height", "Height", "px", EXPORT_PX_MIN as f32, EXPORT_PX_MAX as f32, 2000.0),
    plog("fit_width", "Max width", "px", EXPORT_PX_MIN as f32, EXPORT_PX_MAX as f32, 3840.0),
    plog("fit_height", "Max height", "px", EXPORT_PX_MIN as f32, EXPORT_PX_MAX as f32, 2160.0),
    plog("megapixels", "Megapixels", "MP", EXPORT_MP_MIN, EXPORT_MP_MAX, 12.0),
    toggle("enlarge", "Allow enlarging", false),
    choice("color_space", "Colour space", OUTPUT_SPACE_OPTIONS, 0),
    toggle("profile", "Embed colour profile", true),
    choice("collision", "If the file exists", EXPORT_COLLISION_OPTIONS, 0),
];
/// How the picture meets the camera frame when the aspect ratios differ.
pub const VCAM_FIT_OPTIONS: &[&str] = &["Fit (bars)", "Fill (crop)"];
const VIRTUAL_WEBCAM_PARAMS: &[ParamSpec] = &[
    choice("fit", "Fit", VCAM_FIT_OPTIONS, 0),
    toggle("mirror", "Mirror", false),
];
const DRAW_PARAMS: &[ParamSpec] = &[
    p("width", "Width", "px", 1.0, 8192.0, 1024.0),
    p("height", "Height", "px", 1.0, 8192.0, 1024.0),
    // Appended (#163): "Mask" keeps every older Draw exactly as it was.
    choice("paint", "Paint", DRAW_PAINT_OPTIONS, 0),
];
/// Displace: how the map is read, see `rawgraph_fx::displace`.
pub const DISPLACE_MODES: &[&str] = &["Offset (RG)", "Direction (hue)"];
pub const DISPLACE_EDGES: &[&str] = &["Clamp", "Mirror", "Transparent"];
pub const DISPLACE_INTERPOLATION: &[&str] = &["Bilinear", "Bicubic"];
const DISPLACE_PARAMS: &[ParamSpec] = &[
    choice("mode", "Mode", DISPLACE_MODES, 0),
    // The distance a map value of 1.0 moves the picture, relative to the long edge so previews match.
    p("amount", "Amount", "\u{2030} of long edge", 0.0, 500.0, 100.0),
    choice("edges", "Edges", DISPLACE_EDGES, 0),
    choice("interpolation", "Interpolation", DISPLACE_INTERPOLATION, 0),
];
const DISPLACE_INPUTS: &[InputSpec] = &[
    InputSpec { label: "Image", ty: PortType::Images, required: true },
    InputSpec { label: "Map", ty: PortType::Images, required: false },
];
/// Spot Removal has no parameter rows: the tool settings (mode, size, feather, opacity of new spots) live in
/// the viewer tool and the card, the spots in the node data.
const SPLIT_MISSING_OPTIONS: &[&str] = &["Unmatched", "Exclude"];
const METADATA_SPLIT_PARAMS: &[ParamSpec] = &[
    choice("measure", "Key", MEASURE_OPTIONS, 0),
    choice("missing", "Missing metadata", SPLIT_MISSING_OPTIONS, 0),
    // Text keys only (appended): how the text of each range is tested.
    choice("keyword_op", "Text test", KEYWORD_OP_OPTIONS, 0),
    // Content keys only (appended, #143): the picture the values are measured on.
    choice("measure_on", "Measure on", MEASURE_ON_OPTIONS, 0),
];

/// ASC-CDL style parameters derived from a ColorWheels node for one image.
/// Meaning: `out = (in * slope + offset) ^ power` for positive values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CdlParams {
    pub slope: [f32; 3],
    pub offset: [f32; 3],
    pub power: [f32; 3],
}

impl CdlParams {
    /// Leaves every value unchanged.
    pub const IDENTITY: CdlParams = CdlParams { slope: [1.0; 3], offset: [0.0; 3], power: [1.0; 3] };

    /// True if the parameters change nothing (exactly the identity).
    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }
}

/// CDL parameters of a ColorWheels node for `image`: per channel `c`,
/// slope = 2^(gain + gain_c), offset = 0.18 * (lift + lift_c) and
/// power = 2^-(gamma + gamma_c), so a positive gamma brightens the mid-tones.
/// Other node kinds give the identity.
pub fn cdl_params(node: &Node, image: ImageId) -> CdlParams {
    if node.kind != NodeKind::ColorWheels {
        return CdlParams::IDENTITY;
    }
    let mut out = CdlParams::IDENTITY;
    for (c, suffix) in ["r", "g", "b"].iter().enumerate() {
        let get = |base: &str| node.param(base, image) + node.param(&format!("{base}_{suffix}"), image);
        out.slope[c] = get("gain").exp2();
        out.offset[c] = 0.18 * get("lift");
        out.power[c] = (-get("gamma")).exp2();
    }
    out
}

/// Factor applied to the Noise Reduction strength when `iso_adaptive` is on:
/// `sqrt(iso / 2500)` clamped to 0.25..=2.5 (the strengths are tuned at ISO
/// 2500). Unknown or non-positive ISO gives 1.0.
pub fn iso_noise_scale(iso: Option<f32>) -> f32 {
    match iso {
        Some(v) if v.is_finite() && v > 0.0 => (v / 2500.0).sqrt().clamp(0.25, 2.5),
        _ => 1.0,
    }
}

/// The identity curve, the default of a Curve node: (0,0) and (1,1).
pub fn default_curve() -> NodeData {
    NodeData::Curve(vec![[0.0, 0.0], [1.0, 1.0]])
}

/// The identity curve of a channel: `[[0,0],[1,1]]` for Luminance, Red, Green
/// and Blue (0..=3), `[[0,0.5],[1,0.5]]` for the three hue/saturation channels
/// (4..=6). Channels above 6 give the first form.
pub fn neutral_curve(channel: u8) -> Vec<[f32; 2]> {
    if (4..=6).contains(&channel) {
        vec![[0.0, 0.5], [1.0, 0.5]]
    } else {
        vec![[0.0, 0.0], [1.0, 1.0]]
    }
}

/// One curve of a Curves node: the channel (index in [`CURVE_CHANNELS`]) and its points.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurveEntry {
    pub channel: u8,
    pub points: Vec<[f32; 2]>,
}

/// The curves a Curves node applies to `image`, in application order
/// (channels 0, 1, 2, 3, 5, 6, 4). A legacy single `Curve` becomes one entry
/// on the channel of the `channel` parameter; a `CurveSet` gives its entries.
/// Entries equal to their neutral curve are dropped; no data (or another node
/// kind) gives an empty list.
pub fn curve_set(node: &Node, image: ImageId) -> Vec<CurveEntry> {
    if node.kind != NodeKind::PointCurve {
        return Vec::new();
    }
    let mut entries: Vec<CurveEntry> = match node.data(image) {
        Some(NodeData::Curve(points)) => {
            let channel = node.choice("channel", image).min(CURVE_CHANNEL_COUNT - 1) as u8;
            vec![CurveEntry { channel, points: points.clone() }]
        }
        Some(NodeData::CurveSet(entries)) => entries.clone(),
        _ => Vec::new(),
    };
    entries.retain(|e| (e.channel as usize) < CURVE_CHANNEL_COUNT && e.points != neutral_curve(e.channel));
    entries.sort_by_key(|e| CURVE_APPLY_ORDER.iter().position(|c| *c == e.channel).unwrap_or(usize::MAX));
    entries
}

/// Stable identity of the picture a generated or live source node (no photo behind it) produces.
pub fn generated_image(node: NodeId) -> ImageId { ImageId(u64::MAX - node.0) }

impl NodeKind {
    pub const ALL: [NodeKind; 39] = [
        NodeKind::Source,
        NodeKind::Exposure,

        NodeKind::Blur,
        NodeKind::Output,
        NodeKind::Contrast,
        NodeKind::NoiseReduction,
        NodeKind::Merge,
        NodeKind::Develop,
        NodeKind::DevelopTone,
        NodeKind::HueSaturation,
        NodeKind::Sharpen,
        NodeKind::BlackWhite,
        NodeKind::LensManual,
        NodeKind::Transform,

        NodeKind::PointCurve,
        NodeKind::Draw,
        NodeKind::MetadataSplit,
        NodeKind::ColorWheels,
        NodeKind::Clarity,
        NodeKind::Layer,
        NodeKind::Export,
        NodeKind::PixelSort,
        NodeKind::NormalMap,
        NodeKind::DepthMap,
        NodeKind::Generator,
        NodeKind::Lut,
        NodeKind::HdrMerge,
        NodeKind::Panorama,
        NodeKind::ColourRange,
        NodeKind::LiveCapture,
        NodeKind::VirtualWebcam,
        NodeKind::Dehaze,
        NodeKind::Stabilize,
        NodeKind::Timelapse,
        NodeKind::Metadata,
        NodeKind::Defringe,
        NodeKind::AiMask,
        NodeKind::SpotRemoval,
        NodeKind::Displace,
    ];

    /// A folder source: Source with a folder choice and "Include subfolders" option.
    pub fn is_source(self) -> bool {
        matches!(self, NodeKind::Source)
    }

    /// Menu group of this kind.
    pub fn category(self) -> &'static str {
        match self {
            NodeKind::Source | NodeKind::LiveCapture | NodeKind::Output | NodeKind::Export | NodeKind::VirtualWebcam | NodeKind::Metadata => "Input/Output",
            NodeKind::Develop => "Develop",
            NodeKind::Exposure
            | NodeKind::DevelopTone
            | NodeKind::Contrast
            | NodeKind::PointCurve => "Tone",
            NodeKind::HueSaturation | NodeKind::BlackWhite => "Colour",
            NodeKind::ColorWheels | NodeKind::Lut => "Colour",
            NodeKind::NoiseReduction | NodeKind::Sharpen | NodeKind::Blur | NodeKind::Clarity | NodeKind::Dehaze => "Detail",
            NodeKind::Transform | NodeKind::LensManual | NodeKind::Stabilize | NodeKind::Displace => "Geometry",
            NodeKind::PixelSort => "Effects",
            NodeKind::Merge | NodeKind::MetadataSplit | NodeKind::Layer | NodeKind::HdrMerge | NodeKind::Panorama | NodeKind::Timelapse => "Collection",
            NodeKind::Draw | NodeKind::DepthMap | NodeKind::NormalMap | NodeKind::Generator | NodeKind::ColourRange | NodeKind::AiMask => "Generators",
            NodeKind::Group => "Structure",
            NodeKind::Defringe => "Detail",
            NodeKind::SpotRemoval => "Detail",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            NodeKind::Source => "Source",
            NodeKind::Exposure => "Exposure",

            NodeKind::Blur => "Filter",
            NodeKind::Output => "Output",
            NodeKind::Contrast => "Contrast",
            NodeKind::NoiseReduction => "Noise Reduction",
            NodeKind::Merge => "Merge",
            NodeKind::Develop => "White Balance",
            NodeKind::DevelopTone => "Tone",
            NodeKind::HueSaturation => "Colour",
            NodeKind::Sharpen => "Sharpen",
            NodeKind::BlackWhite => "Black & White",
            NodeKind::LensManual => "Lens Correction",
            NodeKind::Transform => "Crop / Rotate",

            NodeKind::PointCurve => "Curves",
            NodeKind::Draw => "Draw",
            NodeKind::MetadataSplit => "Metadata Filter",
            NodeKind::ColorWheels => "Lift / Gamma / Gain",
            NodeKind::Clarity => "Clarity / Texture",
            NodeKind::Layer => "Layer",
            NodeKind::Export => "Export",
            NodeKind::PixelSort => "Pixel Sort",
            NodeKind::NormalMap => "Normal Map",
            NodeKind::DepthMap => "Depth Map",
            NodeKind::Generator => "Generator",
            NodeKind::Lut => "LUT",
            NodeKind::HdrMerge => "HDR Merge",
            NodeKind::Group => "Group",
            NodeKind::Panorama => "Panorama",
            NodeKind::ColourRange => "Colour Range",
            NodeKind::LiveCapture => "Live Capture",
            NodeKind::VirtualWebcam => "Virtual Webcam",
            NodeKind::Dehaze => "Dehaze",
            NodeKind::Stabilize => "Stabilize",
            NodeKind::Timelapse => "Timelapse",
            NodeKind::Metadata => "Metadata Edit",
            NodeKind::Defringe => "Defringe",
            NodeKind::AiMask => "AI Mask",
            NodeKind::SpotRemoval => "Spot Removal",
            NodeKind::Displace => "Displace",
        }
    }

    pub fn params(self) -> &'static [ParamSpec] {
        match self {
            NodeKind::Output => &[],
            NodeKind::Source => SOURCE_PARAMS,
            NodeKind::Merge => MERGE_PARAMS,
            NodeKind::Layer => LAYER_PARAMS,
            NodeKind::Export => EXPORT_PARAMS,
            NodeKind::VirtualWebcam => VIRTUAL_WEBCAM_PARAMS,
            NodeKind::Exposure => EXPOSURE_PARAMS,

            NodeKind::Blur => BLUR_PARAMS,
            NodeKind::Contrast => CONTRAST_PARAMS,
            NodeKind::NoiseReduction => NOISE_REDUCTION_PARAMS,
            NodeKind::Develop => DEVELOP_PARAMS,
            NodeKind::DevelopTone => DEVELOP_TONE_PARAMS,
            NodeKind::HueSaturation => HUE_SATURATION_PARAMS,
            NodeKind::Sharpen => SHARPEN_PARAMS,
            NodeKind::BlackWhite => BLACK_WHITE_PARAMS,
            NodeKind::LensManual => LENS_MANUAL_PARAMS,
            NodeKind::Transform => TRANSFORM_PARAMS,

            NodeKind::PointCurve => POINT_CURVE_PARAMS,
            NodeKind::Draw => DRAW_PARAMS,
            NodeKind::MetadataSplit => METADATA_SPLIT_PARAMS,
            NodeKind::ColorWheels => COLOR_WHEELS_PARAMS,
            NodeKind::Clarity => CLARITY_PARAMS,
            NodeKind::Dehaze => DEHAZE_PARAMS,
            NodeKind::PixelSort => PIXEL_SORT_PARAMS,
            NodeKind::Stabilize => STABILIZE_PARAMS,
            NodeKind::NormalMap => NORMALS_PARAMS,
            NodeKind::DepthMap | NodeKind::Group | NodeKind::LiveCapture | NodeKind::Timelapse | NodeKind::Metadata => &[],
            NodeKind::Generator => GENERATOR_PARAMS,
            NodeKind::Lut => LUT_PARAMS,
            NodeKind::HdrMerge => HDR_MERGE_PARAMS,
            NodeKind::Panorama => PANORAMA_PARAMS,
            NodeKind::ColourRange => COLOUR_RANGE_PARAMS,
            NodeKind::Defringe => DEFRINGE_PARAMS,
            NodeKind::AiMask => AI_MASK_PARAMS,
            NodeKind::SpotRemoval => &[],
            NodeKind::Displace => DISPLACE_PARAMS,
        }
    }

    pub fn inputs(self) -> &'static [InputSpec] {
        match self {
            NodeKind::Source | NodeKind::Group | NodeKind::LiveCapture => &[],
            NodeKind::Generator | NodeKind::Draw => OPTIONAL_IMAGE_INPUTS,
            NodeKind::Merge => MERGE_INPUTS,
            NodeKind::Layer => LAYER_INPUTS,
            NodeKind::Displace => DISPLACE_INPUTS,
            _ => IMAGE_INPUTS,
        }
    }

    /// All output ports: none for Output and Export, one for most kinds, seven for Split by Metadata.
    pub fn outputs(self) -> &'static [OutputSpec] {
        match self {
            NodeKind::Output | NodeKind::Export | NodeKind::VirtualWebcam | NodeKind::Group => NO_OUTPUTS,
            NodeKind::MetadataSplit => SPLIT_OUTPUTS,
            _ => IMAGE_OUTPUTS,
        }
    }

    /// Type of the first output port (`None` for Output).
    pub fn output(self) -> Option<PortType> {
        self.outputs().first().map(|o| o.ty)
    }

    /// Kind of structured data this node stores besides its numeric parameters
    /// (the first of [`NodeKind::data_kinds`]).
    pub fn data_kind(self) -> Option<DataKind> {
        self.data_kinds().first().copied()
    }

    /// Every kind of structured data this node accepts. Curves take the legacy
    /// single `Curve` and the `CurveSet`.
    pub fn data_kinds(self) -> &'static [DataKind] {
        match self {
            NodeKind::PointCurve => &[DataKind::Curve, DataKind::CurveSet],
            NodeKind::Generator => &[DataKind::GradientRamp],
            NodeKind::Draw => &[DataKind::Strokes],
            NodeKind::MetadataSplit => &[DataKind::Ranges],
            NodeKind::Source => &[DataKind::Folder],
            NodeKind::Timelapse => &[DataKind::Timelapse],
            NodeKind::Export => &[DataKind::Export],
            NodeKind::Lut => &[DataKind::LutFile],
            NodeKind::Stabilize => &[DataKind::Tracking],
            NodeKind::Metadata => &[DataKind::MetaEdits],
            NodeKind::SpotRemoval => &[DataKind::Spots],
            _ => &[],
        }
    }

    /// Spec of a parameter of this kind. For a Layer that includes the parameters of any layer
    /// number; use [`Node::param_spec`] to ask about the layers a node really has.
    pub fn param_spec(self, name: &str) -> Option<&'static ParamSpec> {
        self.params().iter().find(|s| s.name == name).or_else(|| if self == NodeKind::Layer { layer_param_spec(name) } else { None })
    }
}

/// One brush stroke of a Draw. Points are normalised image coordinates
/// (0..1 in x and y, may slightly exceed), `radius` is a fraction of the long
/// edge (0.0005..0.5), `hardness` and `flow` are 0..1.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BrushStroke {
    pub points: StrokePoints,
    pub radius: f32,
    pub hardness: f32,
    pub flow: f32,
    pub erase: bool,
    /// Displacement paint only: the liquify tool (`BRUSH_TOOL_*`). 0 = Push, so files written before
    /// the tools existed (and every Mask stroke) load with it and never write it.
    #[serde(default, skip_serializing_if = "is_zero_tool")]
    pub tool: u8,
    /// Colour paint only: linear ACEScg RGB and opacity (straight alpha). `None` = opaque white, which
    /// is also what a stroke from an older file gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<[f32; 4]>,
}

fn is_zero_tool(t: &u8) -> bool {
    *t == 0
}

/// Liquify tools of a Displacement stroke (`BrushStroke::tool`). Push follows the stroke direction.
pub const BRUSH_TOOL_PUSH: u8 = 0;
/// Rotates the content under the brush clockwise (on screen) at every point of the stroke.
pub const BRUSH_TOOL_TWIRL_CW: u8 = 1;
pub const BRUSH_TOOL_TWIRL_CCW: u8 = 2;
/// Moves the content away from the brush centre (magnifies it).
pub const BRUSH_TOOL_BLOAT: u8 = 3;
/// Moves the content towards the brush centre (shrinks it).
pub const BRUSH_TOOL_PUCKER: u8 = 4;
/// Scales the displacement under the brush towards 0.
pub const BRUSH_TOOL_RECONSTRUCT: u8 = 5;
/// Number of liquify tools (valid `tool` values are `0..BRUSH_TOOL_COUNT`).
pub const BRUSH_TOOL_COUNT: u8 = 6;
/// Labels of the liquify tools, in the order of the `BRUSH_TOOL_*` values.
pub const BRUSH_TOOL_LABELS: &[&str] = &["Push", "Twirl clockwise", "Twirl counter-clockwise", "Bloat", "Pucker", "Reconstruct"];

/// What a Draw node paints (the `paint` choice): a grey mask (default, the original behaviour), a
/// full-colour layer or a displacement field for the Displace node.
pub const DRAW_PAINT_OPTIONS: &[&str] = &["Mask", "Colour", "Displacement"];
pub const DRAW_PAINT_MASK: usize = 0;
pub const DRAW_PAINT_COLOUR: usize = 1;
pub const DRAW_PAINT_DISPLACEMENT: usize = 2;
/// Displacement values of a Draw field are in units of this fraction of the long edge: a field value of
/// 1.0 moves content by 10 % of the long edge when the Displace node's Amount is 100 per mille (its default).
pub const DISPLACE_FIELD_UNIT: f32 = 0.1;

/// The points of one brush stroke, reference counted: cloning a stroke (an undo snapshot of a
/// Draw node with thousands of strokes) shares the points instead of copying them; a write
/// through `DerefMut` copies them first when they are shared. Serialises as a plain list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StrokePoints(Arc<Vec<[f32; 2]>>);

impl StrokePoints {
    /// Address of the shared allocation (undo history accounting, tests).
    pub fn identity(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }
}

impl std::ops::Deref for StrokePoints {
    type Target = Vec<[f32; 2]>;
    fn deref(&self) -> &Vec<[f32; 2]> {
        &self.0
    }
}

impl std::ops::DerefMut for StrokePoints {
    fn deref_mut(&mut self) -> &mut Vec<[f32; 2]> {
        Arc::make_mut(&mut self.0)
    }
}

impl<'a> IntoIterator for &'a StrokePoints {
    type Item = &'a [f32; 2];
    type IntoIter = std::slice::Iter<'a, [f32; 2]>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl From<Vec<[f32; 2]>> for StrokePoints {
    fn from(v: Vec<[f32; 2]>) -> Self {
        Self(Arc::new(v))
    }
}

impl FromIterator<[f32; 2]> for StrokePoints {
    fn from_iter<I: IntoIterator<Item = [f32; 2]>>(iter: I) -> Self {
        Self::from(iter.into_iter().collect::<Vec<_>>())
    }
}

impl Serialize for StrokePoints {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.as_slice().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for StrokePoints {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<[f32; 2]>::deserialize(deserializer).map(Self::from)
    }
}

/// One range of a Metadata Filter. What it tests depends on the key of the node (see [`KeyKind`](crate::capture::KeyKind)):
/// Number `min..=max`; Text the `name` is the text to look for; Choice the set `choices` of option indices;
/// DateTime `from..=to` in Unix milliseconds of the camera-local time (`None` = open end); TimeOfDay
/// `from..=to` in minutes since midnight, wrapping past midnight when `from > to`. The `name` also labels
/// the output port of the range. Files written before the new keys hold only `name`, `min` and `max`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NamedRange {
    pub name: String,
    pub min: f32,
    pub max: f32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<i64>,
}

impl NamedRange {
    /// A numeric range `min..=max`.
    pub fn number(name: impl Into<String>, min: f32, max: f32) -> Self {
        Self { name: name.into(), min, max, ..Default::default() }
    }
}

/// Most option indices of a Choice range (the longest list has 9 entries).
pub const MAX_CHOICE_INDEX: u8 = 31;

/// Structured per-node data beyond numeric parameters. Follows the same
/// All/Individual semantics as parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum NodeData {
    GradientRamp(crate::generator::GradientRamp),
    /// (input, output) points on the perceptual axis, x strictly increasing.
    Curve(Vec<[f32; 2]>),
    Strokes(Vec<BrushStroke>),
    Ranges(Vec<NamedRange>),
    /// Source: absolute directory the images must lie in; "" = every image.
    Folder(String),
    /// Source with single-image picks: the folder (as `Folder`), the images of it left out
    /// (normalised paths, see `capture::normalize_path`) and extra files added by path. Written
    /// only when `excluded` or `extra` is non-empty; a plain `Folder` stays `Folder`, so projects
    /// that never use picks are byte-identical and older builds still read them. With
    /// `folder == ""` and a non-empty `extra` the Source is exactly those files.
    SourceSet {
        folder: String,
        #[serde(default)]
        excluded: BTreeSet<String>,
        #[serde(default)]
        extra: Vec<String>,
    },
    /// Curves: several curves, one per channel.
    CurveSet(Vec<CurveEntry>),
    /// Export: folder, file name template and text metadata.
    Export(ExportText),
    /// LUT: absolute path of the `.cube` file; "" = none chosen.
    LutFile(String),
    /// Metadata Filter with the Keyword measure: the text to look for.
    Keyword(String),
    /// Stabilize: tracking points and guide lines (normalised image coordinates).
    Tracking(crate::tracking::TrackSet),
    /// Timelapse: keyframes, interpolation, reference area, Holy Grail / deflicker settings and offsets.
    Timelapse(TimelapseData),
    /// Metadata: the per-field edits (exclude / set) applied to the metadata of the image.
    MetaEdits(crate::metadata_edit::MetaEdits),
    /// Spot Removal: the heal / clone spots of the image.
    Spots(Vec<Spot>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataKind {
    MetaEdits,
    GradientRamp,
    Curve,
    Strokes,
    Ranges,
    Folder,
    CurveSet,
    Export,
    LutFile,
    Keyword,
    Tracking,
    Timelapse,
    Spots,
}

/// Source data as (folder, excluded files, extra files); `None` excluded = plain folder data.
pub type SourceParts<'a> = (&'a str, Option<&'a BTreeSet<String>>, &'a [String]);

impl NodeData {
    pub fn kind(&self) -> DataKind {
        match self {
            NodeData::GradientRamp(_) => DataKind::GradientRamp,
            NodeData::Curve(_) => DataKind::Curve,
            NodeData::Strokes(_) => DataKind::Strokes,
            NodeData::Ranges(_) => DataKind::Ranges,
            NodeData::Folder(_) | NodeData::SourceSet { .. } => DataKind::Folder,
            NodeData::CurveSet(_) => DataKind::CurveSet,
            NodeData::Export(_) => DataKind::Export,
            NodeData::LutFile(_) => DataKind::LutFile,
            NodeData::Keyword(_) => DataKind::Keyword,
            NodeData::Tracking(_) => DataKind::Tracking,
            NodeData::Timelapse(_) => DataKind::Timelapse,
            NodeData::MetaEdits(_) => DataKind::MetaEdits,
            NodeData::Spots(_) => DataKind::Spots,
        }
    }

    /// Builds Source data: a plain `Folder` when nothing is excluded or added (the old form,
    /// byte-identical in files), otherwise a `SourceSet`.
    pub fn source(folder: String, excluded: BTreeSet<String>, extra: Vec<String>) -> NodeData {
        if excluded.is_empty() && extra.is_empty() {
            NodeData::Folder(folder)
        } else {
            NodeData::SourceSet { folder, excluded, extra }
        }
    }

    /// Source data read as (folder, excluded, extra); `Folder` is a set without picks.
    pub fn source_parts(&self) -> Option<SourceParts<'_>> {
        match self {
            NodeData::Folder(f) => Some((f.as_str(), None, &[])),
            NodeData::SourceSet { folder, excluded, extra } => Some((folder.as_str(), Some(excluded), extra.as_slice())),
            _ => None,
        }
    }

    /// The folder of Source data (`""` = none), whichever form it has.
    pub fn source_folder_str(&self) -> Option<&str> {
        self.source_parts().map(|p| p.0)
    }

    /// Source data with its folder replaced; excluded and extra stay.
    pub fn with_source_folder(&self, folder: String) -> NodeData {
        match self.source_parts() {
            Some((_, ex, extra)) => NodeData::source(folder, ex.cloned().unwrap_or_default(), extra.to_vec()),
            None => NodeData::Folder(folder),
        }
    }
}

/// Most extra files / exclusions one Source holds.
pub const MAX_SOURCE_PICKS: usize = 100_000;

/// Clamps brush parameters into their ranges (non-finite values stay and fail validation).
fn clamp_data(data: &mut NodeData) {
    if let NodeData::Timelapse(t) = data {
        t.clamp();
    }
    if let NodeData::Spots(spots) = data {
        spots::clamp_spots(spots);
    }
    if let NodeData::Strokes(strokes) = data {
        for s in strokes {
            s.radius = s.radius.clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
            s.hardness = s.hardness.clamp(0.0, 1.0);
            s.flow = s.flow.clamp(0.0, 1.0);
            s.tool = s.tool.min(BRUSH_TOOL_COUNT - 1);
            if let Some(c) = &mut s.colour {
                c[3] = c[3].clamp(0.0, 1.0);
            }
        }
    }
}

/// Checks `data` against the limits of the node kind.
fn validate_data(kind: NodeKind, data: &NodeData) -> Result<(), String> {
    match kind.data_kinds().first() {
        None => return Err(format!("{} takes no data", kind.label())),
        Some(first) if !kind.data_kinds().contains(&data.kind()) => {
            return Err(format!("{} takes {:?} data but got {:?}", kind.label(), first, data.kind()));
        }
        Some(_) => {}
    }
    match data {
        NodeData::GradientRamp(ramp) => ramp.validate().map_err(str::to_owned)?,
        NodeData::Curve(points) => validate_curve_points(points)?,
        NodeData::CurveSet(entries) => {
            if entries.len() > CURVE_CHANNEL_COUNT {
                return Err(format!("{} curves exceed the limit of {CURVE_CHANNEL_COUNT}", entries.len()));
            }
            for (i, e) in entries.iter().enumerate() {
                if e.channel as usize >= CURVE_CHANNEL_COUNT {
                    return Err(format!("curve channel {} does not exist", e.channel));
                }
                if entries[..i].iter().any(|o| o.channel == e.channel) {
                    return Err(format!("curve channel {} is used twice", e.channel));
                }
                validate_curve_points(&e.points)?;
            }
        }
        NodeData::Folder(path) => validate_text("folder", path)?,
        NodeData::SourceSet { folder, excluded, extra } => {
            validate_text("folder", folder)?;
            if excluded.len() > MAX_SOURCE_PICKS || extra.len() > MAX_SOURCE_PICKS {
                return Err("too many picks in one Source".to_owned());
            }
            for p in excluded.iter().chain(extra.iter()) {
                validate_text("file path", p)?;
            }
        }
        NodeData::LutFile(path) => validate_text("LUT file", path)?,
        NodeData::Keyword(text) => validate_text("keyword", text)?,
        NodeData::Tracking(t) => t.validate()?,
        NodeData::Timelapse(t) => t.validate()?,
        NodeData::MetaEdits(m) => m.validate()?,
        NodeData::Spots(spots) => spots::validate_spots(spots)?,
        NodeData::Export(t) => {
            validate_text("output folder", &t.out_dir)?;
            validate_text("name template", &t.name_template)?;
            validate_text("artist", &t.artist)?;
            validate_text("copyright", &t.copyright)?;
            validate_text("description", &t.description)?;
        }
        NodeData::Strokes(strokes) => {
            if strokes.len() > MAX_STROKES {
                return Err(format!("{} strokes exceed the limit of {MAX_STROKES}", strokes.len()));
            }
            for (i, s) in strokes.iter().enumerate() {
                if s.points.len() > MAX_STROKE_POINTS {
                    return Err(format!("stroke {i} has {} points, the limit is {MAX_STROKE_POINTS}", s.points.len()));
                }
                if !s.points.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
                    return Err(format!("stroke {i} has a non-finite point"));
                }
                let ok = |v: f32, lo: f32, hi: f32| v.is_finite() && (lo..=hi).contains(&v);
                if !ok(s.radius, BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX) {
                    return Err(format!("stroke {i} radius {} is outside {BRUSH_RADIUS_MIN}..{BRUSH_RADIUS_MAX}", s.radius));
                }
                if !ok(s.hardness, 0.0, 1.0) || !ok(s.flow, 0.0, 1.0) {
                    return Err(format!("stroke {i} hardness or flow is outside 0..1"));
                }
                if s.tool >= BRUSH_TOOL_COUNT {
                    return Err(format!("stroke {i} has the unknown brush tool {}", s.tool));
                }
                if let Some(c) = s.colour {
                    // Colour may exceed 1 (scene-linear); opacity is 0..1.
                    if !c.iter().all(|v| v.is_finite()) || !(0.0..=1.0).contains(&c[3]) || c[..3].iter().any(|v| v.abs() > 1000.0) {
                        return Err(format!("stroke {i} has an invalid colour"));
                    }
                }
            }
        }
        NodeData::Ranges(ranges) => {
            if ranges.len() > MAX_RANGES {
                return Err(format!("{} ranges exceed the limit of {MAX_RANGES}", ranges.len()));
            }
            for (i, r) in ranges.iter().enumerate() {
                let n = r.name.chars().count();
                if n > MAX_RANGE_NAME_CHARS {
                    return Err(format!("range {i}: the name must have at most {MAX_RANGE_NAME_CHARS} characters"));
                }
                if !r.min.is_finite() || !r.max.is_finite() {
                    return Err(format!("range \"{}\": min and max must be finite", r.name));
                }
                if r.choices.len() > usize::from(MAX_CHOICE_INDEX) + 1 || r.choices.iter().any(|c| *c > MAX_CHOICE_INDEX) {
                    return Err(format!("range \"{}\": option index above {MAX_CHOICE_INDEX}", r.name));
                }
                if r.from.is_some_and(|v| v.unsigned_abs() > MAX_RANGE_TIME) || r.to.is_some_and(|v| v.unsigned_abs() > MAX_RANGE_TIME) {
                    return Err(format!("range \"{}\": time out of range", r.name));
                }
                if !r.name.is_empty() && ranges[..i].iter().any(|o| o.name == r.name) {
                    return Err(format!("range name \"{}\" is used twice", r.name));
                }
            }
        }
    }
    Ok(())
}

fn validate_curve_points(points: &[[f32; 2]]) -> Result<(), String> {
    if !(MIN_CURVE_POINTS..=MAX_CURVE_POINTS).contains(&points.len()) {
        return Err(format!("curve has {} points, expected {MIN_CURVE_POINTS}..={MAX_CURVE_POINTS}", points.len()));
    }
    for p in points {
        if !p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) {
            return Err(format!("curve point {p:?} is not finite or outside 0..1"));
        }
    }
    if points.windows(2).any(|w| w[0][0] >= w[1][0]) {
        return Err("curve x values must be strictly increasing".to_owned());
    }
    Ok(())
}

/// Text limits of the folder and Export fields: at most 1024 characters, no NUL.
fn validate_text(what: &str, text: &str) -> Result<(), String> {
    if text.chars().count() > MAX_EXPORT_TEXT_CHARS {
        return Err(format!("{what} is longer than {MAX_EXPORT_TEXT_CHARS} characters"));
    }
    if text.contains('\0') {
        return Err(format!("{what} contains a NUL character"));
    }
    Ok(())
}

fn is_zero(v: &usize) -> bool {
    *v == 0
}

/// An exposed image control input. These are not
/// collection inputs. Indices are stable slots, never reused after removal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExposedInput {
    pub parameter: String,
    pub ty: PortType,
}

/// An additional output alias, routed to an existing built-in output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExposedOutput {
    pub label: String,
    pub source_port: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: NodeId,
    pub kind: NodeKind,
    /// User-defined title; groups use their group label instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub mode: Mode,
    /// Whether this processing node passes its image input through unchanged.
    #[serde(default)]
    pub bypassed: bool,
    /// Values used in All mode and inherited by images without their own value.
    all: BTreeMap<String, f32>,
    /// Values keyed by image identity. Kept when the node is switched back to
    /// All mode, so toggling the mode never discards edits.
    individual: BTreeMap<ImageId, BTreeMap<String, f32>>,
    /// Structured data used in All mode and inherited by images without their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<NodeData>,
    /// Structured data keyed by image identity; kept across mode switches like `individual`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    individual_data: BTreeMap<ImageId, NodeData>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    exposed_inputs: Vec<Option<ExposedInput>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    exposed_outputs: Vec<Option<ExposedOutput>>,
    /// Position in the graph editor.
    pub pos: [f32; 2],
    /// The definition of a [`NodeKind::Group`] node; `None` for every other kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<GroupDef>,
    /// The layers of a [`NodeKind::Layer`] node, bottom first; the position in this list is the
    /// input port. Empty for every other kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    layers: Vec<LayerId>,
    /// The identity the next added layer gets (identities are never reused).
    #[serde(default, skip_serializing_if = "is_zero_layer")]
    next_layer: LayerId,
}

fn is_zero_layer(v: &LayerId) -> bool {
    *v == 0
}

impl Node {
    /// User-facing title, including the existing group label.
    pub fn display_name(&self) -> &str {
        self.group.as_ref().map(|g| g.label.as_str()).or(self.name.as_deref()).unwrap_or_else(|| self.kind.label())
    }

    /// Every node can be bypassed. A bypassed node passes its first image input to every output
    /// unchanged; a node without an image input (Source, an unconnected generator) is muted and
    /// outputs nothing, and so is a bypassed Export (it writes nothing). A Group is bypassed through
    /// the nodes inside it.
    pub fn is_bypassed(&self) -> bool { self.bypassed && self.kind != NodeKind::Group }
    /// The group definition of a Group node.
    pub fn group(&self) -> Option<&GroupDef> { self.group.as_ref() }
    /// Number of input ports of the box (built-in, exposed and group ports).
    pub fn input_len(&self) -> usize {
        match &self.group { Some(g) => g.inputs.len(), None => self.builtin_input_len() + self.exposed_inputs.len() }
    }
    /// Number of output ports of the box (built-in, exposed and group ports).
    pub fn output_len(&self) -> usize {
        match &self.group { Some(g) => g.outputs.len(), None => self.kind.outputs().len() + self.exposed_outputs.len() }
    }

    /// The layers of a Layer node, bottom first (empty for other nodes). Input port `i` belongs to
    /// the layer at index `i`; the identity (not the index) names the layer's parameters.
    pub fn layers(&self) -> &[LayerId] { &self.layers }
    /// Number of input ports that come with the kind (one per layer for a Layer node).
    pub fn builtin_input_len(&self) -> usize {
        if self.kind == NodeKind::Layer { self.layers.len() } else { self.kind.inputs().len() }
    }
    /// Label of built-in input `port` (`None` past the last one): "Layer 2" counts from the bottom.
    pub fn builtin_input_label(&self, port: usize) -> Option<String> {
        if self.kind == NodeKind::Layer {
            return (port < self.layers.len()).then(|| format!("Layer {}", port + 1));
        }
        self.kind.inputs().get(port).map(|s| s.label.to_owned())
    }
    /// Spec of a parameter this node has: like [`NodeKind::param_spec`], but a layer parameter must
    /// belong to one of the node's layers.
    pub fn param_spec(&self, name: &str) -> Option<&'static ParamSpec> {
        let spec = self.kind.param_spec(name)?;
        layer_of_param(name).is_none_or(|id| self.layers.contains(&id)).then_some(spec)
    }
    /// Every parameter spec of the node: the kind's and those of each layer.
    pub fn param_specs(&self) -> Vec<&'static ParamSpec> {
        let layer = self.layers.iter().flat_map(|id| crate::layer::LAYER_FIELDS.iter().filter_map(|f| layer_param_spec(&crate::layer::layer_key(*id, f))));
        self.kind.params().iter().chain(layer).collect()
    }
    pub fn exposed_inputs(&self) -> &[Option<ExposedInput>] { &self.exposed_inputs }
    pub fn exposed_outputs(&self) -> &[Option<ExposedOutput>] { &self.exposed_outputs }

    /// Resolves either a built-in or exposed input, preserving its collection role.
    pub fn input_type(&self, port: usize) -> Option<PortType> {
        if let Some(g) = &self.group { return g.inputs.get(port).map(|_| PortType::Images); }
        if port < self.builtin_input_len() { return Some(PortType::Images); }
        self.exposed_inputs.get(port.checked_sub(self.builtin_input_len())?)?.as_ref().map(|p| p.ty)
    }
    pub fn output_type(&self, port: usize) -> Option<PortType> {
        if let Some(g) = &self.group { return g.outputs.get(port).map(|_| PortType::Images); }
        self.kind.outputs().get(self.resolve_output(port)?).map(|p| p.ty)
    }
    pub fn resolve_output(&self, port: usize) -> Option<usize> {
        if port < self.kind.outputs().len() { return Some(port); }
        let alias = self.exposed_outputs.get(port.checked_sub(self.kind.outputs().len())?)?.as_ref()?;
        self.kind.outputs().get(alias.source_port).map(|_| alias.source_port)
    }
    pub fn is_collection_input(&self, port: usize) -> bool {
        if let Some(g) = &self.group { return port < g.inputs.len(); }
        port < self.builtin_input_len()
    }
    /// Whether this auxiliary input controls a parameter or direction per pixel.
    pub fn is_control_input(&self, port: usize) -> bool {
        port.checked_sub(self.builtin_input_len()).and_then(|i| self.exposed_inputs.get(i)).is_some_and(Option::is_some)
    }
    /// Effective value of a parameter for one image.
    pub fn param(&self, name: &str, image: ImageId) -> f32 {
        if self.mode == Mode::Individual {
            if let Some(v) = self.individual.get(&image).and_then(|m| m.get(name)) {
                return *v;
            }
        }
        self.all
            .get(name)
            .copied()
            .unwrap_or_else(|| self.param_spec(name).map_or(0.0, |s| s.default))
    }

    /// Stores a value: for every image in All mode, for `image` only in
    /// Individual mode. The value is clamped to the parameter's range.
    /// Unknown parameter names are ignored and reported as `false`.
    pub fn set_param(&mut self, name: &str, image: ImageId, value: f32) -> bool {
        let Some(spec) = self.param_spec(name) else { return false };
        let value = if !value.is_finite() {
            spec.default
        } else {
            match spec.kind {
                ParamKind::Continuous => value.clamp(spec.min, spec.max),
                // Nearest valid index / nearest of off and on.
                ParamKind::Choice(_) => value.round().clamp(spec.min, spec.max),
                ParamKind::Toggle => {
                    if value >= 0.5 {
                        1.0
                    } else {
                        0.0
                    }
                }
            }
        };
        match self.mode {
            Mode::All => self.all.insert(name.to_owned(), value),
            Mode::Individual => self.individual.entry(image).or_default().insert(name.to_owned(), value),
        };
        true
    }

    /// Selected option of a Choice parameter (0 for anything that is not one).
    pub fn choice(&self, name: &str, image: ImageId) -> usize {
        let v = self.param(name, image);
        if v.is_finite() && v > 0.0 {
            v.round() as usize
        } else {
            0
        }
    }

    /// State of a Toggle parameter.
    pub fn toggle(&self, name: &str, image: ImageId) -> bool {
        self.param(name, image) >= 0.5
    }

    /// The All value of a parameter, whatever the mode: collection-level
    /// settings (Source folder options, Merge collision, Layer mode) cannot
    /// differ per image. Non-finite values read as the default.
    pub(crate) fn all_value(&self, name: &str) -> f32 {
        let default = self.param_spec(name).map_or(0.0, |s| s.default);
        match self.all.get(name).copied() {
            Some(v) if v.is_finite() => v,
            _ => default,
        }
    }

    /// [`Node::all_value`] as an option index.
    pub(crate) fn all_choice(&self, name: &str) -> usize {
        let v = self.all_value(name);
        if v > 0.0 {
            v.round() as usize
        } else {
            0
        }
    }

    /// [`Node::all_value`] as a toggle.
    pub(crate) fn all_toggle(&self, name: &str) -> bool {
        self.all_value(name) >= 0.5
    }

    /// The structured data of the All scope, whatever the mode.
    pub fn all_data(&self) -> Option<&NodeData> {
        self.data.as_ref()
    }

    /// Stores a value without any check (tests of how bad values are read).
    #[cfg(test)]
    pub(crate) fn set_raw(&mut self, name: &str, value: f32) {
        self.all.insert(name.to_owned(), value);
    }

    /// Effective structured data for one image: in Individual mode the image's
    /// own data if it has any, otherwise the All data.
    pub fn data(&self, image: ImageId) -> Option<&NodeData> {
        if self.mode == Mode::Individual {
            if let Some(d) = self.individual_data.get(&image) {
                return Some(d);
            }
        }
        self.data.as_ref()
    }

    /// Stores data for every image (All mode) or for `image` only (Individual
    /// mode); `None` removes it. Data of the wrong kind or outside the limits is
    /// rejected (`false`); brush radius, hardness and flow are clamped first.
    pub fn set_data(&mut self, image: ImageId, data: Option<NodeData>) -> bool {
        let Some(mut data) = data else {
            match self.mode {
                Mode::All => self.data = None,
                Mode::Individual => {
                    self.individual_data.remove(&image);
                }
            }
            return true;
        };
        clamp_data(&mut data);
        if validate_data(self.kind, &data).is_err() {
            return false;
        }
        match self.mode {
            Mode::All => self.data = Some(data),
            Mode::Individual => {
                self.individual_data.insert(image, data);
            }
        }
        true
    }

    /// True if `image` has its own structured data on this node.
    pub fn has_individual_data(&self, image: ImageId) -> bool {
        self.individual_data.contains_key(&image)
    }

    /// True if `image` has its own stored values or data on this node.
    pub fn has_individual(&self, image: ImageId) -> bool {
        self.individual.get(&image).is_some_and(|m| !m.is_empty()) || self.has_individual_data(image)
    }

    /// Removes the per-image values and data of `image`, so it inherits again.
    pub fn clear_individual(&mut self, image: ImageId) {
        self.individual.remove(&image);
        self.individual_data.remove(&image);
    }

    /// Puts every setting back to its default, for all images: numeric values and edit data
    /// (curves, gradient stops, strokes, ranges, keyword). Wiring, exposed ports, the mode and
    /// the node's setup (Source folder, Export folder and names, LUT file) stay.
    pub fn reset_settings(&mut self) {
        self.all.clear();
        self.individual.clear();
        self.individual_data.clear();
        if !matches!(self.data, Some(NodeData::Folder(_) | NodeData::SourceSet { .. } | NodeData::Export(_) | NodeData::LutFile(_))) {
            self.data = None;
        }
    }

    /// Number of images with their own stored values or data.
    pub fn individual_count(&self) -> usize {
        let mut images: BTreeSet<ImageId> =
            self.individual.iter().filter(|(_, m)| !m.is_empty()).map(|(i, _)| *i).collect();
        images.extend(self.individual_data.keys().copied());
        images.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub from: NodeId,
    /// Output port of `from`; absent in files written before nodes had several outputs.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub from_port: usize,
    pub to: NodeId,
    pub to_port: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphError {
    UnknownNode(NodeId),
    /// A bad input port, or a bad output port on the source node of a connection.
    NoSuchPort { node: NodeId, port: usize },
    NoOutput(NodeId),
    TypeMismatch { expected: PortType, found: PortType },
    WouldCycle,
    SpliceConflict(&'static str),
    UnsupportedVersion(u32),
    /// A sub-graph (clipboard, recipe) of a newer format.
    UnsupportedSubgraphVersion(u32),
    Parse(String),
    /// A group operation that cannot be done (or a group structure that is not valid).
    Group(String),
}

impl std::fmt::Display for GraphError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GraphError::UnknownNode(id) => write!(f, "node {} does not exist", id.0),
            GraphError::NoSuchPort { node, port } => write!(f, "node {} has no input {}", node.0, port),
            GraphError::NoOutput(id) => write!(f, "node {} has no output", id.0),
            GraphError::TypeMismatch { expected, found } => {
                write!(f, "port expects {expected:?} but the connection carries {found:?}")
            }
            GraphError::WouldCycle => write!(f, "connection would create a cycle"),
            GraphError::SpliceConflict(message) => f.write_str(message),
            GraphError::UnsupportedVersion(v) => {
                write!(f, "graph format version {v} is newer than this build supports ({GRAPH_FORMAT_VERSION})")
            }
            GraphError::UnsupportedSubgraphVersion(v) => {
                write!(f, "sub-graph format version {v} is newer than this build supports ({SUBGRAPH_FORMAT_VERSION})")
            }
            GraphError::Parse(e) => write!(f, "graph file is not valid: {e}"),
            GraphError::Group(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for GraphError {}

/// A problem that prevents a node from being evaluated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub node: NodeId,
    pub message: String,
    /// Only some images are affected (a LUT file that cannot be read). The viewer passes those
    /// through and an export fails just the affected items, so it must not stop a whole run.
    pub per_item: bool,
}

/// Longest walk along a chain of nodes (graphs are acyclic, this only guards
/// against hand-built nonsense).
const MAX_WALK: usize = 512;

/// `base` with its capture time corrected by `fix` (unchanged when the time does not change).
fn corrected(base: Option<Rc<CaptureInfo>>, fix: &crate::metadata_edit::TimeFix) -> Option<Rc<CaptureInfo>> {
    let base = base?;
    let new = fix.apply(&base);
    if new == base.captured_unix_ms {
        return Some(base);
    }
    Some(Rc::new(CaptureInfo { captured_unix_ms: new, ..base.as_ref().clone() }))
}

/// The last known state of the LUT file named by a LUT node's data, without touching the disk
/// (see [`crate::lut::peek`]); `None` when no file is chosen.
pub fn lut_file_status(path: &str) -> Option<crate::lut::LutState> {
    if path.trim().is_empty() {
        return None;
    }
    Some(crate::lut::peek(std::path::Path::new(path)))
}

/// The LUT file path a LUT node uses for `image` (`None` when no file is chosen).
pub fn lut_file(node: &Node, image: ImageId) -> Option<&str> {
    match node.data(image) {
        Some(NodeData::LutFile(p)) if !p.trim().is_empty() => Some(p.as_str()),
        _ => None,
    }
}

/// Source data resolved for membership tests.
struct SourceSpec<'a> {
    folder: &'a str,
    recursive: bool,
    excluded: Option<&'a BTreeSet<String>>,
    extra: &'a [String],
}

impl SourceSpec<'_> {
    /// True if a file of this path is in the folder part (and not excluded).
    fn in_folder(&self, path: &str) -> bool {
        !self.folder.is_empty()
            && path_in_folder(path, self.folder, self.recursive)
            && !self.excluded.is_some_and(|e| e.contains(&normalize_path(path)))
    }
}

/// The folder a Source restricts its images to, whether subfolders count, and its picks.
fn source_folder(n: &Node) -> Option<SourceSpec<'_>> {
    let (folder, excluded, extra) = n.all_data()?.source_parts()?;
    Some(SourceSpec { folder, recursive: n.all_toggle("subfolders"), excluded, extra })
}

/// The output port a Metadata Filter sends an image through, given the image's capture (see
/// [`Graph::split_port`]): the first range (in order) that the key's value falls into, else Unmatched.
/// `None` = the image has no value for the key and "Missing metadata" is "Exclude".
fn split_value(n: &Node, image: ImageId, cap: Option<&CaptureInfo>) -> Option<usize> {
    split_value_with(n, image, cap, crate::edited_content::global())
}

/// [`split_value`] reading the edited-picture values from `edited`. With "Measure on: Edited" a content key
/// takes the value measured on the filter's input; an image whose value is not measured yet is pending and
/// follows the "Missing metadata" rule until it arrives.
fn split_value_with(n: &Node, image: ImageId, cap: Option<&CaptureInfo>, edited: &crate::edited_content::EditedStore) -> Option<usize> {
    let measure = Measure::from_index(n.choice("measure", image)).unwrap_or(Measure::Iso);
    let ranges: &[NamedRange] = match n.data(image) {
        Some(NodeData::Ranges(r)) => r,
        _ => &[],
    };
    let negate = n.choice("keyword_op", image) == 1;
    if measure == Measure::Keyword {
        // Each named range is a keyword test (first match wins); the rest is unmatched. "Missing
        // metadata" does not apply: an image without keywords contains nothing.
        let keywords: &[String] = cap.map_or(&[], |c| c.keywords.as_slice());
        let port = ranges.iter().position(|r| crate::keywords::keywords_contain_text(keywords, &r.name) != negate);
        return Some(port.unwrap_or(SPLIT_UNMATCHED_PORT));
    }
    let value = if crate::edited_content::node_uses_edited(n, image) {
        edited.value(n.id, image, measure).map(KeyValue::Num)
    } else {
        cap.and_then(|c| c.key_value(measure))
    };
    let Some(value) = value else {
        return if n.choice("missing", image) == 1 { None } else { Some(SPLIT_UNMATCHED_PORT) };
    };
    Some(ranges.iter().position(|r| range_matches(r, &value, negate)).unwrap_or(SPLIT_UNMATCHED_PORT))
}

/// State of one collection query: the capture of every image is fetched at
/// most once, and collections already listed are remembered.
/// A shared list of images.
type Listing = Rc<Vec<ImageId>>;
/// A shared curve of one value per frame.
type Listing32 = Rc<Vec<f32>>;
/// The images of a Merge with the input port each comes from.
type MergeEntries = Vec<(ImageId, usize)>;

/// Capture info per (node, image) after the Metadata time corrections upstream.
type TimedCaps = HashMap<(NodeId, ImageId), Option<Rc<CaptureInfo>>>;

/// What collection queries have already worked out: captures, listings, Merge and group plans.
/// Valid only while graph, catalog and capture data do not change: an evaluator creates one per
/// evaluation (so a batch does not rebuild the group plan below an HDR Merge for every call) and
/// drops it afterwards. Put it into [`Catalog::memo`]; a catalog without one starts fresh.
#[derive(Default)]
pub struct QueryMemo {
    caps: RefCell<HashMap<ImageId, Option<Rc<CaptureInfo>>>>,
    /// Capture info as seen at the output of a node behind Metadata time corrections, by (node, image).
    timed: RefCell<TimedCaps>,
    /// Whether any Metadata node of the graph corrects capture times (none: every lookup is the raw one).
    any_time_fix: Cell<Option<bool>>,
    members: RefCell<HashMap<(NodeId, usize), Listing>>,
    merges: RefCell<HashMap<NodeId, Rc<MergeEntries>>>,
    groups: RefCell<HashMap<NodeId, Rc<Vec<ImageGroup>>>>,
    timelapse: RefCell<HashMap<NodeId, Rc<timelapse::TimelapsePlan>>>,
    /// Smoothed keyframe curves of the parameters behind a Timelapse node, by (node, parameter).
    curves: RefCell<HashMap<(NodeId, &'static str), Listing32>>,
    /// One number per (node, tag) a caller computed once for this evaluation (the Stabilize node keeps what the
    /// images of its whole sequence look like there, so a batch does not hash them again for every image).
    scratch: RefCell<HashMap<(NodeId, u8), u64>>,
}

impl QueryMemo {
    /// A number stored with [`QueryMemo::set_scratch`] under `(node, tag)`.
    pub fn scratch(&self, node: NodeId, tag: u8) -> Option<u64> {
        self.scratch.borrow().get(&(node, tag)).copied()
    }

    pub fn set_scratch(&self, node: NodeId, tag: u8, value: u64) {
        self.scratch.borrow_mut().insert((node, tag), value);
    }
}

struct Ctx<'c> {
    catalog: Catalog<'c>,
    own: QueryMemo,
    depth: Cell<usize>,
}

impl<'c> Ctx<'c> {
    fn new(catalog: &Catalog<'c>) -> Self {
        Ctx { catalog: *catalog, own: QueryMemo::default(), depth: Cell::new(0) }
    }

    /// The memo in use: the catalog's shared one, else this query's own.
    fn m(&self) -> &QueryMemo {
        self.catalog.memo.unwrap_or(&self.own)
    }

    fn cap(&self, id: ImageId) -> Option<Rc<CaptureInfo>> {
        if let Some(c) = self.m().caps.borrow().get(&id) {
            return c.clone();
        }
        let c = (self.catalog.capture)(id).map(Rc::new);
        self.m().caps.borrow_mut().insert(id, c.clone());
        c
    }

    /// Counts one level of recursion; false when the walk got absurdly deep.
    fn enter(&self) -> bool {
        let d = self.depth.get();
        if d >= MAX_WALK {
            return false;
        }
        self.depth.set(d + 1);
        true
    }

    fn leave(&self) {
        self.depth.set(self.depth.get().saturating_sub(1));
    }

    /// A Merge that never needs to look at file names.
    fn merge_is_plain(&self, merge: &Node) -> bool {
        self.catalog.images.is_empty() || merge.all_choice("collision") == 0
    }
}

/// The node graph. Nodes are reference counted: cloning a graph (undo
/// snapshots, render copies) shares every node and only [`Graph::node_mut`]
/// copies the one node it changes (copy on write).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Graph {
    format_version: u32,
    #[serde(with = "shared_nodes")]
    nodes: BTreeMap<NodeId, Arc<Node>>,
    edges: Vec<Edge>,
    next_id: u64,
}

impl PartialEq for Graph {
    fn eq(&self, other: &Self) -> bool {
        self.format_version == other.format_version
            && self.next_id == other.next_id
            && self.edges == other.edges
            && self.nodes.len() == other.nodes.len()
            // A node shared by both graphs is equal without looking at it.
            && self.nodes.iter().zip(&other.nodes).all(|((ka, a), (kb, b))| ka == kb && (Arc::ptr_eq(a, b) || **a == **b))
    }
}

/// Serde adapter: the file format stores plain nodes.
mod shared_nodes {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use serde::{Deserialize, Deserializer, Serializer};

    use super::{Node, NodeId};

    pub fn serialize<S: Serializer>(nodes: &BTreeMap<NodeId, Arc<Node>>, s: S) -> Result<S::Ok, S::Error> {
        s.collect_map(nodes.iter().map(|(k, v)| (k, &**v)))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<NodeId, Arc<Node>>, D::Error> {
        let plain = BTreeMap::<NodeId, Node>::deserialize(d)?;
        Ok(plain.into_iter().map(|(k, v)| (k, Arc::new(v))).collect())
    }
}

impl Default for Graph {
    fn default() -> Self {
        Self { format_version: GRAPH_FORMAT_VERSION, nodes: BTreeMap::new(), edges: Vec::new(), next_id: 1 }
    }
}

impl Graph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rename a node; an empty name resets it to the kind's default title.
    pub fn rename_node(&mut self, id: NodeId, name: &str) -> Result<(), GraphError> {
        let name = name.trim();
        if name.chars().count() > 80 || name.chars().any(char::is_control) {
            return Err(GraphError::Group("The node name is too long or has control characters".into()));
        }
        let node = self.nodes.get_mut(&id).map(Arc::make_mut).ok_or(GraphError::UnknownNode(id))?;
        if let Some(group) = node.group.as_mut() {
            group.label = if name.is_empty() { node.kind.label().to_owned() } else { name.to_owned() };
            node.name = None;
        } else {
            node.name = (!name.is_empty()).then(|| name.to_owned());
        }
        Ok(())
    }

    pub fn add_node(&mut self, kind: NodeKind, pos: [f32; 2]) -> NodeId {
        let id = NodeId(self.next_id);
        self.next_id += 1;
        // Draw and Spot Removal start per image: strokes and spots differ across a collection.
        let mode = if matches!(kind, NodeKind::Draw | NodeKind::SpotRemoval) { Mode::Individual } else { Mode::All };
        self.nodes.insert(
            id,
            Arc::new(Node {
                id,
                kind,
                name: None,
                mode,
                bypassed: false,
                all: BTreeMap::new(),
                individual: BTreeMap::new(),
                data: None,
                individual_data: BTreeMap::new(),
                exposed_inputs: Vec::new(),
                exposed_outputs: Vec::new(),
                pos,
                group: None,
                layers: if kind == NodeKind::Layer { (1..=DEFAULT_LAYERS as LayerId).collect() } else { Vec::new() },
                next_layer: if kind == NodeKind::Layer { DEFAULT_LAYERS as LayerId + 1 } else { 0 },
            }),
        );
        id
    }

    /// Adds a layer on top of a Layer node (a new, unconnected input port) and returns its identity.
    pub fn add_layer(&mut self, id: NodeId) -> Option<LayerId> {
        let node = self.nodes.get_mut(&id).filter(|n| n.kind == NodeKind::Layer).map(Arc::make_mut)?;
        let layer = node.next_layer;
        node.next_layer += 1;
        node.layers.push(layer);
        Some(layer)
    }

    /// Removes a layer from a Layer node together with its settings, its published parameters and
    /// the wire on its port. The layers above move down one port with their wires and settings;
    /// published parameters follow the layer's identity, so they keep working. The last layer
    /// cannot be removed.
    pub fn remove_layer(&mut self, id: NodeId, layer: LayerId) -> bool {
        let Some(node) = self.nodes.get_mut(&id).filter(|n| n.kind == NodeKind::Layer).map(Arc::make_mut) else { return false };
        let Some(pos) = node.layers.iter().position(|l| *l == layer).filter(|_| node.layers.len() > 1) else { return false };
        node.layers.remove(pos);
        node.all.retain(|k, _| layer_of_param(k) != Some(layer));
        for values in node.individual.values_mut() {
            values.retain(|k, _| layer_of_param(k) != Some(layer));
        }
        node.individual.retain(|_, values| !values.is_empty());
        self.edges.retain(|e| !(e.to == id && e.to_port == pos));
        for e in self.edges.iter_mut().filter(|e| e.to == id && e.to_port > pos) {
            e.to_port -= 1;
        }
        self.forget_layer(id, layer, pos);
        true
    }

    /// Parameters with implemented per-pixel evaluation.
    pub fn supported_parameter_inputs(kind: NodeKind) -> &'static [&'static str] {
        match kind {
            NodeKind::DevelopTone => &["highlights", "shadows", "whites", "blacks"],
            NodeKind::PointCurve => &["shadows", "darks", "lights", "highlights"],
            NodeKind::Exposure => &["ev"],
            NodeKind::Contrast | NodeKind::Sharpen => &["amount"],
            NodeKind::HueSaturation => &["vibrance", "saturation"],
            NodeKind::Blur => &["radius", "direction"],
            _ => &[],
        }
    }

    /// Label of an implemented image control, including non-scalar inputs.
    pub fn parameter_input_label(kind: NodeKind, parameter: &str) -> Option<&'static str> {
        if !Self::supported_parameter_inputs(kind).contains(&parameter) { return None; }
        if kind == NodeKind::Blur && parameter == "direction" { return Some("Direction (hue)"); }
        kind.param_spec(parameter).map(|p| p.label)
    }

    /// Expose a parameter as an auxiliary image control input.
    pub fn expose_parameter(&mut self, id: NodeId, parameter: &str, ty: PortType) -> Result<usize, GraphError> {
        let node = self.nodes.get_mut(&id).map(Arc::make_mut).ok_or(GraphError::UnknownNode(id))?;
        if !Self::supported_parameter_inputs(node.kind).contains(&parameter)
            || node.exposed_inputs.iter().flatten().any(|p| p.parameter == parameter) {
            return Err(GraphError::Parse(format!("invalid or already exposed parameter {parameter}")));
        }
        let port = node.builtin_input_len() + node.exposed_inputs.len();
        node.exposed_inputs.push(Some(ExposedInput { parameter: parameter.to_owned(), ty }));
        Ok(port)
    }

    /// Expose an alias of a built-in output; aliases never point at aliases.
    pub fn expose_output(&mut self, id: NodeId, source_port: usize, label: &str) -> Result<usize, GraphError> {
        let node = self.nodes.get_mut(&id).map(Arc::make_mut).ok_or(GraphError::UnknownNode(id))?;
        if node.kind.outputs().get(source_port).is_none() { return Err(GraphError::NoSuchPort { node: id, port: source_port }); }
        if label.trim().is_empty() || label.chars().count() > 128 || label.contains('\0') { return Err(GraphError::Parse("invalid output label".into())); }
        let port = node.kind.outputs().len() + node.exposed_outputs.len();
        node.exposed_outputs.push(Some(ExposedOutput { label: label.to_owned(), source_port }));
        Ok(port)
    }
    pub fn remove_exposed_input(&mut self, id: NodeId, port: usize) -> bool {
        let Some(node) = self.nodes.get_mut(&id).map(Arc::make_mut) else { return false };
        let Some(slot) = port.checked_sub(node.builtin_input_len()).and_then(|i| node.exposed_inputs.get_mut(i)) else { return false };
        if slot.take().is_none() { return false; }
        self.edges.retain(|e| e.to != id || e.to_port != port);
        self.drop_group_ports_of(id, true, port);
        true
    }
    pub fn remove_exposed_output(&mut self, id: NodeId, port: usize) -> bool {
        let Some(node) = self.nodes.get_mut(&id).map(Arc::make_mut) else { return false };
        let Some(slot) = port.checked_sub(node.kind.outputs().len()).and_then(|i| node.exposed_outputs.get_mut(i)) else { return false };
        if slot.take().is_none() { return false; }
        self.edges.retain(|e| e.from != id || e.from_port != port);
        self.drop_group_ports_of(id, false, port);
        true
    }

    /// Removes a node and its wires. Removing a group removes everything inside it.
    pub fn remove_node(&mut self, id: NodeId) {
        self.remove_node_tree(id);
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id).map(|n| &**n)
    }

    /// Mutable access to one node. A node that other graphs (undo snapshots)
    /// still share is copied first; the other nodes stay shared.
    pub fn node_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes.get_mut(&id).map(Arc::make_mut)
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.values().map(|n| &**n)
    }

    /// Address of the allocation behind node `id`: two graphs that report the
    /// same value share that node's memory (undo history accounting, tests).
    pub fn node_identity(&self, id: NodeId) -> Option<usize> {
        self.nodes.get(&id).map(|n| Arc::as_ptr(n) as usize)
    }

    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// The input port a bypassed `node` passes through: its first connected image input
    /// (for a Layer the bottom connected layer). `None` mutes it: no image input (Source, an
    /// unconnected generator) or an Export, which writes nothing while bypassed.
    pub fn bypass_input(&self, node: NodeId) -> Option<usize> {
        let n = self.node(node)?;
        if matches!(n.kind, NodeKind::Export | NodeKind::Group) {
            return None;
        }
        (0..n.builtin_input_len()).find(|&p| n.input_type(p) == Some(PortType::Images) && self.input_edge(node, p).is_some())
    }

    /// The node feeding input `port` of `node`, if connected.
    pub fn input_of(&self, node: NodeId, port: usize) -> Option<NodeId> {
        let (node, port) = self.resolve_input(node, port);
        self.edges.iter().find(|e| e.to == node && e.to_port == port).map(|e| e.from)
    }

    /// True if `node` is `target` or depends on it through any input.
    pub fn depends_on(&self, node: NodeId, target: NodeId) -> bool {
        node == target || self.edges.iter().filter(|e| e.to == node).any(|e| self.depends_on(e.from, target))
    }

    /// The node feeding input `port` of `node` and the output port it leaves through.
    pub fn input_edge(&self, node: NodeId, port: usize) -> Option<(NodeId, usize)> {
        let (node, port) = self.resolve_input(node, port);
        self.edges.iter().find(|e| e.to == node && e.to_port == port).map(|e| (e.from, e.from_port))
    }

    /// All wires feeding an input, in graph insertion order.
    pub fn input_edges(&self, node: NodeId, port: usize) -> impl Iterator<Item = &Edge> {
        let (node, port) = self.resolve_input(node, port);
        self.edges.iter().filter(move |e| e.to == node && e.to_port == port)
    }

    /// Connects the first output of `from` to input `port` of `to`
    /// (see [`Graph::connect_ports`]).
    pub fn connect(&mut self, from: NodeId, to: NodeId, port: usize) -> Result<(), GraphError> {
        self.connect_ports(from, 0, to, port)
    }

    /// Connects output `from_port` of `from` to input `to_port` of `to`,
    /// adding distinct wires for ordinary image inputs; Merge, Layer and masks
    /// replace the existing input. Rejects unknown
    /// ports, type mismatches and cycles.
    pub fn connect_ports(
        &mut self,
        from: NodeId,
        from_port: usize,
        to: NodeId,
        to_port: usize,
    ) -> Result<(), GraphError> {
        // Group ports stand for the inner ports behind them: wires are always stored between real nodes.
        let (from, from_port) = self.resolve_output(from, from_port);
        let (to, to_port) = self.resolve_input(to, to_port);
        let src = self.node(from).ok_or(GraphError::UnknownNode(from))?;
        let dst = self.node(to).ok_or(GraphError::UnknownNode(to))?;
        let outputs = src.kind.outputs();
        if outputs.is_empty() && src.exposed_outputs.iter().all(Option::is_none) && src.group.is_none() {
            return Err(GraphError::NoOutput(from));
        }
        let found = src.output_type(from_port).ok_or(GraphError::NoSuchPort { node: from, port: from_port })?;
        let expected = dst.input_type(to_port).ok_or(GraphError::NoSuchPort { node: to, port: to_port })?;
        if expected != found && !dst.is_control_input(to_port) {
            return Err(GraphError::TypeMismatch { expected, found });
        }
        if self.depends_on(from, to) {
            return Err(GraphError::WouldCycle);
        }
        let multi = dst.is_collection_input(to_port) && !matches!(dst.kind, NodeKind::Merge | NodeKind::Layer);
        if multi {
            if self.edges.iter().any(|e| e.from == from && e.from_port == from_port && e.to == to && e.to_port == to_port) { return Ok(()); }
        } else {
            self.edges.retain(|e| !(e.to == to && e.to_port == to_port));
        }
        let edge = Edge { from, from_port, to, to_port };
        self.edges.push(edge);
        self.ensure_boundary_ports(edge);
        Ok(())
    }
    /// Label of an output port for display: the static label, or for a Split by
    /// Metadata the name of the range defined for `image` (its own ranges in
    /// Individual mode) and "Unmatched" for the last port. Empty for unknown ports.
    pub fn output_label(&self, node: NodeId, port: usize, image: ImageId) -> String {
        let Some(n) = self.node(node) else { return String::new() };
        if let Some(g) = n.group() { return g.outputs.get(port).map(|p| p.label.clone()).unwrap_or_default(); }
        if let Some(Some(alias)) = port.checked_sub(n.kind.outputs().len()).and_then(|i| n.exposed_outputs.get(i)) { return alias.label.clone(); }
        let Some(spec) = n.kind.outputs().get(port) else { return String::new() };
        if n.kind == NodeKind::MetadataSplit && port < SPLIT_RANGES {
            if let Some(NodeData::Ranges(ranges)) = n.data(image) {
                if let Some(r) = ranges.get(port).filter(|r| !r.name.is_empty()) {
                    return r.name.clone();
                }
            }
        }
        spec.label.to_owned()
    }

    /// Whether a new connection can coexist with existing wires at this input.
    pub fn input_accepts_multiple(&self, to: NodeId, port: usize) -> bool {
        let (to, port) = self.resolve_input(to, port);
        self.node(to).is_some_and(|dst| dst.is_collection_input(port) && !matches!(dst.kind, NodeKind::Merge | NodeKind::Layer))
    }

    pub fn disconnect(&mut self, to: NodeId, port: usize) {
        let (to, port) = self.resolve_input(to, port);
        self.edges.retain(|e| !(e.to == to && e.to_port == port));
    }

    /// Atomically replace one edge with a path through an existing node.
    /// Rejects occupied insertion inputs and duplicate downstream connections.
    /// The downstream edge occupies the original position, preserving collection order.
    pub fn splice_edge(&mut self, edge: Edge, node: NodeId, input: usize, output: usize) -> Result<(), GraphError> {
        let Some(index) = self.edges.iter().position(|e| *e == edge) else {
            return Err(GraphError::UnknownNode(edge.from));
        };
        let downstream = self.resolve_output(node, output);
        if self.input_edge(node, input).is_some() {
            return Err(GraphError::SpliceConflict("The inserted node's input is already connected"));
        }
        if self.input_edges(edge.to, edge.to_port).any(|e| (e.from, e.from_port) == downstream) {
            return Err(GraphError::SpliceConflict("The inserted node already feeds this input"));
        }
        let mut graph = self.clone();
        graph.disconnect_edge(edge);
        graph.connect_ports(edge.from, edge.from_port, node, input)?;
        graph.connect_ports(node, output, edge.to, edge.to_port)?;
        let downstream = graph.edges.pop().expect("new downstream connection just inserted");
        graph.edges.insert(index, downstream);
        *self = graph;
        Ok(())
    }

    /// Disconnect exactly one wire, leaving other wires on the input untouched.
    pub fn disconnect_edge(&mut self, edge: Edge) -> bool {
        if let Some(index) = self.edges.iter().position(|e| *e == edge) {
            self.edges.remove(index);
            true
        } else {
            false
        }
    }

    /// Lists everything that keeps nodes from evaluating (missing required
    /// inputs, a Merge or Layer without any input, an Export without an output
    /// folder, a Lens Correction in Auto mode that cannot work, and the Layer
    /// mode that is not built yet).
    pub fn validate(&self) -> Vec<Issue> {
        let mut issues = Vec::new();
        for node in self.nodes.values() {
            let mut add_with = |message: String, per_item: bool| issues.push(Issue { node: node.id, message, per_item });
            let label = node.kind.label();
            macro_rules! add {
                ($m:expr $(,)?) => {
                    add_with($m, false)
                };
            }
            if matches!(node.kind, NodeKind::Merge | NodeKind::Layer)
                && (0..node.builtin_input_len()).all(|p| self.input_of(node.id, p).is_none())
            {
                add!(format!("{label}: no input is connected"));
            }
            for (port, spec) in node.kind.inputs().iter().enumerate() {
                if spec.required && self.input_of(node.id, port).is_none() {
                    add!(format!("{label}: input \"{}\" is not connected", spec.label));
                }
            }
            match node.kind {
                NodeKind::Layer if node.all_choice("mode") == 1 => {
                    add!("All combinations is not available yet; Match is used".to_owned());
                }
                NodeKind::Export => {
                    let dir_set = matches!(node.all_data(), Some(NodeData::Export(t)) if !t.out_dir.trim().is_empty());
                    if !dir_set {
                        add!("Export: no output folder set".to_owned());
                    }
                }
                NodeKind::Lut => {
                    // Only the data in effect: in All mode the All file; in Individual mode the own
                    // file of each image that has one, plus the All file the other images inherit.
                    // A problem is reported, the node passes its input through meanwhile. The UI
                    // calls this every frame, so it only reads the last known state of the files.
                    let all = node.data.iter().map(|d| (None, d));
                    let own = node.individual_data.iter().filter(|_| node.mode == Mode::Individual).map(|(i, d)| (Some(*i), d));
                    for (image, data) in all.chain(own) {
                        let NodeData::LutFile(path) = data else { continue };
                        if let Some(crate::lut::LutState::Failed(e)) = lut_file_status(path) {
                            let whose = image.map_or(String::new(), |i| format!(" (image {})", i.0));
                            add_with(format!("LUT{whose}: {path}: {e}; the image passes through unchanged"), true);
                        }
                    }
                }
                NodeKind::LensManual if matches!(node.all_choice("mode"), 1 | 2) && !self.lens_auto_usable(node.id) => {
                    let mode = if node.all_choice("mode") == 1 { "Auto" } else { "Profile" };
                    add!(format!(
                        "Lens Correction: {mode} needs the uncropped frame of a source (no Crop / Rotate, Layer or \
                         other Lens Correction in between)"
                    ));
                }
                _ => {}
            }
        }
        issues
    }

    /// The first LUT file problem that would hit `image` when it is evaluated at `node`: a LUT node
    /// upstream (strength above 0) whose file for this image cannot be read. Reads the files, so it
    /// is for export threads, not the UI. `None` when every LUT is fine or no file is chosen.
    pub fn lut_problem(&self, node: NodeId, image: ImageId) -> Option<String> {
        let mut upstream = BTreeSet::from([node]);
        let mut stack = vec![node];
        while let Some(n) = stack.pop() {
            for e in self.edges.iter().filter(|e| e.to == n) {
                if upstream.insert(e.from) {
                    stack.push(e.from);
                }
            }
        }
        for id in upstream {
            let Some(n) = self.node(id).filter(|n| n.kind == NodeKind::Lut) else { continue };
            let strength = n.param("strength", image);
            if strength.is_nan() || strength <= 0.0 {
                continue;
            }
            let Some(path) = lut_file(n, image) else { continue };
            if let Err(e) = crate::lut::load_cached(std::path::Path::new(path)) {
                return Some(format!("LUT {path}: {e}"));
            }
        }
        None
    }

    /// True if the Lens Correction `node` can use the lens profile of its
    /// images: walking upstream from its image input reaches a Source through
    /// nodes that keep the frame. A Crop / Rotate, a Stabilize, another Lens Correction or a
    /// Layer in between (the profile describes the full upright frame), a
    /// missing input or a node that is not a Lens Correction give `false`.
    /// At a Merge the first connected input counts.
    pub fn lens_auto_usable(&self, node: NodeId) -> bool {
        if !self.node(node).is_some_and(|n| n.kind == NodeKind::LensManual) {
            return false;
        }
        let Some(mut cur) = self.input_of(node, 0) else { return false };
        for _ in 0..MAX_WALK {
            let Some(n) = self.node(cur) else { return false };
            match n.kind {
                NodeKind::Source => return true,
                NodeKind::Transform | NodeKind::LensManual | NodeKind::Stabilize | NodeKind::Layer | NodeKind::HdrMerge | NodeKind::Panorama => return false,
                _ => {}
            }
            let next = n
                .kind
                .inputs()
                .iter()
                .enumerate()
                .filter(|(_, s)| s.ty == PortType::Images)
                .find_map(|(port, _)| self.input_of(cur, port));
            match next {
                Some(up) => cur = up,
                None => return false,
            }
        }
        false
    }

    /// Sum of all Capture EV changes that apply to `image` at `node`
    /// (the node itself and everything upstream along the image input).
    /// At a Merge the first connected input (in port order) counts, at a Layer
    /// the lowest connected layer. Only image ports carry the collection;
    /// optional mask inputs never count.
    pub fn capture_ev_delta(&self, node: NodeId, image: ImageId) -> f32 {
        let mut total = 0.0;
        let mut cur = node;
        for _ in 0..MAX_WALK {
            let Some(n) = self.node(cur) else { break };
            if n.kind == NodeKind::Exposure && n.choice("ev_mode", image) == 1 {
                let d = n.param("ev", image);
                if d.is_finite() {
                    total += d;
                }
            }
            let next = match n.kind.inputs().first() {
                Some(spec) if spec.ty == PortType::Images => (0..n.builtin_input_len()).find_map(|port| self.input_of(cur, port)),
                _ => None,
            };
            match next {
                Some(up) => cur = up,
                None => break,
            }
        }
        total
    }

    /// True if `image` is part of the collection that `node` outputs.
    ///
    /// Same as [`Graph::contains_in`] with an empty catalog: a Source without
    /// folder contains every image, a Merge keeps both of equally named
    /// images, a Layer contains what any of its inputs contains.
    pub fn contains(&self, node: NodeId, image: ImageId, capture: CaptureFn) -> bool {
        self.contains_in(node, image, &Catalog { images: &[], capture, memo: None })
    }

    /// True if `image` is part of the collection that `node` outputs.
    ///
    /// A Source contains every image (with a folder set: the images whose
    /// capture path lies in it, see [`path_in_folder`]; an unknown path is not
    /// contained), mask producers count as containing everything, a Metadata
    /// Filter keeps what its input has and its rule accepts, a Merge unites its
    /// inputs (resolving same-named images by its `collision` option when the
    /// catalog lists images), a Layer's collection is its driver's (see
    /// [`Graph::layer_sources`]), and every other node passes its input
    /// through. Unknown nodes and unconnected required inputs give false.
    ///
    /// Every consumer follows its input edge including the output port: an
    /// input fed from range `k` of a Split by Metadata only contains the images
    /// that leave the split through `k`. For a Split itself this answers "is in
    /// the input collection" (any port).
    ///
    /// Collection-level settings (a Source's folder and `subfolders`, a Merge's
    /// `collision`, a Layer's `mode`) are read from the node's All values even
    /// in Individual mode.
    pub fn contains_in(&self, node: NodeId, image: ImageId, catalog: &Catalog) -> bool {
        let ctx = Ctx::new(catalog);
        self.contains_ctx(&ctx, node, image)
    }

    /// True if `image` is in the collection leaving output `port` of `node`.
    /// A Split by Metadata carries an image on exactly one port (see
    /// [`Graph::split_port`]); a range output without a defined range carries
    /// nothing. Single-output nodes only have port 0.
    pub fn contains_output(&self, node: NodeId, port: usize, image: ImageId, capture: CaptureFn) -> bool {
        self.contains_output_in(node, port, image, &Catalog { images: &[], capture, memo: None })
    }

    /// [`Graph::contains_output`] with a catalog.
    pub fn contains_output_in(&self, node: NodeId, port: usize, image: ImageId, catalog: &Catalog) -> bool {
        let ctx = Ctx::new(catalog);
        self.contains_output_ctx(&ctx, node, port, image)
    }

    /// For a Split by Metadata: the output port `image` leaves through, the
    /// first range (in order) containing the measure value, else the
    /// Unmatched port. `None` if the image is not in the input collection, or
    /// it has no value for the measure and `missing` is "Exclude" (with
    /// "Unmatched" such images go to the Unmatched port).
    pub fn split_port(&self, node: NodeId, image: ImageId, capture: CaptureFn) -> Option<usize> {
        self.split_port_in(node, image, &Catalog { images: &[], capture, memo: None })
    }

    /// [`Graph::split_port`] with a catalog.
    pub fn split_port_in(&self, node: NodeId, image: ImageId, catalog: &Catalog) -> Option<usize> {
        let ctx = Ctx::new(catalog);
        self.split_port_ctx(&ctx, node, image)
    }

    /// For a Merge node: the input port that supplies `image`, the first
    /// connected input in port order whose collection contains it.
    pub fn merge_source(&self, node: NodeId, image: ImageId, capture: CaptureFn) -> Option<usize> {
        self.merge_source_in(node, image, &Catalog { images: &[], capture, memo: None })
    }

    /// [`Graph::merge_source`] with a catalog: after the `collision` option has
    /// removed the losing same-named images, the port of the entry that stays
    /// (`None` if the image is dropped or not in any input).
    pub fn merge_source_in(&self, node: NodeId, image: ImageId, catalog: &Catalog) -> Option<usize> {
        let n = self.node(node).filter(|n| n.kind == NodeKind::Merge)?;
        let ctx = Ctx::new(catalog);
        if ctx.merge_is_plain(n) {
            (0..n.kind.inputs().len()).find(|&port| self.input_contains_ctx(&ctx, node, port, image))
        } else {
            self.merge_entries(&ctx, node).iter().find(|(i, _)| *i == image).map(|(_, port)| *port)
        }
    }

    /// The metadata edits that apply to `image` when `export` writes it: the edits of every Metadata node
    /// upstream of the Export on the path the image takes (Merge / Layer inputs: the first input whose
    /// collection contains the image; bypassed Metadata nodes are skipped), nearest to the Export last, so
    /// applying them in order gives the right result. A Metadata node without data contributes its default
    /// (no edits). Empty for a node that is no Export.
    pub fn metadata_edits_for(&self, catalog: &Catalog, export: NodeId, image: ImageId) -> Vec<crate::metadata_edit::MetaEdits> {
        if !self.node(export).is_some_and(|n| n.kind == NodeKind::Export) {
            return Vec::new();
        }
        let ctx = Ctx::new(catalog);
        let mut found = Vec::new();
        let mut current = export;
        for _ in 0..4096 {
            let Some(n) = self.node(current) else { break };
            let ports = if n.is_bypassed() { self.bypass_input(current).into_iter().collect::<Vec<_>>() } else { (0..n.builtin_input_len()).collect() };
            let mut edges: Vec<&Edge> = ports.iter().flat_map(|&p| self.input_edges(current, p)).collect();
            if edges.is_empty() {
                break;
            }
            let pick = edges.iter().position(|e| self.contains_output_ctx(&ctx, e.from, e.from_port, image)).unwrap_or(0);
            let edge = edges.swap_remove(pick);
            let Some(up) = self.node(edge.from) else { break };
            if up.kind == NodeKind::Metadata && !up.is_bypassed() {
                found.push(match up.data(image) {
                    Some(NodeData::MetaEdits(m)) => m.clone(),
                    _ => crate::metadata_edit::MetaEdits::default(),
                });
            }
            current = edge.from;
        }
        found.reverse();
        found
    }

    /// For a Merge node: how many connected inputs contain `image`
    /// (2 or more is a duplicate, resolved by port order).
    pub fn merge_candidates(&self, node: NodeId, image: ImageId, capture: CaptureFn) -> usize {
        let Some(n) = self.node(node).filter(|n| n.kind == NodeKind::Merge) else { return 0 };
        let catalog = Catalog { images: &[], capture, memo: None };
        let ctx = Ctx::new(&catalog);
        (0..n.kind.inputs().len())
            .filter(|&port| self.input_contains_ctx(&ctx, node, port, image))
            .count()
    }

    /// The collection leaving output `port` of `node`, in order: a Source
    /// lists the catalog (filtered by its folder); pass-through nodes, filters
    /// and splits keep their input's order; a Merge lists input A first, then B
    /// and so on, each in its own order, skipping ids it already listed (and the
    /// losers of its `collision` option); a Layer lists its driver's images.
    /// Agrees with [`Graph::contains_in`] for every image of the catalog.
    /// Capture metadata is fetched at most once per image per call.
    pub fn members(&self, node: NodeId, port: usize, catalog: &Catalog) -> Vec<ImageId> {
        let ctx = Ctx::new(catalog);
        self.members_ctx(&ctx, node, port).as_ref().clone()
    }

    /// For a Layer node and an image of its output collection: the image each
    /// layer shows, indexed by layer (layer 1 = index 0). `None` for layers
    /// without a connected input or without images. The driver is the
    /// connected layer with the most images (tie: the lowest number); the
    /// output image at position `k` has the identity of the driver's `k`-th
    /// image and layer `j` shows its `k mod len`-th image. `None` if `node` is
    /// no Layer, `image` is not in the output, or the catalog is empty.
    pub fn layer_sources(
        &self,
        node: NodeId,
        image: ImageId,
        catalog: &Catalog,
    ) -> Option<Vec<Option<ImageId>>> {
        if catalog.images.is_empty() {
            return None;
        }
        self.node(node).filter(|n| n.kind == NodeKind::Layer)?;
        let ctx = Ctx::new(catalog);
        let (driver, lists) = self.layer_plan(&ctx, node)?;
        let k = driver.iter().position(|i| *i == image)?;
        Some(lists.iter().map(|l| l.as_ref().filter(|l| !l.is_empty()).map(|l| l[k % l.len()])).collect())
    }

    // ---- capture time as corrected by Metadata nodes ------------------------

    fn has_time_fix(&self, ctx: &Ctx) -> bool {
        if let Some(v) = ctx.m().any_time_fix.get() {
            return v;
        }
        let timed = |d: &NodeData| matches!(d, NodeData::MetaEdits(m) if !m.time.is_noop());
        let any = self.nodes.values().any(|n| {
            n.kind == NodeKind::Metadata && !n.is_bypassed() && (n.data.as_ref().is_some_and(timed) || n.individual_data.values().any(timed))
        });
        ctx.m().any_time_fix.set(Some(any));
        any
    }

    /// The capture info `image` has at the INPUT of `node`: the catalog's, with the time corrected by
    /// every Metadata node upstream (nearest last). The raw catalog value when no node corrects times.
    fn cap_in(&self, ctx: &Ctx, node: NodeId, image: ImageId) -> Option<Rc<CaptureInfo>> {
        if !self.has_time_fix(ctx) {
            return ctx.cap(image);
        }
        self.cap_upstream(ctx, node, image)
    }

    /// The capture info of `image` coming in through the input of `node` that holds it (Merge / Layer:
    /// the first input whose collection contains the image; a bypassed node: its pass-through input).
    fn cap_upstream(&self, ctx: &Ctx, node: NodeId, image: ImageId) -> Option<Rc<CaptureInfo>> {
        let Some(n) = self.node(node) else { return ctx.cap(image) };
        let ports: Vec<usize> = if n.is_bypassed() { self.bypass_input(node).into_iter().collect() } else { (0..n.builtin_input_len()).collect() };
        let edges: Vec<&Edge> = ports.iter().flat_map(|&p| self.input_edges(node, p)).collect();
        let Some(first) = edges.first() else { return ctx.cap(image) };
        let pick = if edges.len() == 1 { first } else { edges.iter().find(|e| self.contains_output_ctx(ctx, e.from, e.from_port, image)).unwrap_or(first) };
        self.cap_out(ctx, pick.from, image)
    }

    /// The capture info `image` has at the OUTPUT of `node` (including the node's own correction).
    fn cap_out(&self, ctx: &Ctx, node: NodeId, image: ImageId) -> Option<Rc<CaptureInfo>> {
        if !self.has_time_fix(ctx) {
            return ctx.cap(image);
        }
        if let Some(v) = ctx.m().timed.borrow().get(&(node, image)) {
            return v.clone();
        }
        if !ctx.enter() {
            return ctx.cap(image);
        }
        let base = self.cap_upstream(ctx, node, image);
        ctx.leave();
        let out = match self.node(node) {
            Some(n) if n.kind == NodeKind::Metadata && !n.is_bypassed() => match n.data(image) {
                Some(NodeData::MetaEdits(m)) if !m.time.is_noop() => corrected(base, &m.time),
                _ => base,
            },
            _ => base,
        };
        ctx.m().timed.borrow_mut().insert((node, image), out.clone());
        out
    }

    /// The capture info of `image` as seen at the output of `node`: the catalog's record with the
    /// capture time corrected by every Metadata node on the way (general offset, per-camera sync,
    /// fixed time). Without such a node it is the catalog's own record.
    pub fn cap_at(&self, catalog: &Catalog, node: NodeId, image: ImageId) -> Option<CaptureInfo> {
        let ctx = Ctx::new(catalog);
        self.cap_out(&ctx, node, image).map(|c| c.as_ref().clone())
    }

    /// For an Export and an image: the edit that writes the corrected capture time (`DateTimeOriginal`,
    /// `DateTimeDigitized`, `DateTime`), or `None` when no Metadata node upstream changes it. Put it FIRST
    /// in the list of [`Graph::metadata_edits_for`] so a field the user set explicitly wins.
    pub fn time_edit_for(&self, catalog: &Catalog, export: NodeId, image: ImageId) -> Option<crate::metadata_edit::MetaEdits> {
        let ctx = Ctx::new(catalog);
        if !self.has_time_fix(&ctx) || !self.node(export).is_some_and(|n| n.kind == NodeKind::Export) {
            return None;
        }
        let raw = ctx.cap(image).and_then(|c| c.captured_unix_ms);
        let fixed = self.cap_upstream(&ctx, export, image).and_then(|c| c.captured_unix_ms)?;
        if raw == Some(fixed) {
            return None;
        }
        let text = crate::metadata_edit::time_fix::text::format_exif(fixed);
        let mut e = crate::metadata_edit::MetaEdits::default();
        for name in ["DateTimeOriginal", "DateTimeDigitized", "DateTime"] {
            e.set(crate::metadata_edit::MetaKey::exif(name), text.clone());
        }
        Some(e)
    }

    /// For a Metadata node: the capture time of `image` at its input (camera time) and at its output.
    pub fn time_before_after(&self, catalog: &Catalog, node: NodeId, image: ImageId) -> (Option<i64>, Option<i64>) {
        let ctx = Ctx::new(catalog);
        let before = self.cap_upstream(&ctx, node, image).and_then(|c| c.captured_unix_ms);
        let after = self.cap_out(&ctx, node, image).and_then(|c| c.captured_unix_ms);
        (before, after)
    }

    // ---- collection queries -------------------------------------------------

    fn input_contains_ctx(&self, ctx: &Ctx, node: NodeId, port: usize, image: ImageId) -> bool {
        self.input_edges(node, port)
            .any(|e| self.contains_output_ctx(ctx, e.from, e.from_port, image))
    }

    fn contains_output_ctx(&self, ctx: &Ctx, node: NodeId, port: usize, image: ImageId) -> bool {
        let Some(n) = self.node(node) else { return false };
        if n.is_bypassed() {
            return self.bypass_input(node).is_some_and(|p| self.input_contains_ctx(ctx, node, p, image));
        }
        let port = if n.kind.outputs().is_empty() && port == 0 { 0 } else { let Some(p) = n.resolve_output(port) else { return false }; p };
        if n.kind == NodeKind::MetadataSplit {
            return self.split_port_ctx(ctx, node, image) == Some(port);
        }
        port == 0 && self.contains_ctx(ctx, node, image)
    }

    fn split_port_ctx(&self, ctx: &Ctx, node: NodeId, image: ImageId) -> Option<usize> {
        let n = self.node(node).filter(|n| n.kind == NodeKind::MetadataSplit)?;
        if !self.input_contains_ctx(ctx, node, 0, image) {
            return None;
        }
        let cap = self.cap_in(ctx, node, image);
        split_value(n, image, cap.as_deref())
    }

    fn contains_ctx(&self, ctx: &Ctx, node: NodeId, image: ImageId) -> bool {
        let Some(n) = self.node(node) else { return false };
        if !ctx.enter() {
            return false;
        }
        let result = match n.kind {
            _ if n.is_bypassed() => self.bypass_input(node).is_some_and(|p| self.input_contains_ctx(ctx, node, p, image)),
            NodeKind::Generator | NodeKind::Draw if self.input_edges(node, 0).next().is_none() => image == ImageId(u64::MAX - node.0) && !ctx.catalog.images.contains(&image),
            NodeKind::LiveCapture => image == generated_image(node) && !ctx.catalog.images.contains(&image),
            NodeKind::Source => match source_folder(n) {
                None => true,
                Some(spec) => ctx.cap(image).is_some_and(|c| {
                    c.path.as_deref().is_some_and(|p| {
                        spec.in_folder(p) || (!spec.extra.is_empty() && { let k = normalize_path(p); spec.extra.iter().any(|e| normalize_path(e) == k) })
                    })
                }),
            },
            NodeKind::Merge => {
                if ctx.merge_is_plain(n) {
                    (0..n.kind.inputs().len()).any(|port| self.input_contains_ctx(ctx, node, port, image))
                } else {
                    self.merge_entries(ctx, node).iter().any(|(i, _)| *i == image)
                }
            }
            NodeKind::Layer => {
                if ctx.catalog.images.is_empty() {
                    (0..n.builtin_input_len()).any(|port| self.input_contains_ctx(ctx, node, port, image))
                } else {
                    self.members_ctx(ctx, node, 0).contains(&image)
                }
            }
            NodeKind::HdrMerge | NodeKind::Panorama => {
                if ctx.catalog.images.is_empty() {
                    self.input_contains_ctx(ctx, node, 0, image)
                } else {
                    self.group_plan(ctx, node).iter().any(|g| g.reference == image)
                }
            }
            _ => self.input_contains_ctx(ctx, node, 0, image),
        };
        ctx.leave();
        result
    }

    fn input_members(&self, ctx: &Ctx, node: NodeId, port: usize) -> Rc<Vec<ImageId>> {
        let mut result = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for e in self.input_edges(node, port) {
            for &image in self.members_ctx(ctx, e.from, e.from_port).iter() {
                if seen.insert(image) { result.push(image); }
            }
        }
        Rc::new(result)
    }

    fn members_ctx(&self, ctx: &Ctx, node: NodeId, port: usize) -> Rc<Vec<ImageId>> {
        if let Some(v) = ctx.m().members.borrow().get(&(node, port)) {
            return Rc::clone(v);
        }
        if !ctx.enter() {
            return Rc::new(Vec::new());
        }
        let list = self.compute_members(ctx, node, port);
        ctx.leave();
        ctx.m().members.borrow_mut().insert((node, port), Rc::clone(&list));
        list
    }

    /// The catalog images a Source lists: the folder part in catalog order minus the excluded
    /// ones, then the extra files present in the catalog in their own order. The Source's sort
    /// order ("Capture time") is applied by the caller in `compute_members`.
    fn source_members(&self, ctx: &Ctx, n: &Node) -> Rc<Vec<ImageId>> {
        let Some(spec) = source_folder(n) else { return Rc::new(ctx.catalog.images.to_vec()) };
        let path_of = |i: ImageId| ctx.cap(i).and_then(|c| c.path.clone());
        let mut out: Vec<ImageId> = Vec::new();
        let mut by_path: HashMap<String, ImageId> = HashMap::new();
        for &i in ctx.catalog.images {
            let Some(p) = path_of(i) else { continue };
            if spec.in_folder(&p) {
                out.push(i);
            } else if !spec.extra.is_empty() {
                by_path.entry(normalize_path(&p)).or_insert(i);
            }
        }
        let mut seen: HashSet<ImageId> = out.iter().copied().collect();
        for e in spec.extra {
            if let Some(&i) = by_path.get(&normalize_path(e)) {
                if seen.insert(i) {
                    out.push(i);
                }
            }
        }
        Rc::new(out)
    }

    fn compute_members(&self, ctx: &Ctx, node: NodeId, port: usize) -> Rc<Vec<ImageId>> {
        let none = || Rc::new(Vec::new());
        let Some(n) = self.node(node) else { return none() };
        if n.is_bypassed() {
            return match self.bypass_input(node) { Some(p) => self.input_members(ctx, node, p), None => none() };
        }
        let port = if n.kind.outputs().is_empty() && port == 0 { 0 } else {
            let Some(port) = n.resolve_output(port) else { return none() };
            port
        };
        match n.kind {
            NodeKind::LiveCapture if port == 0 => {
                let image = generated_image(node);
                if ctx.catalog.images.contains(&image) { none() } else { Rc::new(vec![image]) }
            }
            NodeKind::Generator | NodeKind::Draw if port == 0 && self.input_edges(node, 0).next().is_none() => {
                let image = ImageId(u64::MAX - node.0);
                if ctx.catalog.images.contains(&image) { none() } else { Rc::new(vec![image]) }
            }
            NodeKind::MetadataSplit => {
                if port >= n.kind.outputs().len() {
                    return none();
                }
                let input = self.input_members(ctx, node, 0);
                Rc::new(
                    input
                        .iter()
                        .copied()
                        .filter(|&i| {
                            let cap = self.cap_in(ctx, node, i);
                            split_value(n, i, cap.as_deref()) == Some(port)
                        })
                        .collect(),
                )
            }
            _ if port != 0 => none(),
            NodeKind::Timelapse => Rc::new(time_sorted(self, ctx, node, self.input_members(ctx, node, 0).to_vec())),
            NodeKind::Source if n.all_choice("order") == 1 => Rc::new(time_sorted(self, ctx, node, self.source_members(ctx, n).to_vec())),
            NodeKind::Source => self.source_members(ctx, n),
            NodeKind::Merge => Rc::new(self.merge_entries(ctx, node).iter().map(|(i, _)| *i).collect()),
            NodeKind::HdrMerge | NodeKind::Panorama => Rc::new(self.group_plan(ctx, node).iter().map(|g| g.reference).collect()),
            NodeKind::Layer => match self.layer_plan(ctx, node) {
                Some((driver, _)) => driver,
                None => none(),
            },
            _ => self.input_members(ctx, node, 0),
        }
    }

    /// The images a Merge outputs with the input port each comes from. Identity
    /// duplicates keep the first input; then, unless the collision option is
    /// "Keep both" (or the catalog is empty), only the images of the winning
    /// input per file name stay.
    fn merge_entries(&self, ctx: &Ctx, node: NodeId) -> Rc<Vec<(ImageId, usize)>> {
        if let Some(v) = ctx.m().merges.borrow().get(&node) {
            return Rc::clone(v);
        }
        let Some(n) = self.node(node).filter(|n| n.kind == NodeKind::Merge) else { return Rc::new(Vec::new()) };
        let mut entries: Vec<(ImageId, usize)> = Vec::new();
        let mut seen: HashSet<ImageId> = HashSet::new();
        for port in 0..n.kind.inputs().len() {
            let list = self.input_members(ctx, node, port);
            for &id in list.iter() {
                if seen.insert(id) {
                    entries.push((id, port));
                }
            }
        }
        if !ctx.merge_is_plain(n) {
            let first_wins = n.all_choice("collision") == 1;
            let keys: Vec<Option<String>> = entries
                .iter()
                .map(|(id, _)| ctx.cap(*id).and_then(|c| c.path.as_deref().and_then(name_key)))
                .collect();
            let mut winner: HashMap<&str, usize> = HashMap::new();
            for ((_, port), key) in entries.iter().zip(&keys) {
                if let Some(key) = key {
                    winner
                        .entry(key.as_str())
                        .and_modify(|w| *w = if first_wins { (*w).min(*port) } else { (*w).max(*port) })
                        .or_insert(*port);
                }
            }
            entries = entries
                .iter()
                .zip(&keys)
                .filter(|((_, port), key)| key.as_deref().is_none_or(|k| winner.get(k) == Some(port)))
                .map(|(e, _)| *e)
                .collect();
        }
        let out = Rc::new(entries);
        ctx.m().merges.borrow_mut().insert(node, Rc::clone(&out));
        out
    }

    /// For a node that makes groups (HDR Merge, Panorama): the groups of its input collection
    /// (see [`crate::stack`]), listed by the input position of their reference.
    fn group_plan(&self, ctx: &Ctx, node: NodeId) -> Rc<Vec<ImageGroup>> {
        if let Some(v) = ctx.m().groups.borrow().get(&node) {
            return Rc::clone(v);
        }
        let Some((n, spec)) = self.node(node).and_then(|n| group_kind(n.kind).map(|s| (n, s))) else { return Rc::new(Vec::new()) };
        let input = self.input_members(ctx, node, 0);
        let settings = GroupSettings {
            rule: spec.rule(n.all_choice("group_by")),
            gap_s: n.all_value("gap_s").clamp(0.0, GROUP_MAX_GAP_S),
            max_size: n.all_value("max_size").round().clamp(GROUP_MIN_SIZE as f32, spec.max_size as f32) as usize,
        };
        let manual = |i: ImageId| {
            let v = n.param("group", i);
            v.is_finite().then(|| v.round() as i64)
        };
        // Behind an HDR Merge the frames of a panorama are brackets: they are placed by the span of
        // their bracket (first exposure start to last exposure end), not by the reference frame alone.
        let spans = if n.kind == NodeKind::Panorama { self.bracket_spans(ctx, node) } else { HashMap::new() };
        let groups = group_images(&input, &|i| spans.get(&i).cloned().or_else(|| self.cap_in(ctx, node, i)), &manual, &settings, spec.reference);
        let out = Rc::new(groups);
        ctx.m().groups.borrow_mut().insert(node, Rc::clone(&out));
        out
    }

    /// For a group node behind an HDR Merge: per HDR reference the capture record of the whole
    /// bracket (start of its first exposure, duration up to the end of its last one).
    fn bracket_spans(&self, ctx: &Ctx, node: NodeId) -> HashMap<ImageId, Rc<CaptureInfo>> {
        let mut out = HashMap::new();
        let Some(hdr) = self.upstream_group_node_above(node).filter(|h| self.node(*h).is_some_and(|n| n.kind == NodeKind::HdrMerge)) else {
            return out;
        };
        for g in self.group_plan(ctx, hdr).iter().filter(|g| g.members.len() > 1) {
            let caps: Vec<Option<Rc<CaptureInfo>>> = g.members.iter().map(|&m| self.cap_in(ctx, hdr, m)).collect();
            let times: Option<Vec<(i64, i64)>> = caps
                .iter()
                .map(|c| {
                    let c = c.as_deref()?;
                    let t = c.captured_unix_ms?;
                    let ms = c.shutter_s.filter(|s| s.is_finite() && *s > 0.0).map_or(0, |s| (s as f64 * 1000.0).round() as i64);
                    Some((t, t + ms))
                })
                .collect();
            let Some(times) = times else { continue };
            let start = times.iter().map(|t| t.0).min().unwrap_or(0);
            let end = times.iter().map(|t| t.1).max().unwrap_or(start);
            let base = g.members.iter().position(|m| *m == g.reference).and_then(|k| caps[k].as_deref()).cloned().unwrap_or_default();
            out.insert(g.reference, Rc::new(CaptureInfo { captured_unix_ms: Some(start), shutter_s: Some(((end - start) as f64 / 1000.0) as f32), ..base }));
        }
        out
    }

    /// For a group node (HDR Merge, Panorama) and an image of its output collection (a group
    /// reference): the group it stands for, members in group order. `None` if
    /// `node` makes no groups, `image` is not one of its outputs, or the
    /// catalog is empty.
    pub fn image_group(&self, node: NodeId, image: ImageId, catalog: &Catalog) -> Option<ImageGroup> {
        if catalog.images.is_empty() || !self.node(node).is_some_and(|n| group_kind(n.kind).is_some()) {
            return None;
        }
        let ctx = Ctx::new(catalog);
        self.group_plan(&ctx, node).iter().find(|g| g.reference == image).cloned()
    }

    /// The images a Stabilize node aligns: its input collection in capture-time order (project order
    /// where the capture times are not all known). Empty for other kinds.
    pub fn stabilize_frames(&self, node: NodeId, catalog: &Catalog) -> Vec<ImageId> {
        if !self.node(node).is_some_and(|n| n.kind == NodeKind::Stabilize) {
            return Vec::new();
        }
        let ctx = Ctx::new(catalog);
        let mut frames = self.input_members(&ctx, node, 0).as_ref().clone();
        let times: Vec<Option<i64>> = frames.iter().map(|&i| self.cap_in(&ctx, node, i).and_then(|c| c.captured_unix_ms)).collect();
        if times.iter().all(Option::is_some) {
            let mut keyed: Vec<(i64, usize, ImageId)> = frames.iter().enumerate().map(|(k, &i)| (times[k].unwrap_or(0), k, i)).collect();
            keyed.sort();
            frames = keyed.into_iter().map(|k| k.2).collect();
        }
        frames
    }

    /// Every group of a group node, listed by the input position of the reference
    /// (the order of its output collection). Empty if `node` makes no groups or the
    /// catalog is empty. One query for all images: use it instead of asking per image.
    pub fn image_groups(&self, node: NodeId, catalog: &Catalog) -> Vec<ImageGroup> {
        if catalog.images.is_empty() || !self.node(node).is_some_and(|n| group_kind(n.kind).is_some()) {
            return Vec::new();
        }
        let ctx = Ctx::new(catalog);
        self.group_plan(&ctx, node).as_ref().clone()
    }

    /// Like [`Graph::image_groups`], with the number of source frames each group stands for: a
    /// member that is itself the reference of a group of the group node above (an HDR bracket
    /// below a Panorama) counts with all its frames.
    pub fn image_groups_with_frames(&self, node: NodeId, catalog: &Catalog) -> Vec<(ImageGroup, usize)> {
        if catalog.images.is_empty() || !self.node(node).is_some_and(|n| group_kind(n.kind).is_some()) {
            return Vec::new();
        }
        let ctx = Ctx::new(catalog);
        let nested: HashMap<ImageId, usize> = match self.upstream_group_node_above(node) {
            Some(up) => self.group_plan(&ctx, up).iter().map(|g| (g.reference, g.members.len())).collect(),
            None => HashMap::new(),
        };
        self.group_plan(&ctx, node)
            .iter()
            .map(|g| (g.clone(), g.members.iter().map(|m| nested.get(m).copied().unwrap_or(1)).sum()))
            .collect()
    }

    /// The nearest group node (HDR Merge or Panorama) at or above `node`, following the first
    /// connected image input (used to label group references further down the graph; in a chain
    /// the node nearest to `node` wins).
    pub fn upstream_group_node(&self, node: NodeId) -> Option<NodeId> {
        let mut cur = node;
        for _ in 0..MAX_WALK {
            let n = self.node(cur)?;
            if group_kind(n.kind).is_some() {
                return Some(cur);
            }
            cur = (0..n.builtin_input_len()).find_map(|port| self.input_of(cur, port))?;
        }
        None
    }

    /// The nearest group node strictly above `node` (the one feeding it).
    pub fn upstream_group_node_above(&self, node: NodeId) -> Option<NodeId> {
        let n = self.node(node)?;
        let first = (0..n.builtin_input_len()).find_map(|port| self.input_of(node, port))?;
        self.upstream_group_node(first)
    }

    /// True if a node of `kind` lies at or above `node` on any image input.
    pub fn has_upstream_kind(&self, node: NodeId, kind: NodeKind) -> bool {
        let mut seen: HashSet<NodeId> = HashSet::new();
        let mut stack = vec![node];
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur) {
                continue;
            }
            let Some(n) = self.node(cur) else { continue };
            if n.kind == kind {
                return true;
            }
            stack.extend((0..n.builtin_input_len()).flat_map(|port| self.input_edges(cur, port).map(|e| e.from)));
        }
        false
    }

    /// For a Layer: the driver's members and the members of every connected layer.
    #[allow(clippy::type_complexity)]
    fn layer_plan(&self, ctx: &Ctx, node: NodeId) -> Option<(Rc<Vec<ImageId>>, Vec<Option<Rc<Vec<ImageId>>>>)> {
        let ports = self.node(node).map_or(0, Node::builtin_input_len);
        let mut lists: Vec<Option<Rc<Vec<ImageId>>>> = Vec::with_capacity(ports);
        let mut driver: Option<(usize, Rc<Vec<ImageId>>)> = None;
        for port in 0..ports {
            let list = self.input_edge(node, port).map(|(up, up_port)| self.members_ctx(ctx, up, up_port));
            if let Some(l) = &list {
                if driver.as_ref().is_none_or(|(len, _)| l.len() > *len) {
                    driver = Some((l.len(), Rc::clone(l)));
                }
            }
            lists.push(list);
        }
        driver.map(|(_, d)| (d, lists))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("graph serializes to JSON")
    }

    pub fn from_json(text: &str) -> Result<Self, GraphError> {
        Self::from_json_with_notes(text).map(|(graph, _)| graph)
    }

    /// Like [`Graph::from_json`], and also returns the notes of the migration: graphs of format 1 and 2
    /// (before the Mask category and the fixed mask ports were removed) are rewritten to the format-3
    /// nodes first, see `migrate`. Each note names a node and what could not be carried over exactly.
    /// The list is empty for a graph that needed no changes.
    pub fn from_json_with_notes(text: &str) -> Result<(Self, Vec<String>), GraphError> {
        Self::parse_json(text, false)
    }

    /// Like [`Graph::from_json_with_notes`] for graphs the user must be able to open (project files and
    /// their history snapshots): a damaged group structure is repaired instead of refused (dangling
    /// members and ports dropped, missing ports added, bad names cleaned, empty, cyclic or too deeply
    /// nested groups dissolved) and every repair adds a note. Everything else is checked as strictly
    /// as before.
    pub fn from_json_repaired(text: &str) -> Result<(Self, Vec<String>), GraphError> {
        Self::parse_json(text, true)
    }

    fn parse_json(text: &str, repair: bool) -> Result<(Self, Vec<String>), GraphError> {
        let mut value: serde_json::Value = serde_json::from_str(text).map_err(|e| GraphError::Parse(e.to_string()))?;
        // Before anything is parsed: a newer file may hold node kinds or data this build does not know.
        if let Some(v) = value.get("format_version").and_then(serde_json::Value::as_u64).filter(|v| *v > u64::from(GRAPH_FORMAT_VERSION)) {
            return Err(GraphError::UnsupportedVersion(u32::try_from(v).unwrap_or(u32::MAX)));
        }
        let mut notes = crate::migrate::migrate_graph(&mut value)?;
        // Kinds and data variants added later (Grain, Timelapse, ...) do not bump the format version, so a
        // file from a newer build shows up here as an unknown variant: say what that means.
        let mut graph: Graph = serde_json::from_value(value).map_err(|e| {
            let text = e.to_string();
            GraphError::Parse(if text.contains("unknown variant") { format!("{text} (the project may come from a newer version of RawGraph)") } else { text })
        })?;
        if graph.format_version > GRAPH_FORMAT_VERSION {
            return Err(GraphError::UnsupportedVersion(graph.format_version));
        }
        if repair {
            notes.extend(graph.repair_groups());
        }
        // A Timelapse node keeps one set of settings for all images; an older build (or a group switch)
        // may have stored it as Individual. Its values stay; only the mode goes back to All.
        let individual_timelapse: Vec<NodeId> = graph.nodes.values().filter(|n| n.kind == NodeKind::Timelapse && n.mode != Mode::All).map(|n| n.id).collect();
        for id in individual_timelapse {
            if let Some(n) = graph.nodes.get_mut(&id).map(Arc::make_mut) {
                n.mode = Mode::All;
            }
            notes.push(format!("node {}: a Timelapse node keeps its settings for all images; switched back to All", id.0));
        }
        graph.check_consistency()?;
        // Save successfully validated graphs using the current format.
        graph.format_version = GRAPH_FORMAT_VERSION;
        Ok((graph, notes))
    }

    /// Verifies everything the public API guarantees by construction, so a
    /// hand-edited file cannot smuggle in a state the editor could never make.
    fn check_consistency(&self) -> Result<(), GraphError> {
        let bad = |msg: String| Err(GraphError::Parse(msg));

        for (key, node) in &self.nodes {
            if *key != node.id {
                return bad(format!("node map key {} does not match the id {} stored in the node", key.0, node.id.0));
            }
            if node.id.0 >= self.next_id {
                return bad(format!("next_id {} is not greater than node id {}", self.next_id, node.id.0));
            }
            if node.kind == NodeKind::Timelapse && node.mode != Mode::All {
                return bad(format!("node {}: a Timelapse node keeps its settings for all images (mode All)", node.id.0));
            }
            if (node.kind == NodeKind::Group) != node.group.is_some() {
                return bad(format!("node {}: a group definition belongs to Group nodes and only to them", node.id.0));
            }
            let layers_ok = if node.kind == NodeKind::Layer {
                let unique: BTreeSet<_> = node.layers.iter().collect();
                !node.layers.is_empty() && unique.len() == node.layers.len() && node.layers.iter().all(|l| *l < node.next_layer)
            } else {
                node.layers.is_empty() && node.next_layer == 0
            };
            if !layers_ok {
                return bad(format!("node {}: invalid layer list", node.id.0));
            }
            let mut exposed = BTreeSet::new();
            for input in node.exposed_inputs.iter().flatten() {
                if !Self::supported_parameter_inputs(node.kind).contains(&input.parameter.as_str()) || !exposed.insert(&input.parameter) {
                    return bad(format!("node {}: invalid or duplicate exposed parameter", node.id.0));
                }
            }
            for output in node.exposed_outputs.iter().flatten() {
                if node.kind.outputs().get(output.source_port).is_none() || output.label.trim().is_empty() || output.label.chars().count() > 128 || output.label.contains('\0') {
                    return bad(format!("node {}: invalid exposed output", node.id.0));
                }
            }
            let label = node.kind.label();
            let check_values = |values: &BTreeMap<String, f32>, scope: &str| -> Result<(), GraphError> {
                for (name, value) in values {
                    let Some(spec) = node.param_spec(name) else {
                        return bad(format!("node {} ({label}){scope}: unknown parameter \"{name}\"", node.id.0));
                    };
                    let discrete = !matches!(spec.kind, ParamKind::Continuous);
                    if discrete && value.fract() != 0.0 {
                        return bad(format!(
                            "node {} ({label}){scope}: parameter \"{name}\" value {value} is not a whole option number",
                            node.id.0
                        ));
                    }
                    if !value.is_finite() || *value < spec.min || *value > spec.max {
                        return bad(format!(
                            "node {} ({label}){scope}: parameter \"{name}\" value {value} is outside {}..{}",
                            node.id.0, spec.min, spec.max
                        ));
                    }
                }
                Ok(())
            };
            check_values(&node.all, "")?;
            for (image, values) in &node.individual {
                check_values(values, &format!(" image {}", image.0))?;
            }
            let all_data = node.data.iter().map(|d| (d, String::new()));
            let image_data = node.individual_data.iter().map(|(i, d)| (d, format!(" image {}", i.0)));
            for (data, scope) in all_data.chain(image_data) {
                if let Err(msg) = validate_data(node.kind, data) {
                    return bad(format!("node {} ({label}){scope}: data: {msg}", node.id.0));
                }
            }
        }

        let mut wired = std::collections::BTreeSet::new();
        for (i, e) in self.edges.iter().enumerate() {
            let what = format!("edge {i} ({}:{} -> {}:{})", e.from.0, e.from_port, e.to.0, e.to_port);
            let Some(src) = self.nodes.get(&e.from) else {
                return bad(format!("{what}: source node {} does not exist", e.from.0));
            };
            let Some(dst) = self.nodes.get(&e.to) else {
                return bad(format!("{what}: target node {} does not exist", e.to.0));
            };
            if src.kind == NodeKind::Group || dst.kind == NodeKind::Group {
                return bad(format!("{what}: wires connect real nodes, never a group node"));
            }
            let outputs = src.kind.outputs();
            if outputs.is_empty() {
                return bad(format!("{what}: node {} ({}) has no output", e.from.0, src.kind.label()));
            }
            let Some(found) = src.output_type(e.from_port) else {
                return bad(format!("{what}: node {} ({}) has no output port {}", e.from.0, src.kind.label(), e.from_port));
            };
            let Some(expected) = dst.input_type(e.to_port) else {
                return bad(format!("{what}: node {} ({}) has no input {}", e.to.0, dst.kind.label(), e.to_port));
            };
            if expected != found && !dst.is_control_input(e.to_port) {
                return bad(format!("{what}: input expects {:?} but the source carries {found:?}", expected));
            }
            let multi = dst.is_collection_input(e.to_port) && !matches!(dst.kind, NodeKind::Merge | NodeKind::Layer);
            if (!multi && !wired.insert((e.to, e.to_port))) || self.edges.iter().take_while(|other| !std::ptr::eq(*other, e)).any(|other| other == e) {
                return bad(format!("{what}: input {} of node {} is connected more than once", e.to_port, e.to.0));
            }
        }

        // Kahn's algorithm: whatever cannot be ordered sits on or behind a cycle.
        let mut indegree: BTreeMap<NodeId, usize> = self.nodes.keys().map(|id| (*id, 0)).collect();
        for e in &self.edges {
            *indegree.get_mut(&e.to).expect("edge targets were checked") += 1;
        }
        let mut ready: Vec<NodeId> = indegree.iter().filter(|(_, d)| **d == 0).map(|(id, _)| *id).collect();
        let mut ordered = 0;
        while let Some(id) = ready.pop() {
            ordered += 1;
            for e in self.edges.iter().filter(|e| e.from == id) {
                let d = indegree.get_mut(&e.to).expect("edge targets were checked");
                *d -= 1;
                if *d == 0 {
                    ready.push(e.to);
                }
            }
        }
        if ordered != self.nodes.len() {
            let stuck: Vec<String> =
                indegree.iter().filter(|(_, d)| **d > 0).map(|(id, _)| id.0.to_string()).collect();
            return bad(format!("the connections form a cycle (nodes {})", stuck.join(", ")));
        }
        self.check_groups().map_err(GraphError::Parse)?;
        Ok(())
    }
}

/// Bumped whenever the serialized sub-graph layout changes incompatibly.
pub const SUBGRAPH_FORMAT_VERSION: u32 = 10;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SubNode {
    kind: NodeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    mode: Mode,
    #[serde(default)]
    bypassed: bool,
    /// The All values only; per-image values never leave their image.
    all: BTreeMap<String, f32>,
    /// The All data only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<NodeData>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    exposed_inputs: Vec<Option<ExposedInput>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    exposed_outputs: Vec<Option<ExposedOutput>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    layers: Vec<LayerId>,
    #[serde(default, skip_serializing_if = "is_zero_layer")]
    next_layer: LayerId,
    pos: [f32; 2],
    /// The definition of a Group node, with members and ports as indices into the node list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<SubGroup>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SubPort {
    label: String,
    node: usize,
    port: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SubPublished {
    label: String,
    node: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    param: Option<String>,
    #[serde(default, skip_serializing_if = "ValueMap::is_identity")]
    map: ValueMap,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fan: Vec<SubTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    range: Option<(f32, f32, f32)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SubTarget {
    node: usize,
    param: String,
    #[serde(default, skip_serializing_if = "ValueMap::is_identity")]
    map: ValueMap,
}

/// [`GroupDef`] of a sub-graph: node references are indices into the sub-graph's node list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SubGroup {
    label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color: Option<[u8; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    members: Vec<usize>,
    inputs: Vec<SubPort>,
    outputs: Vec<SubPort>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    published: Vec<SubPublished>,
}

impl SubGroup {
    /// Converts with `map` (sub-graph index to node id); `None` when a reference does not resolve.
    fn to_def(&self, map: &dyn Fn(usize) -> Option<NodeId>) -> Option<GroupDef> {
        let ports = |list: &[SubPort]| -> Option<Vec<GroupPort>> {
            list.iter().map(|p| Some(GroupPort { label: p.label.clone(), node: map(p.node)?, port: p.port })).collect()
        };
        Some(GroupDef {
            label: self.label.clone(),
            color: self.color,
            origin: self.origin.clone(),
            members: self.members.iter().map(|m| map(*m)).collect::<Option<Vec<_>>>()?,
            inputs: ports(&self.inputs)?,
            outputs: ports(&self.outputs)?,
            published: self
                .published
                .iter()
                .map(|p| {
                    Some(Published {
                        label: p.label.clone(),
                        node: map(p.node)?,
                        param: p.param.clone(),
                        map: p.map,
                        fan: p.fan.iter().map(|t| Some(PublishedTarget { node: map(t.node)?, param: t.param.clone(), map: t.map })).collect::<Option<Vec<_>>>()?,
                        range: p.range,
                    })
                })
                .collect::<Option<Vec<_>>>()?,
        })
    }

    fn from_def(def: &GroupDef, index: &dyn Fn(NodeId) -> Option<usize>) -> Option<SubGroup> {
        let ports = |list: &[GroupPort]| -> Option<Vec<SubPort>> {
            list.iter().map(|p| Some(SubPort { label: p.label.clone(), node: index(p.node)?, port: p.port })).collect()
        };
        Some(SubGroup {
            label: def.label.clone(),
            color: def.color,
            origin: def.origin.clone(),
            members: def.members.iter().map(|m| index(*m)).collect::<Option<Vec<_>>>()?,
            inputs: ports(&def.inputs)?,
            outputs: ports(&def.outputs)?,
            published: def
                .published
                .iter()
                .map(|p| {
                    Some(SubPublished {
                        label: p.label.clone(),
                        node: index(p.node)?,
                        param: p.param.clone(),
                        map: p.map,
                        fan: p.fan.iter().map(|t| Some(SubTarget { node: index(t.node)?, param: t.param.clone(), map: t.map })).collect::<Option<Vec<_>>>()?,
                        range: p.range,
                    })
                })
                .collect::<Option<Vec<_>>>()?,
        })
    }
}

/// Edge between two nodes of a sub-graph, by index into [`Subgraph`]'s node list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SubEdge {
    from: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    from_port: usize,
    to: usize,
    to_port: usize,
}

/// A copy of some nodes and the edges between them, for copy/paste and recipes.
///
/// It carries kinds, modes, All parameters and All data and positions, but no
/// per-image (Individual) values or data: a recipe must not carry another
/// shoot's per-image edits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Subgraph {
    format_version: u32,
    nodes: Vec<SubNode>,
    edges: Vec<SubEdge>,
}

impl Subgraph {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Kinds of the nodes, in the order `Graph::insert_subgraph` returns their new ids.
    pub fn kinds(&self) -> Vec<NodeKind> {
        self.nodes.iter().map(|n| n.kind).collect()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("sub-graph serializes to JSON")
    }

    /// Group definition of node 0 when that node is a group nothing else of the sub-graph contains.
    fn root_group(&self) -> Option<&SubGroup> {
        let first = self.nodes.first()?;
        let g = first.group.as_ref()?;
        let contained = self.nodes.iter().filter_map(|n| n.group.as_ref()).any(|d| d.members.contains(&0));
        (first.kind == NodeKind::Group && !contained).then_some(g)
    }

    /// Moves the sub-graph so its first node sits at the origin (macros are stored position independent).
    fn normalize_origin(&mut self) {
        let Some(first) = self.nodes.first() else { return };
        let [ox, oy] = first.pos;
        for n in &mut self.nodes {
            n.pos = [n.pos[0] - ox, n.pos[1] - oy];
        }
    }

    /// The checks of [`Subgraph::from_json`]: edge indices, the graph rules and the group rules.
    fn validate(&self) -> Result<(), GraphError> {
        let sub = self;
        for (i, e) in sub.edges.iter().enumerate() {
            if e.from >= sub.nodes.len() || e.to >= sub.nodes.len() {
                return Err(GraphError::Parse(format!(
                    "edge {i} refers to node {} or {} but the sub-graph has {} nodes",
                    e.from,
                    e.to,
                    sub.nodes.len()
                )));
            }
        }
        // Reuse the graph checks on a scratch graph whose ids are index + 1.
        let map = |i: usize| (i < sub.nodes.len()).then(|| NodeId(i as u64 + 1));
        let mut nodes = BTreeMap::new();
        for (i, n) in sub.nodes.iter().enumerate() {
            let id = NodeId(i as u64 + 1);
            let group = match &n.group {
                Some(g) => Some(g.to_def(&map).ok_or_else(|| GraphError::Parse(format!("node {i}: the group refers to a node that does not exist")))?),
                None => None,
            };
            let node = Node {
                id,
                kind: n.kind,
                name: n.name.clone(),
                mode: if n.kind == NodeKind::Timelapse { Mode::All } else { n.mode },
                bypassed: n.bypassed,
                all: n.all.clone(),
                individual: BTreeMap::new(),
                data: n.data.clone(),
                individual_data: BTreeMap::new(),
                exposed_inputs: n.exposed_inputs.clone(),
                exposed_outputs: n.exposed_outputs.clone(),
                pos: n.pos,
                group,
                layers: n.layers.clone(),
                next_layer: n.next_layer,
            };
            nodes.insert(id, Arc::new(node));
        }
        let edges = sub
            .edges
            .iter()
            .map(|e| Edge {
                from: NodeId(e.from as u64 + 1),
                from_port: e.from_port,
                to: NodeId(e.to as u64 + 1),
                to_port: e.to_port,
            })
            .collect();
        let scratch = Graph { format_version: GRAPH_FORMAT_VERSION, nodes, edges, next_id: sub.nodes.len() as u64 + 1 };
        scratch.check_consistency()
    }

    /// Parses and validates like [`Graph::from_json`]: node kinds, parameter
    /// ranges, data limits, edge ports and types, and no cycles.
    pub fn from_json(text: &str) -> Result<Subgraph, GraphError> {
        Self::from_json_with_notes(text).map(|(sub, _)| sub)
    }

    /// Like [`Subgraph::from_json`], and also returns the migration notes of a sub-graph of format 1
    /// (copied or saved as a recipe before the mask nodes were removed).
    pub fn from_json_with_notes(text: &str) -> Result<(Subgraph, Vec<String>), GraphError> {
        let mut value: serde_json::Value = serde_json::from_str(text).map_err(|e| GraphError::Parse(e.to_string()))?;
        if let Some(v) = value.get("format_version").and_then(serde_json::Value::as_u64).filter(|v| *v > u64::from(SUBGRAPH_FORMAT_VERSION)) {
            return Err(GraphError::UnsupportedSubgraphVersion(u32::try_from(v).unwrap_or(u32::MAX)));
        }
        let notes = crate::migrate::migrate_subgraph(&mut value)?;
        let sub: Subgraph = serde_json::from_value(value).map_err(|e| GraphError::Parse(e.to_string()))?;
        if sub.format_version > SUBGRAPH_FORMAT_VERSION {
            return Err(GraphError::UnsupportedSubgraphVersion(sub.format_version));
        }
        sub.validate()?;
        Ok((sub, notes))
    }
}

impl Graph {
    /// Copies the given nodes (unknown and repeated ids are skipped) and the
    /// edges between them. Per-image values and data are not included; the
    /// mode itself is kept.
    pub fn extract_subgraph(&self, nodes: &[NodeId]) -> Subgraph {
        let mut ids: Vec<NodeId> = Vec::new();
        for id in nodes {
            if self.nodes.contains_key(id) && !ids.contains(id) {
                ids.push(*id);
            }
        }
        // A group is copied with everything inside it.
        let mut at = 0;
        while at < ids.len() {
            if let Some(g) = self.nodes[&ids[at]].group.as_ref() {
                for m in &g.members {
                    if self.nodes.contains_key(m) && !ids.contains(m) {
                        ids.push(*m);
                    }
                }
            }
            at += 1;
        }
        let index = |id: NodeId| ids.iter().position(|x| *x == id);
        let sub_nodes = ids
            .iter()
            .map(|id| {
                let n = &self.nodes[id];
                SubNode { kind: n.kind, name: n.name.clone(), mode: n.mode, bypassed: n.bypassed, all: n.all.clone(), data: n.data.clone(), exposed_inputs: n.exposed_inputs.clone(), exposed_outputs: n.exposed_outputs.clone(), layers: n.layers.clone(), next_layer: n.next_layer, pos: n.pos, group: n.group.as_ref().and_then(|g| SubGroup::from_def(g, &index)) }
            })
            .collect();
        let sub_edges = self
            .edges
            .iter()
            .filter_map(|e| {
                Some(SubEdge { from: index(e.from)?, from_port: e.from_port, to: index(e.to)?, to_port: e.to_port })
            })
            .collect();
        Subgraph { format_version: SUBGRAPH_FORMAT_VERSION, nodes: sub_nodes, edges: sub_edges }
    }

    /// Inserts a copy of `sub` with fresh ids and positions shifted by
    /// `offset`; returns the new ids in the order of the sub-graph's nodes.
    /// Never connects to existing nodes.
    pub fn insert_subgraph(&mut self, sub: &Subgraph, offset: [f32; 2]) -> Vec<NodeId> {
        let ids: Vec<NodeId> = sub
            .nodes
            .iter()
            .map(|n| {
                let id = self.add_node(n.kind, [n.pos[0] + offset[0], n.pos[1] + offset[1]]);
                let node = self.nodes.get_mut(&id).map(Arc::make_mut).expect("node was just added");
                node.exposed_inputs = n.exposed_inputs.clone();
                node.exposed_outputs = n.exposed_outputs.clone();
                node.layers = n.layers.clone();
                node.next_layer = n.next_layer;
                node.name = n.name.clone();
                node.mode = if n.kind == NodeKind::Timelapse { Mode::All } else { n.mode };
                node.bypassed = n.bypassed;
                node.all = n.all.iter().filter(|(k, _)| n.kind.param_spec(k).is_some()).map(|(k, v)| (k.clone(), *v)).collect();
                node.data = n.data.clone().filter(|d| validate_data(n.kind, d).is_ok());
                id
            })
            .collect();
        for e in &sub.edges {
            if let (Some(&from), Some(&to)) = (ids.get(e.from), ids.get(e.to)) {
                // A sub-graph from `from_json` is valid; hand-built ones may lose a bad edge here.
                let _ = self.connect_ports(from, e.from_port, to, e.to_port);
            }
        }
        // Groups last: the wires between their members were made while they were still plain nodes.
        let map = |i: usize| ids.get(i).copied();
        for (i, n) in sub.nodes.iter().enumerate() {
            if let Some(def) = n.group.as_ref().and_then(|g| g.to_def(&map)) {
                if let Some(node) = self.nodes.get_mut(&ids[i]).map(Arc::make_mut) {
                    node.group = Some(def);
                }
            }
        }
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: ImageId = ImageId(1);
    const B: ImageId = ImageId(2);

    #[test]
    fn reset_settings_restores_defaults_and_keeps_setup() {
        let mut g = Graph::new();
        let lut = g.add_node(NodeKind::Lut, [0.0; 2]);
        let n = g.node_mut(lut).unwrap();
        n.set_param("strength", ImageId(0), 0.3);
        n.set_data(ImageId(0), Some(NodeData::LutFile("/x.cube".into())));
        n.mode = Mode::Individual;
        n.set_param("strength", ImageId(5), 0.1);
        n.reset_settings();
        assert_eq!(n.param("strength", ImageId(5)), NodeKind::Lut.param_spec("strength").map_or(0.0, |s| s.default));
        assert_eq!(n.individual_count(), 0);
        assert_eq!(n.mode, Mode::Individual);
        assert_eq!(n.data(ImageId(0)), Some(&NodeData::LutFile("/x.cube".into())));
        let curve = g.add_node(NodeKind::PointCurve, [0.0; 2]);
        let c = g.node_mut(curve).unwrap();
        c.set_data(ImageId(0), Some(NodeData::Curve(vec![[0.0, 0.1], [1.0, 0.9]])));
        c.reset_settings();
        assert_eq!(c.data(ImageId(0)), None);
    }

    #[test]
    fn connect_checks_ports_and_cycles() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let sat = g.add_node(NodeKind::HueSaturation, [0.0, 0.0]);
        let mask = g.add_node(NodeKind::Generator, [0.0, 0.0]);
        let blur = g.add_node(NodeKind::Blur, [0.0, 0.0]);
        let out = g.add_node(NodeKind::Output, [0.0, 0.0]);

        assert_eq!(g.connect(src, exp, 0), Ok(()));
        assert_eq!(g.connect(exp, sat, 0), Ok(()));
        assert_eq!(g.connect(sat, exp, 0), Err(GraphError::WouldCycle));
        assert_eq!(g.connect(exp, exp, 0), Err(GraphError::WouldCycle));
        assert_eq!(g.connect(mask, blur, 1), Err(GraphError::NoSuchPort { node: blur, port: 1 }));
        let radius = g.expose_parameter(blur, "radius", PortType::Images).unwrap();
        assert_eq!(g.connect(mask, blur, radius), Ok(()));
        assert_eq!(g.connect(out, sat, 0), Err(GraphError::NoOutput(out)));
        assert_eq!(g.connect(sat, out, 3), Err(GraphError::NoSuchPort { node: out, port: 3 }));
    }

    #[test]
    fn connecting_images_adds_distinct_inputs() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let out = g.add_node(NodeKind::Output, [0.0, 0.0]);
        g.connect(a, out, 0).unwrap();
        g.connect(b, out, 0).unwrap();
        assert_eq!(g.input_of(out, 0), Some(a));
        assert_eq!(g.edges().len(), 2);
        g.connect(a, out, 0).unwrap();
        assert_eq!(g.edges().len(), 2);
    }

    #[test]
    fn exact_disconnect_preserves_other_wires_and_their_order() {
        let mut g = Graph::new();
        let a = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let b = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let out = g.add_node(NodeKind::Output, [0.0, 0.0]);
        let first = Edge { from: a, from_port: 0, to: out, to_port: 0 };
        let second = Edge { from: b, from_port: 0, to: out, to_port: 0 };
        // Model a future fan-in without enabling it in connect or deserialization.
        g.edges.extend([first, second]);
        assert_eq!(g.input_edges(out, 0).copied().collect::<Vec<_>>(), vec![first, second]);
        assert!(g.disconnect_edge(first));
        assert!(!g.disconnect_edge(first));
        assert_eq!(g.input_edges(out, 0).copied().collect::<Vec<_>>(), vec![second]);
    }

    #[test]
    fn validate_reports_missing_required_inputs_only() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let blur = g.add_node(NodeKind::Blur, [0.0, 0.0]);
        assert_eq!(g.validate().len(), 1);
        g.connect(src, blur, 0).unwrap();
        assert!(g.validate().is_empty(), "the optional mask input must not be an error");
    }

    #[test]
    fn individual_values_persist_per_image_and_survive_mode_changes() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let n = g.node_mut(id).unwrap();

        n.set_param("ev", A, 0.5);
        assert_eq!((n.param("ev", A), n.param("ev", B)), (0.5, 0.5));

        n.mode = Mode::Individual;
        n.set_param("ev", A, 2.0);
        assert_eq!(n.param("ev", A), 2.0);
        assert_eq!(n.param("ev", B), 0.5, "images without their own value inherit the All value");
        assert!(n.has_individual(A) && !n.has_individual(B));

        n.mode = Mode::All;
        assert_eq!(n.param("ev", A), 0.5);
        n.mode = Mode::Individual;
        assert_eq!(n.param("ev", A), 2.0, "switching modes must not discard per-image edits");

        n.clear_individual(A);
        assert_eq!(n.param("ev", A), 0.5);
    }

    #[test]
    fn set_param_clamps_and_rejects_unknown_names() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::HueSaturation, [0.0, 0.0]);
        let n = g.node_mut(id).unwrap();
        assert_eq!(n.param("saturation", A), 1.0);
        assert!(n.set_param("saturation", A, 99.0));
        assert_eq!(n.param("saturation", A), 2.0);
        assert!(n.set_param("saturation", A, f32::NAN));
        assert_eq!(n.param("saturation", A), 1.0);
        assert!(!n.set_param("nope", A, 1.0));
    }

    #[test]
    fn capture_ev_changes_add_up_along_the_chain() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let per_image = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let offset = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        g.connect(src, per_image, 0).unwrap();
        g.connect(per_image, offset, 0).unwrap();
        g.node_mut(per_image).unwrap().set_param("ev_mode", A, 1.0);
        g.node_mut(offset).unwrap().set_param("ev_mode", A, 1.0);
        let n = g.node_mut(per_image).unwrap();
        n.mode = Mode::Individual;
        n.set_param("ev", A, 1.5);
        g.node_mut(offset).unwrap().set_param("ev", A, -0.5);
        assert_eq!(g.capture_ev_delta(offset, A), 1.0);
        assert_eq!(g.capture_ev_delta(offset, B), -0.5);
        assert_eq!(g.capture_ev_delta(src, A), 0.0);
    }

    #[test]
    fn node_name_roundtrip_and_reset() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Develop, [0.0, 0.0]);
        let old = g.to_json();
        assert_eq!(Graph::from_json(&old).unwrap().node(id).unwrap().name, None);
        g.rename_node(id, "  Portrait  ").unwrap();
        let loaded = Graph::from_json(&g.to_json()).unwrap();
        assert_eq!(loaded.node(id).unwrap().display_name(), "Portrait");
        let sub = g.extract_subgraph(&[id]);
        let mut copied = Graph::new();
        let ids = copied.insert_subgraph(&sub, [0.0, 0.0]);
        assert_eq!(copied.node(ids[0]).unwrap().display_name(), "Portrait");
        assert!(g.rename_node(id, &"x".repeat(81)).is_err());
        g.rename_node(id, "   ").unwrap();
        assert_eq!(g.node(id).unwrap().name, None);
        assert_eq!(g.node(id).unwrap().display_name(), NodeKind::Develop.label());
    }

    #[test]
    fn json_roundtrip_keeps_everything() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [10.0, 20.0]);
        let wb = g.add_node(NodeKind::Develop, [200.0, 20.0]);
        g.connect(src, wb, 0).unwrap();
        let n = g.node_mut(wb).unwrap();
        n.set_param("wb_relative", A, 1.0);
        n.set_param("shift_temp", A, 25.0);
        n.mode = Mode::Individual;
        n.set_param("shift_tint", B, -10.0);
        let back = Graph::from_json(&g.to_json()).unwrap();
        assert_eq!(back, g);
        let id = back.clone().add_node(NodeKind::Output, [0.0, 0.0]);
        assert_eq!(id, NodeId(3), "ids must keep counting after a reload");
    }

    #[test]
    fn newer_format_versions_are_refused() {
        let text = Graph::new().to_json().replace(&format!("\"format_version\": {GRAPH_FORMAT_VERSION}"), "\"format_version\": 999");
        assert_eq!(Graph::from_json(&text), Err(GraphError::UnsupportedVersion(999)));
        assert!(matches!(Graph::from_json("not json"), Err(GraphError::Parse(_))));
    }

    fn sample_graph() -> Graph {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let cap = g.add_node(NodeKind::Exposure, [1.0, 0.0]);
        g.node_mut(cap).unwrap().set_param("ev_mode", A, 1.0);
        let exp = g.add_node(NodeKind::Exposure, [2.0, 0.0]);
        let wb = g.add_node(NodeKind::Develop, [3.0, 0.0]);
        let sat = g.add_node(NodeKind::HueSaturation, [4.0, 0.0]);
        let mask = g.add_node(NodeKind::Generator, [4.0, 1.0]);
        let blur = g.add_node(NodeKind::Blur, [5.0, 0.0]);
        let out = g.add_node(NodeKind::Output, [6.0, 0.0]);
        for (a, b) in [(src, cap), (cap, exp), (exp, wb), (wb, sat), (sat, blur), (blur, out)] {
            g.connect(a, b, 0).unwrap();
        }
        let radius = g.expose_parameter(blur, "radius", PortType::Images).unwrap();
        g.connect(mask, blur, radius).unwrap();
        g.node_mut(exp).unwrap().set_param("ev", A, 1.5);
        let n = g.node_mut(sat).unwrap();
        n.mode = Mode::Individual;
        n.set_param("saturation", A, 1.7);
        n.set_param("saturation", B, 99.0); // clamped to the range
        g.node_mut(blur).unwrap().set_param("radius", A, f32::NAN); // stored as the default
        g
    }

    // Node ids in sample_graph: 1 Source, 2 CaptureEv, 3 Exposure, 4 WhiteBalance,
    // 5 Saturation, 6 Generator, 7 Blur, 8 Output.
    fn load_edited(edit: impl FnOnce(&mut serde_json::Value)) -> Result<Graph, GraphError> {
        let mut v: serde_json::Value = serde_json::from_str(&sample_graph().to_json()).unwrap();
        edit(&mut v);
        Graph::from_json(&v.to_string())
    }

    fn assert_rejected(result: Result<Graph, GraphError>, needle: &str) {
        match result {
            Err(GraphError::Parse(msg)) => assert!(msg.contains(needle), "message {msg:?} lacks {needle:?}"),
            other => panic!("expected a Parse error mentioning {needle:?}, got {other:?}"),
        }
    }

    fn push_edge(v: &mut serde_json::Value, from: u64, to: u64, port: usize) {
        v["edges"].as_array_mut().unwrap().push(serde_json::json!({"from": from, "to": to, "to_port": port}));
    }

    #[test]
    fn every_graph_built_through_the_api_round_trips() {
        let g = sample_graph();
        assert_eq!(Graph::from_json(&g.to_json()), Ok(g.clone()));
        assert_eq!(Graph::from_json(&Graph::new().to_json()), Ok(Graph::new()));

        // Also after removals and re-connections.
        let mut g = g;
        let ids: Vec<NodeId> = g.nodes().map(|n| n.id).collect();
        g.remove_node(ids[2]);
        let extra = g.add_node(NodeKind::Exposure, [9.0, 9.0]);
        g.connect(ids[1], extra, 0).unwrap();
        g.disconnect(extra, 0);
        g.connect(ids[1], extra, 0).unwrap();
        assert_eq!(Graph::from_json(&g.to_json()), Ok(g));
    }

    #[test]
    fn load_rejects_cycles() {
        // Blur (7) feeding back into Exposure (3) closes a loop through 3 -> 4 -> 5 -> 7.
        assert_rejected(load_edited(|v| {
            let edges = v["edges"].as_array_mut().unwrap();
            edges.retain(|e| !(e["to"] == 3));
            push_edge(v, 7, 3, 0);
        }), "cycle");
        assert_rejected(load_edited(|v| v["edges"] = serde_json::json!([{"from": 3, "to": 3, "to_port": 0}])), "cycle");
    }

    #[test]
    fn load_rejects_edges_to_unknown_nodes() {
        assert_rejected(load_edited(|v| v["edges"][0]["from"] = serde_json::json!(99)), "source node 99 does not exist");
        assert_rejected(load_edited(|v| v["edges"][0]["to"] = serde_json::json!(98)), "target node 98 does not exist");
    }

    #[test]
    fn load_rejects_edges_into_missing_ports() {
        assert_rejected(load_edited(|v| v["edges"][0]["to_port"] = serde_json::json!(5)), "has no input 5");
        // The Output node (8) has no output to connect from.
        assert_rejected(load_edited(|v| push_edge(v, 8, 3, 0)), "has no output");
    }

    #[test]
    fn load_rejects_node_keys_that_differ_from_the_node_id() {
        let r = load_edited(|v| v["nodes"]["3"]["id"] = serde_json::json!(33));
        assert_rejected(r, "node map key 3 does not match");
    }

    #[test]
    fn load_rejects_a_next_id_that_is_not_beyond_every_node_id() {
        assert_rejected(load_edited(|v| v["next_id"] = serde_json::json!(8)), "next_id 8");
        assert_rejected(load_edited(|v| v["next_id"] = serde_json::json!(0)), "next_id 0");
    }

    #[test]
    fn load_rejects_unknown_parameter_names() {
        let r = load_edited(|v| v["nodes"]["3"]["all"]["gamma"] = serde_json::json!(1.0));
        assert_rejected(r, "unknown parameter \"gamma\"");
        let r = load_edited(|v| v["nodes"]["5"]["individual"]["1"]["bogus"] = serde_json::json!(1.0));
        assert_rejected(r, "unknown parameter \"bogus\"");
    }

    #[test]
    fn load_rejects_out_of_range_and_non_finite_parameter_values() {
        let r = load_edited(|v| v["nodes"]["3"]["all"]["ev"] = serde_json::json!(6.5));
        assert_rejected(r, "outside -6..6");
        let r = load_edited(|v| v["nodes"]["5"]["individual"]["1"]["saturation"] = serde_json::json!(-0.5));
        assert_rejected(r, "outside 0..2");
        // null is not a number at all; 1e39 overflows f32 to infinity.
        let r = load_edited(|v| v["nodes"]["3"]["all"]["ev"] = serde_json::Value::Null);
        assert!(matches!(r, Err(GraphError::Parse(_))), "{r:?}");
        let text = sample_graph().to_json().replace("\"ev\": 1.5", "\"ev\": 1e39");
        assert!(matches!(Graph::from_json(&text), Err(GraphError::Parse(_))));
    }

    #[test]
    fn parameter_kinds_round_clamp_and_expose_accessors() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        let n = g.node_mut(id).unwrap();

        // Defaults.
        assert_eq!((n.choice("measure", A), n.choice("missing", A), n.choice("keyword_op", A)), (0, 0, 0));

        // Choice: nearest index, clamped into 0..len-1.
        let last = Measure::LABELS.len() - 1;
        for (input, expect) in [(2.4, 2), (2.6, 3), (-3.0, 0), (99.0, last), (f32::INFINITY, 0)] {
            n.set_param("measure", A, input);
            assert_eq!(n.choice("measure", A), expect, "input {input}");
        }
        n.set_param("measure", A, 3.0);
        n.set_param("measure", A, f32::NAN); // non-finite falls back to the default
        assert_eq!(n.choice("measure", A), 0);
        n.set_param("missing", A, 1.2);
        assert_eq!(n.choice("missing", A), 1);
        n.set_param("missing", A, 5.0);
        assert_eq!(n.choice("missing", A), 1, "clamped to the last option");

        let spec = NodeKind::MetadataSplit.param_spec("measure").unwrap();
        assert_eq!(spec.kind, ParamKind::Choice(&Measure::LABELS));
        assert!(NodeKind::MetadataSplit.param_spec("min").is_none(), "the numbers live in the ranges now");
        assert!(NodeKind::Contrast.param_spec("pivot").unwrap().logarithmic);

        assert_eq!(NodeKind::Blur.param_spec("radius").unwrap().kind, ParamKind::Continuous);
        assert_eq!(NodeKind::Blur.param_spec("pass").unwrap().default, 0.0);
        assert_eq!(NodeKind::Blur.param_spec("kernel").unwrap().default, 0.0);
        // Legacy parameters remain continuous and linear.
        for kind in [
            NodeKind::HueSaturation,
        ] {
            for spec in kind.params() {
                assert_eq!((spec.kind, spec.logarithmic), (ParamKind::Continuous, false), "{}", spec.name);
            }
        }
    }

    #[test]
    fn individual_choice_and_toggle_values_are_per_image() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        let n = g.node_mut(id).unwrap();
        n.mode = Mode::Individual;
        n.set_param("measure", A, 3.0);
        n.set_param("missing", A, 1.0);
        assert_eq!((n.choice("measure", A), n.choice("missing", A)), (3, 1));
        assert_eq!((n.choice("measure", B), n.choice("missing", B)), (0, 0));
    }

    #[test]
    fn load_rejects_invalid_choice_and_toggle_values() {
        let filter_graph = || {
            let mut g = Graph::new();
            let id = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
            g.node_mut(id).unwrap().set_param("measure", A, 2.0);
            serde_json::from_str::<serde_json::Value>(&g.to_json()).unwrap()
        };
        let load = |edit: &dyn Fn(&mut serde_json::Value)| {
            let mut v = filter_graph();
            edit(&mut v);
            Graph::from_json(&v.to_string())
        };
        assert!(load(&|_| {}).is_ok());
        assert_rejected(load(&|v| v["nodes"]["1"]["all"]["measure"] = serde_json::json!(1.5)), "not a whole option");
        // The key list grows with every new key (#143 added the content keys): derive the range from it.
        let keys = Measure::LABELS.len();
        let measure_range = format!("outside 0..{}", keys - 1);
        assert_rejected(load(&|v| v["nodes"]["1"]["all"]["measure"] = serde_json::json!(keys)), &measure_range);
        assert_rejected(load(&|v| v["nodes"]["1"]["all"]["measure"] = serde_json::json!(-1)), &measure_range);
        assert_rejected(load(&|v| v["nodes"]["1"]["all"]["missing"] = serde_json::json!(0.5)), "not a whole option");
        assert_rejected(load(&|v| v["nodes"]["1"]["all"]["missing"] = serde_json::json!(2)), "outside 0..1");
        assert_rejected(
            load(&|v| v["nodes"]["1"]["individual"] = serde_json::json!({"1": {"missing": 2}})),
            "outside 0..1",
        );
    }

    #[test]
    fn graphs_from_before_the_new_kinds_still_load() {
        let old = r#"{
            "format_version": 1,
            "nodes": {
                "1": {"id": 1, "kind": "Source", "mode": "All", "all": {}, "individual": {}, "pos": [0.0, 0.0]},
                "2": {"id": 2, "kind": "Exposure", "mode": "All", "all": {"ev": 1.0}, "individual": {}, "pos": [1.0, 0.0]}
            },
            "edges": [{"from": 1, "to": 2, "to_port": 0}],
            "next_id": 3
        }"#;
        let g = Graph::from_json(old).unwrap();
        assert_eq!(g.node(NodeId(2)).unwrap().kind, NodeKind::Exposure);
        assert_eq!(g.input_of(NodeId(2), 0), Some(NodeId(1)));
    }

    #[test]
    fn a_graph_with_every_node_kind_round_trips() {
        let mut g = Graph::new();
        let ids: Vec<NodeId> = NodeKind::ALL.iter().map(|k| g.add_node(*k, [0.0, 0.0])).collect();
        let id = |k: NodeKind| ids[NodeKind::ALL.iter().position(|x| *x == k).unwrap()];
        g.connect(id(NodeKind::Source), id(NodeKind::MetadataSplit), 0).unwrap();
        g.connect(id(NodeKind::MetadataSplit), id(NodeKind::Merge), 1).unwrap();
        g.connect(id(NodeKind::Source), id(NodeKind::Merge), 3).unwrap();
        g.connect(id(NodeKind::Merge), id(NodeKind::Contrast), 0).unwrap();
        g.connect(id(NodeKind::Contrast), id(NodeKind::NoiseReduction), 0).unwrap();
        g.connect(id(NodeKind::NoiseReduction), id(NodeKind::Output), 0).unwrap();
        for kind in NodeKind::ALL {
            let node = g.node_mut(id(kind)).unwrap();
            let specs: Vec<ParamSpec> = kind.params().to_vec();
            for (i, spec) in specs.iter().enumerate() {
                node.set_param(spec.name, A, spec.min + (spec.max - spec.min) * (i as f32 + 1.0) / 7.0);
            }
        }
        let n = g.node_mut(id(NodeKind::MetadataSplit)).unwrap();
        n.mode = Mode::Individual;
        n.set_param("measure", B, 4.0);
        assert_eq!(Graph::from_json(&g.to_json()), Ok(g));
    }

    // ---- wave 4 kinds ---------------------------------------------------

    const NEW_KINDS: [NodeKind; 7] = [
        NodeKind::Develop,
        NodeKind::HueSaturation,
        NodeKind::Sharpen,
        NodeKind::BlackWhite,
        NodeKind::LensManual,
        NodeKind::Transform,
        NodeKind::PointCurve,
    ];

    /// (name, min, max, default) of every parameter of `kind`.
    fn table(kind: NodeKind) -> Vec<(&'static str, f32, f32, f32)> {
        kind.params().iter().map(|s| (s.name, s.min, s.max, s.default)).collect()
    }

    #[test]
    fn develop_and_tone_parameter_tables() {
        let d = NodeKind::Develop;
        assert_eq!(d.label(), "White Balance");
        let wb = d.param_spec("wb").unwrap();
        assert_eq!(wb.default, 0.0);
        assert!(matches!(wb.kind, ParamKind::Choice(o) if o.len() == WB_PRESETS.len() && o[0] == "As shot" && o[1] == "Custom"));
        let t = d.param_spec("temperature").unwrap();
        assert_eq!((t.min, t.max, t.default, t.unit, t.logarithmic), (2000.0, 25000.0, 6500.0, "K", true));
        assert_eq!(table(d)[2], ("tint", -150.0, 150.0, 0.0));
        assert_eq!(table(d).len(), 6, "wb, temperature, tint and the relative shift (wb_relative, shift_temp, shift_tint)");

        assert_eq!(
            table(NodeKind::PointCurve)[2..],
            ["shadows", "darks", "lights", "highlights"].map(|n| (n, -1.0, 1.0, 0.0))
        );
    }

    #[test]
    fn hue_saturation_has_eighteen_band_parameters_in_order() {
        let t = table(NodeKind::HueSaturation);
        assert_eq!(t.len(), 20);
        assert_eq!(&t[..2], &[("vibrance", -1.0, 1.0, 0.0), ("saturation", 0.0, 2.0, 1.0)]);
        let mut names = Vec::new();
        for band in ["red", "yellow", "green", "cyan", "blue", "magenta"] {
            for ch in ["h", "s", "l"] {
                names.push(format!("{band}_{ch}"));
            }
        }
        for (spec, name) in t[2..].iter().zip(&names) {
            assert_eq!((spec.0, spec.1, spec.2, spec.3), (name.as_str(), -1.0, 1.0, 0.0));
        }
    }

    #[test]
    fn detail_colour_and_geometry_parameter_tables() {
        assert_eq!(
            table(NodeKind::Sharpen),
            vec![("amount", 0.0, 150.0, 40.0), ("radius", 0.5, 3.0, 1.0), ("detail", 0.0, 100.0, 25.0), ("masking", 0.0, 100.0, 0.0)]
        );
        assert_eq!(NodeKind::Sharpen.param_spec("radius").unwrap().unit, "px");
        assert_eq!(
            table(NodeKind::BlackWhite),
            vec![("red", -1.0, 2.0, 0.30), ("green", -1.0, 2.0, 0.59), ("blue", -1.0, 2.0, 0.11)]
        );
        assert_eq!(
            table(NodeKind::LensManual),
            vec![
                ("mode", 0.0, 2.0, 0.0),
                ("distortion", -0.5, 0.5, 0.0),
                ("vignetting", 0.0, 3.0, 0.0),
                ("ca_red", -5.0, 5.0, 0.0),
                ("ca_blue", -5.0, 5.0, 0.0),
                ("lf_distortion", 0.0, 1.0, 1.0),
                ("lf_ca", 0.0, 1.0, 1.0),
                ("lf_vignetting", 0.0, 1.0, 1.0),
                ("lf_distortion_amount", 0.0, 200.0, 100.0),
                ("lf_vignetting_amount", 0.0, 200.0, 100.0)
            ]
        );
        assert_eq!(NodeKind::LensManual.param_spec("vignetting").unwrap().unit, "EV at corner");
        let t = table(NodeKind::Transform);
        assert_eq!(
            t,
            vec![
                ("angle", -45.0, 45.0, 0.0),
                ("rotate", 0.0, 3.0, 0.0),
                ("flip_h", 0.0, 1.0, 0.0),
                ("flip_v", 0.0, 1.0, 0.0),
                ("aspect", 0.0, (CROP_ASPECTS.len() - 1) as f32, 0.0),
                ("aspect_swap", 0.0, 1.0, 0.0),
                ("left", 0.0, 1.0, 0.0),
                ("top", 0.0, 1.0, 0.0),
                ("right", 0.0, 1.0, 1.0),
                ("bottom", 0.0, 1.0, 1.0),
                ("show_all", 0.0, 1.0, 0.0)
            ]
        );
        assert_eq!(
            NodeKind::Transform.param_spec("rotate").unwrap().kind,
            ParamKind::Choice(&["0\u{b0}", "90\u{b0}", "180\u{b0}", "270\u{b0}"])
        );
        assert_eq!(NodeKind::Transform.param_spec("flip_h").unwrap().kind, ParamKind::Toggle);
        // Labels: the fine angle is "Rotate" without a unit, the quarter turns "Orientation".
        let label = |name: &str| NodeKind::Transform.param_spec(name).unwrap();
        assert_eq!((label("angle").label, label("angle").unit), ("Rotate", ""));
        assert_eq!(label("rotate").label, "Orientation");
        // Ratios are written 1:x first, the common ratio only in brackets.
        assert!(CROP_ASPECTS[2..].iter().all(|a| a.starts_with("1:")), "{CROP_ASPECTS:?}");
    }

    #[test]
    fn labels_defaults_and_categories_of_every_kind() {
        let labels = [
            (NodeKind::Develop, "White Balance", "Develop"),
            (NodeKind::HueSaturation, "Colour", "Colour"),
            (NodeKind::Sharpen, "Sharpen", "Detail"),
            (NodeKind::BlackWhite, "Black & White", "Colour"),
            (NodeKind::LensManual, "Lens Correction", "Geometry"),
            (NodeKind::Transform, "Crop / Rotate", "Geometry"),
            (NodeKind::Source, "Source", "Input/Output"),
            (NodeKind::Output, "Output", "Input/Output"),
            (NodeKind::Exposure, "Exposure", "Tone"),
            (NodeKind::Contrast, "Contrast", "Tone"),
            (NodeKind::NoiseReduction, "Noise Reduction", "Detail"),
            (NodeKind::Blur, "Filter", "Detail"),
            (NodeKind::PixelSort, "Pixel Sort", "Effects"),
            (NodeKind::NormalMap, "Normal Map", "Generators"),
            (NodeKind::Generator, "Generator", "Generators"),
            (NodeKind::Lut, "LUT", "Colour"),
            (NodeKind::DepthMap, "Depth Map", "Generators"),
            (NodeKind::Merge, "Merge", "Collection"),
            (NodeKind::PointCurve, "Curves", "Tone"),
            (NodeKind::Layer, "Layer", "Collection"),
            (NodeKind::Export, "Export", "Input/Output"),
            (NodeKind::Draw, "Draw", "Generators"),
            (NodeKind::MetadataSplit, "Metadata Filter", "Collection"),
            (NodeKind::ColorWheels, "Lift / Gamma / Gain", "Colour"),
            (NodeKind::Clarity, "Clarity / Texture", "Detail"),
            (NodeKind::HdrMerge, "HDR Merge", "Collection"),
            (NodeKind::Panorama, "Panorama", "Collection"),
            (NodeKind::ColourRange, "Colour Range", "Generators"),
            (NodeKind::LiveCapture, "Live Capture", "Input/Output"),
            (NodeKind::VirtualWebcam, "Virtual Webcam", "Input/Output"),
            (NodeKind::Stabilize, "Stabilize", "Geometry"),
            (NodeKind::DevelopTone, "Tone", "Tone"),
            (NodeKind::Dehaze, "Dehaze", "Detail"),
            (NodeKind::Timelapse, "Timelapse", "Collection"),
            (NodeKind::Metadata, "Metadata Edit", "Input/Output"),
            (NodeKind::Defringe, "Defringe", "Detail"),
            (NodeKind::AiMask, "AI Mask", "Generators"),
            (NodeKind::SpotRemoval, "Spot Removal", "Detail"),
            (NodeKind::Displace, "Displace", "Geometry"),
        ];
        assert_eq!(labels.len(), NodeKind::ALL.len());
        for (kind, label, category) in labels {
            assert_eq!((kind.label(), kind.category()), (label, category), "{kind:?}");
        }
        // Defaults lie inside their ranges; a fresh node reports them.
        let mut g = Graph::new();
        for kind in NodeKind::ALL {
            let id = g.add_node(kind, [0.0, 0.0]);
            for s in kind.params() {
                assert!(s.min <= s.default && s.default <= s.max, "{kind:?}.{}", s.name);
                assert_eq!(g.node(id).unwrap().param(s.name, A), s.default);
            }
        }
        // Serialized names of existing kinds are unchanged.
        assert_eq!(serde_json::to_string(&NodeKind::Contrast).unwrap(), "\"Contrast\"");
        assert_eq!(serde_json::to_string(&NodeKind::Transform).unwrap(), "\"Transform\"");
    }

    #[test]
    fn ai_mask_node_has_its_parameters_and_an_images_map_output() {
        let specs: Vec<_> = NodeKind::AiMask.params().iter().map(|s| (s.name, s.label, s.min, s.max, s.default)).collect();
        assert_eq!(
            specs,
            [
                ("target", "Target", 0.0, 3.0, 0.0),
                ("quality", "Quality", 0.0, 2.0, 1.0),
                ("refine", "Refine edges", 0.0, 64.0, 4.0),
                ("invert", "Invert", 0.0, 1.0, 0.0),
                ("expand", "Expand / contract", -100.0, 100.0, 0.0),
                ("feather", "Feather", 0.0, 100.0, 0.0),
            ]
        );
        assert_eq!(NodeKind::AiMask.param_spec("target").unwrap().kind, ParamKind::Choice(&["Subject", "Background", "Sky", "Person"]));
        assert_eq!(NodeKind::AiMask.param_spec("quality").unwrap().kind, ParamKind::Choice(&["Low", "Medium", "High"]));
        assert_eq!(NodeKind::AiMask.param_spec("invert").unwrap().kind, ParamKind::Toggle);
        assert_eq!((NodeKind::AiMask.inputs().len(), NodeKind::AiMask.outputs().len()), (1, 1));
        assert_eq!(NodeKind::AiMask.outputs()[0].ty, PortType::Images);
        assert_eq!(serde_json::to_string(&NodeKind::AiMask).unwrap(), "\"AiMask\"");
        // Its output is a plain Images map, so it can feed any exposed intensity input.
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0; 2]);
        let mask = g.add_node(NodeKind::AiMask, [1.0; 2]);
        g.connect(src, mask, 0).unwrap();
        assert_eq!(g.node(mask).unwrap().output_type(0), Some(PortType::Images));
    }

    #[test]
    fn virtual_webcam_is_a_sink_with_fit_and_mirror() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0; 2]);
        let cam = g.add_node(NodeKind::VirtualWebcam, [1.0; 2]);
        g.connect(src, cam, 0).unwrap();
        let n = g.node(cam).unwrap();
        assert_eq!((n.choice("fit", A), n.toggle("mirror", A)), (0, false));
        assert_eq!(NodeKind::VirtualWebcam.params().iter().map(|s| s.name).collect::<Vec<_>>(), ["fit", "mirror"]);
        assert!(NodeKind::VirtualWebcam.outputs().is_empty());
        assert_eq!(serde_json::to_string(&NodeKind::VirtualWebcam).unwrap(), "\"VirtualWebcam\"");
        let back = Graph::from_json(&g.to_json()).unwrap();
        assert_eq!(back.node(cam).unwrap().kind, NodeKind::VirtualWebcam);
    }

    #[test]
    fn stabilize_parameters_tracking_data_and_round_trip() {
        let k = NodeKind::Stabilize;
        assert_eq!((k.label(), k.category(), k.inputs().len(), k.outputs().len()), ("Stabilize", "Geometry", 1, 1));
        assert_eq!(k.data_kind(), Some(DataKind::Tracking));
        for (name, def) in [("mode", 0.0), ("smooth_frames", 25.0), ("reference", 0.0), ("rotation", 1.0), ("scale", 0.0), ("crop", 0.0), ("roi_on", 0.0), ("use_angles", 1.0), ("auto_points", 0.0)] {
            assert_eq!(k.param_spec(name).unwrap().default, def, "{name}");
        }
        assert_eq!(k.param_spec("crop").unwrap().kind, ParamKind::Choice(&["Uniform crop", "Mirror edges", "None"]));
        assert_eq!(serde_json::to_string(&k).unwrap(), "\"Stabilize\"");
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0; 2]);
        let id = g.add_node(k, [1.0; 2]);
        g.connect(src, id, 0).unwrap();
        let mut set = crate::tracking::TrackSet::new(Some(ImageId(7)));
        set.add_point([0.3, 0.4]).unwrap();
        set.add_line([0.0, 0.5], [1.0, 0.52], crate::tracking::LineKind::Horizontal).unwrap();
        assert!(g.node_mut(id).unwrap().set_data(A, Some(NodeData::Tracking(set.clone()))));
        assert!(!g.node_mut(id).unwrap().set_data(A, Some(NodeData::Folder("x".into()))), "wrong kind");
        let mut bad = set.clone();
        bad.points[0].pos = [5.0, 5.0];
        assert!(!g.node_mut(id).unwrap().set_data(A, Some(NodeData::Tracking(bad))));
        let back = Graph::from_json(&g.to_json()).unwrap();
        assert_eq!(back.node(id).unwrap().data(A), Some(&NodeData::Tracking(set)));
    }

    #[test]
    fn dehaze_has_one_amount_and_round_trips() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0; 2]);
        let d = g.add_node(NodeKind::Dehaze, [1.0; 2]);
        g.connect(src, d, 0).unwrap();
        assert_eq!(NodeKind::Dehaze.params().iter().map(|s| (s.name, s.min, s.max, s.default)).collect::<Vec<_>>(), [("amount", -100.0, 100.0, 0.0)]);
        assert_eq!(serde_json::to_string(&NodeKind::Dehaze).unwrap(), "\"Dehaze\"");
        let back = Graph::from_json(&g.to_json()).unwrap();
        assert_eq!(back.node(d).unwrap().kind, NodeKind::Dehaze);
        assert_eq!(back.node(d).unwrap().param("amount", A), 0.0);
    }

    #[test]
    fn defringe_params_defaults_and_round_trip() {
        let table: Vec<_> = NodeKind::Defringe.params().iter().map(|s| (s.name, s.min, s.max, s.default)).collect();
        assert_eq!(
            table,
            [
                ("purple_amount", 0.0, 20.0, 0.0),
                ("purple_hue_lo", 0.0, 360.0, 260.0),
                ("purple_hue_hi", 0.0, 360.0, 320.0),
                ("green_amount", 0.0, 20.0, 0.0),
                ("green_hue_lo", 0.0, 360.0, 70.0),
                ("green_hue_hi", 0.0, 360.0, 130.0),
                ("edge_radius", 0.0, 16.0, 2.0),
            ]
        );
        assert_eq!(serde_json::to_string(&NodeKind::Defringe).unwrap(), "\"Defringe\"");
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0; 2]);
        let d = g.add_node(NodeKind::Defringe, [1.0; 2]);
        g.connect(src, d, 0).unwrap();
        assert!(g.node_mut(d).unwrap().set_param("purple_amount", A, 12.0));
        let back = Graph::from_json(&g.to_json()).unwrap();
        assert_eq!(back.node(d).unwrap().kind, NodeKind::Defringe);
        assert_eq!(back.node(d).unwrap().param("purple_amount", A), 12.0);
    }

    #[test]
    fn retired_grain_and_vignette_kinds_are_not_node_kinds_any_more() {
        // The names live on as presets (groups); a file that still has the kinds is migrated on load.
        for name in ["Grain", "Vignette"] {
            assert!(serde_json::from_str::<NodeKind>(&format!("\"{name}\"")).is_err(), "{name}");
        }
        assert!(NodeKind::ALL.iter().all(|k| !matches!(k.label(), "Grain" | "Vignette")));
    }

    #[test]
    fn old_develop_nodes_with_baseline_and_brightness_load_and_the_keys_are_dropped() {
        let old = r#"{
            "format_version": 1,
            "nodes": {"1": {"id": 1, "kind": "Develop", "mode": "All",
                "all": {"wb": 1, "temperature": 4000.0, "tint": 5.0, "baseline": 0, "baseline_default": 1.0, "brightness": 2.0},
                "individual": {"1": {"temperature": 3000.0, "baseline_default": 1.0, "brightness": -1.0}}, "pos": [0.0, 0.0]}},
            "edges": [], "next_id": 2
        }"#;
        for g in [Graph::from_json(old).unwrap(), Graph::from_json_repaired(old).unwrap().0] {
            let n = g.node(NodeId(1)).unwrap();
            assert_eq!((n.param("temperature", A), n.param("tint", A), n.choice("wb", A)), (4000.0, 5.0, 1));
            let json = g.to_json();
            for name in ["baseline", "baseline_default", "brightness"] {
                assert!(!json.contains(name), "{name} is gone");
            }
            assert!(json.contains("3000"), "the per-image temperature stays");
        }
    }

    #[test]
    fn from_json_rejects_out_of_range_values_for_new_parameters() {
        let g = {
            let mut g = Graph::new();
            for k in NEW_KINDS {
                g.add_node(k, [0.0, 0.0]);
            }
            g
        };
        let load = |kind: NodeKind, param: &str, value: serde_json::Value| {
            let pos = NEW_KINDS.iter().position(|k| *k == kind).unwrap() + 1;
            let mut v: serde_json::Value = serde_json::from_str(&g.to_json()).unwrap();
            v["nodes"][pos.to_string()]["all"][param] = value;
            Graph::from_json(&v.to_string())
        };
        use serde_json::json;
        assert!(load(NodeKind::Develop, "temperature", json!(6500.0)).is_ok());
        assert_rejected(load(NodeKind::Develop, "temperature", json!(1999.0)), "outside 2000..25000");
        assert_rejected(load(NodeKind::Develop, "tint", json!(151.0)), "outside -150..150");
        assert_rejected(load(NodeKind::Develop, "wb", json!(8)), "outside 0..7");
        assert!(load(NodeKind::Develop, "wb", json!(7)).is_ok());
        assert_eq!(WB_PRESETS.len(), WB_OPTIONS.len());
        assert!(WB_PRESETS.iter().zip(WB_OPTIONS).all(|(p, o)| p.0 == *o));
        assert_rejected(load(NodeKind::PointCurve, "darks", json!(-1.5)), "outside -1..1");
        assert_rejected(load(NodeKind::HueSaturation, "magenta_l", json!(1.01)), "outside -1..1");
        assert_rejected(load(NodeKind::Sharpen, "radius", json!(0.4)), "outside 0.5..3");
        assert_rejected(load(NodeKind::Sharpen, "amount", json!(150.5)), "outside 0..150");
        assert_rejected(load(NodeKind::Sharpen, "masking", json!(101.0)), "outside 0..100");
        assert_rejected(load(NodeKind::BlackWhite, "blue", json!(2.5)), "outside -1..2");
        assert_rejected(load(NodeKind::LensManual, "ca_blue", json!(5.5)), "outside -5..5");
        assert_rejected(load(NodeKind::Transform, "angle", json!(46.0)), "outside -45..45");
        assert_rejected(load(NodeKind::Transform, "rotate", json!(4)), "outside 0..3");
        assert_rejected(load(NodeKind::Transform, "rotate", json!(1.5)), "not a whole option");
        assert_rejected(load(NodeKind::Transform, "flip_h", json!(2)), "outside 0..1");
    }

    // ---- collection membership ----------------------------------------

    fn caps(iso: &[(u64, Option<f32>)], flash: &[(u64, bool)]) -> impl Fn(ImageId) -> Option<CaptureInfo> {
        let iso: BTreeMap<u64, Option<f32>> = iso.iter().copied().collect();
        let flash: BTreeMap<u64, bool> = flash.iter().copied().collect();
        move |image: ImageId| {
            iso.get(&image.0).map(|iso| CaptureInfo {
                iso: *iso,
                flash_fired: flash.get(&image.0).copied(),
                ..Default::default()
            })
        }
    }

    // Images: 1 ISO 50, 2 ISO 100, 3 ISO 200, 4 ISO 400, 5 ISO 800, 6 no ISO, 7 unknown to the lookup.
    fn standard_caps() -> impl Fn(ImageId) -> Option<CaptureInfo> {
        caps(
            &[(1, Some(50.0)), (2, Some(100.0)), (3, Some(200.0)), (4, Some(400.0)), (5, Some(800.0)), (6, None)],
            &[(1, true), (2, false)],
        )
    }

    fn members(g: &Graph, node: NodeId, capture: CaptureFn) -> Vec<u64> {
        (1..=7).filter(|i| g.contains(node, ImageId(*i), capture)).collect()
    }

    /// A Metadata Filter (ISO key) with one range `min..=max` on input `input`; its range output is port 0.
    fn filter_node(g: &mut Graph, input: NodeId, min: f32, max: f32) -> NodeId {
        let f = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        g.connect(input, f, 0).unwrap();
        assert!(g.node_mut(f).unwrap().set_data(A, Some(NodeData::Ranges(vec![NamedRange::number("r", min, max)]))));
        f
    }

    /// The images leaving range output 0 of a filter.
    fn kept(g: &Graph, f: NodeId, capture: CaptureFn) -> Vec<u64> {
        port_members(g, f, 0, capture)
    }

    #[test]
    fn membership_follows_the_chain() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let out = g.add_node(NodeKind::Output, [0.0, 0.0]);
        let mask = g.add_node(NodeKind::Generator, [0.0, 0.0]);
        assert_eq!(members(&g, src, &capture), (1..=7).collect::<Vec<_>>());
        assert!(!g.contains(mask, A, &capture), "standalone generators have their own identity");
        assert!(!g.contains(exp, A, &capture), "unconnected required input");
        assert!(!g.contains(NodeId(999), A, &capture), "unknown node");
        g.connect(src, exp, 0).unwrap();
        g.connect(exp, out, 0).unwrap();
        assert_eq!(members(&g, out, &capture), (1..=7).collect::<Vec<_>>());
    }

    #[test]
    fn iso_range_filter_and_its_unmatched_output() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let f = filter_node(&mut g, src, 100.0, 400.0);
        // Inclusive bounds; images 6 (no ISO) and 7 (no capture) are missing -> Unmatched (the default).
        assert_eq!(kept(&g, f, &capture), vec![2, 3, 4]);
        assert_eq!(port_members(&g, f, SPLIT_UNMATCHED_PORT, &capture), vec![1, 5, 6, 7], "what the old Invert kept, plus the missing ones");
    }

    #[test]
    fn missing_metadata_goes_to_unmatched_or_is_excluded() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let f = filter_node(&mut g, src, 100.0, 400.0);
        g.node_mut(f).unwrap().set_param("missing", A, 1.0); // Exclude
        assert_eq!(kept(&g, f, &capture), vec![2, 3, 4]);
        assert_eq!(port_members(&g, f, SPLIT_UNMATCHED_PORT, &capture), vec![1, 5], "6 and 7 have no ISO: on no output");
    }

    #[test]
    fn flash_key_selects_fired_unfired_and_unknown() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let f = filter_node(&mut g, src, 1.0, 1.0);
        g.node_mut(f).unwrap().set_param("measure", A, 4.0);
        assert_eq!(kept(&g, f, &capture), vec![1], "fired only");
        assert!(g.node_mut(f).unwrap().set_data(A, Some(NodeData::Ranges(vec![NamedRange::number("off", 0.0, 0.0)]))));
        assert_eq!(kept(&g, f, &capture), vec![2], "not fired only");
        assert_eq!(port_members(&g, f, SPLIT_UNMATCHED_PORT, &capture), vec![1, 3, 4, 5, 6, 7], "fired and unknown flash are unmatched");
    }

    /// Images 1..=4 with keywords: 1 "Travel|Italy|Rome", 2 "travel" + "Food", 3 none, 4 "Ärger"; 5 and 6 have
    /// no keywords, 7 is unknown to the lookup.
    fn keyword_caps() -> impl Fn(ImageId) -> Option<CaptureInfo> {
        |image: ImageId| {
            let keywords: Vec<String> = match image.0 {
                1 => vec!["Travel|Italy|Rome".into()],
                2 => vec!["Food".into(), "travel".into()],
                4 => vec!["Ärger".into()],
                7 => return None,
                _ => vec![],
            };
            Some(CaptureInfo { keywords, ..Default::default() })
        }
    }

    #[test]
    fn keyword_key_of_the_filter_contains_and_does_not_contain() {
        let capture = keyword_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let f = split_node(&mut g, src, &[("TRAVEL", 0.0, 0.0)]);
        g.node_mut(f).unwrap().set_param("measure", A, 5.0);
        assert_eq!(kept(&g, f, &capture), vec![1, 2], "case-insensitive, any level of the path");
        g.node_mut(f).unwrap().set_param("keyword_op", A, 1.0);
        assert_eq!(kept(&g, f, &capture), vec![3, 4, 5, 6, 7], "images without keywords do not contain it");
        assert!(g.node_mut(f).unwrap().set_data(A, Some(ranges(&[("ärg", 0.0, 0.0)]))));
        assert_eq!(kept(&g, f, &capture), vec![1, 2, 3, 5, 6, 7]);
        // Saved and loaded again (the text is the range name).
        let again = Graph::from_json(&g.to_json()).unwrap();
        assert_eq!(again, g);
    }

    #[test]
    fn edited_measure_reads_the_store_and_pending_images_follow_the_missing_rule() {
        use crate::content::ContentStats;
        use crate::edited_content::EditedStore;
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let f = split_node(&mut g, src, &[("dark", 0.0, 40.0), ("bright", 60.0, 100.0)]);
        {
            let n = g.node_mut(f).unwrap();
            n.set_param("measure", A, Measure::Brightness as usize as f32);
            n.set_param("measure_on", A, 1.0);
        }
        let store = EditedStore::new();
        let node = g.node(f).unwrap();
        // The source values must not be used: the capture says 90 but the store decides.
        let cap = CaptureInfo { brightness: Some(90.0), ..Default::default() };
        assert_eq!(split_value_with(node, A, Some(&cap), &store), Some(SPLIT_UNMATCHED_PORT), "pending: missing rule, Unmatched");
        store.put(f, A, 1, ContentStats { brightness: 20.0, ..Default::default() });
        assert_eq!(split_value_with(node, A, Some(&cap), &store), Some(0), "edited value 20 is in the first range");
        store.put(f, A, 2, ContentStats { brightness: 70.0, ..Default::default() });
        assert_eq!(split_value_with(node, A, Some(&cap), &store), Some(1), "a newer measurement replaces it");
        // Source picture: the capture's value (90) is used and the store is ignored.
        g.node_mut(f).unwrap().set_param("measure_on", A, 0.0);
        let node = g.node(f).unwrap();
        assert_eq!(split_value_with(node, B, Some(&CaptureInfo { brightness: Some(10.0), ..Default::default() }), &store), Some(0));
        // Missing metadata = Exclude: a pending image leaves the filter.
        g.node_mut(f).unwrap().set_param("measure_on", A, 1.0);
        g.node_mut(f).unwrap().set_param("missing", A, 1.0);
        let node = g.node(f).unwrap();
        assert_eq!(split_value_with(node, B, Some(&cap), &store), None, "pending + Exclude");
        // An AI key is never measured on the edited picture.
        g.node_mut(f).unwrap().set_param("measure", A, Measure::Persons as usize as f32);
        let node = g.node(f).unwrap();
        let ai = CaptureInfo { persons: Some(2), ..Default::default() };
        assert_eq!(split_value_with(node, B, Some(&ai), &store), split_value_with(node, B, Some(&ai), &EditedStore::new()), "the store is not consulted");
    }

    #[test]
    fn keyword_key_of_the_split_sends_images_to_the_first_matching_range() {
        let capture = keyword_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let s = split_node(&mut g, src, &[("food", 0.0, 0.0), ("travel", 0.0, 0.0)]);
        g.node_mut(s).unwrap().set_param("measure", A, 5.0);
        assert_eq!(port_members(&g, s, 0, &capture), vec![2]);
        assert_eq!(port_members(&g, s, 1, &capture), vec![1], "image 2 matches both and takes the first range");
        assert_eq!(port_members(&g, s, SPLIT_UNMATCHED_PORT, &capture), vec![3, 4, 5, 6, 7]);
        g.node_mut(s).unwrap().set_param("keyword_op", A, 1.0);
        assert_eq!(port_members(&g, s, 0, &capture), vec![1, 3, 4, 5, 6, 7], "does not contain food");
        assert_eq!(g.output_label(s, 0, A), "food");
        // "Missing metadata: Exclude" does not drop untagged images for the keyword key.
        g.node_mut(s).unwrap().set_param("missing", A, 1.0);
        assert!(g.split_port(s, ImageId(3), &capture).is_some());
    }

    #[test]
    fn filters_chain_by_intersection_and_a_blocked_input_blocks_everything() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let a = filter_node(&mut g, src, 100.0, 800.0);
        let b = filter_node(&mut g, a, 0.0, 400.0);
        assert_eq!(kept(&g, b, &capture), vec![2, 3, 4]);
        let lonely = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        assert_eq!(members(&g, lonely, &capture), Vec::<u64>::new());
    }

    #[test]
    fn merge_unites_branches_in_port_order() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let low = filter_node(&mut g, src, 0.0, 200.0); // images 1, 2, 3
        let high = filter_node(&mut g, src, 200.0, 1_000_000.0); // images 3, 4, 5
        let merge = g.add_node(NodeKind::Merge, [0.0, 0.0]);
        g.connect(low, merge, 0).unwrap();
        g.connect(high, merge, 1).unwrap();

        assert_eq!(members(&g, merge, &capture), vec![1, 2, 3, 4, 5], "6 and 7 are in neither branch");
        let source = |i: u64| g.merge_source(merge, ImageId(i), &capture);
        let candidates = |i: u64| g.merge_candidates(merge, ImageId(i), &capture);
        assert_eq!((source(1), candidates(1)), (Some(0), 1), "only in the first branch");
        assert_eq!((source(3), candidates(3)), (Some(0), 2), "in both: first port wins, flagged as duplicate");
        assert_eq!((source(5), candidates(5)), (Some(1), 1), "only in the second branch");
        assert_eq!((source(6), candidates(6)), (None, 0), "in none");
        assert_eq!(g.merge_source(src, A, &capture), None, "not a Merge");
        assert_eq!(g.merge_candidates(src, A, &capture), 0);
    }

    #[test]
    fn merge_with_gaps_and_no_inputs() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let merge = g.add_node(NodeKind::Merge, [0.0, 0.0]);
        assert!(!g.contains(merge, A, &capture));
        assert_eq!(g.merge_source(merge, A, &capture), None);
        let issues = g.validate();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].node, merge);

        g.connect(src, merge, 2).unwrap(); // port C only; A, B and D stay empty
        assert!(g.validate().is_empty(), "one connected input is enough");
        assert_eq!(g.merge_source(merge, A, &capture), Some(2));
        assert_eq!(g.merge_candidates(merge, A, &capture), 1);
        assert_eq!(g.connect(src, merge, 4), Err(GraphError::NoSuchPort { node: merge, port: 4 }));
    }

    #[test]
    fn individual_mode_thresholds_apply_per_image() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let f = filter_node(&mut g, src, 100.0, 400.0);
        let n = g.node_mut(f).unwrap();
        n.mode = Mode::Individual;
        // Per-image ranges: image 3 (ISO 200) gets a range that no longer holds it, image 1 (ISO 50) one that does.
        assert!(n.set_data(ImageId(3), Some(ranges(&[("r", 100.0, 150.0)]))));
        assert!(n.set_data(ImageId(1), Some(ranges(&[("r", 0.0, 400.0)]))));
        assert_eq!(kept(&g, f, &capture), vec![1, 2, 4]);
    }

    #[test]
    fn capture_ev_delta_at_a_merge_follows_its_first_connected_input() {
        let mut g = Graph::new();
        let s1 = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let s2 = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let c1 = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let c2 = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        g.node_mut(c1).unwrap().set_param("ev_mode", A, 1.0);
        g.node_mut(c2).unwrap().set_param("ev_mode", A, 1.0);
        g.node_mut(c1).unwrap().set_param("ev", A, 1.0);
        g.node_mut(c2).unwrap().set_param("ev", A, 2.0);
        g.connect(s1, c1, 0).unwrap();
        g.connect(s2, c2, 0).unwrap();
        let merge = g.add_node(NodeKind::Merge, [0.0, 0.0]);
        g.connect(c2, merge, 2).unwrap();
        g.connect(c1, merge, 3).unwrap();
        assert_eq!(g.capture_ev_delta(merge, A), 2.0);
        g.connect(c1, merge, 0).unwrap();
        assert_eq!(g.capture_ev_delta(merge, A), 1.0);
    }

    // ---- wave 5: several outputs, node data, split, sub-graphs ------------

    use serde_json::json;

    fn stroke(points: usize) -> BrushStroke {
        BrushStroke { points: vec![[0.5, 0.5]; points].into(), radius: 0.05, hardness: 0.5, flow: 1.0, erase: false, tool: 0, colour: None }
    }

    fn range(name: &str, min: f32, max: f32) -> NamedRange {
        NamedRange::number(name, min, max)
    }

    fn ranges(list: &[(&str, f32, f32)]) -> NodeData {
        NodeData::Ranges(list.iter().map(|(n, lo, hi)| range(n, *lo, *hi)).collect())
    }

    fn split_node(g: &mut Graph, input: NodeId, list: &[(&str, f32, f32)]) -> NodeId {
        let s = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        g.connect(input, s, 0).unwrap();
        assert!(g.node_mut(s).unwrap().set_data(A, Some(ranges(list))));
        s
    }

    fn port_members(g: &Graph, node: NodeId, port: usize, capture: CaptureFn) -> Vec<u64> {
        (1..=7).filter(|i| g.contains_output(node, port, ImageId(*i), capture)).collect()
    }

    /// Nodes: 1 PointCurve, 2 Draw, 3 MetadataSplit, 4 Exposure.
    fn data_graph() -> Graph {
        let mut g = Graph::new();
        let curve = g.add_node(NodeKind::PointCurve, [0.0, 0.0]);
        let brush = g.add_node(NodeKind::Draw, [1.0, 0.0]);
        let split = g.add_node(NodeKind::MetadataSplit, [2.0, 0.0]);
        g.add_node(NodeKind::Exposure, [3.0, 0.0]);
        assert!(g.node_mut(curve).unwrap().set_data(A, Some(NodeData::Curve(vec![[0.0, 0.0], [0.5, 0.7], [1.0, 1.0]]))));
        assert!(g.node_mut(brush).unwrap().set_data(A, Some(NodeData::Strokes(vec![stroke(3)]))));
        assert!(g.node_mut(split).unwrap().set_data(A, Some(ranges(&[("dark", 0.0, 100.0), ("bright", 100.0, 800.0)]))));
        g
    }

    fn load_data_edited(edit: impl FnOnce(&mut serde_json::Value)) -> Result<Graph, GraphError> {
        let mut v: serde_json::Value = serde_json::from_str(&data_graph().to_json()).unwrap();
        edit(&mut v);
        Graph::from_json(&v.to_string())
    }

    #[test]
    fn old_files_load_and_equal_the_same_graph_built_through_the_api() {
        let old = r#"{
            "format_version": 1,
            "nodes": {
                "1": {"id": 1, "kind": "Source", "mode": "All", "all": {}, "individual": {}, "pos": [0.0, 0.0]},
                "2": {"id": 2, "kind": "Exposure", "mode": "All", "all": {"ev": 1.0}, "individual": {}, "pos": [1.0, 0.0]},
                "3": {"id": 3, "kind": "Saturation", "mode": "Individual", "all": {}, "individual": {"4": {"amount": 1.5}}, "pos": [2.0, 0.0]}
            },
            "edges": [{"from": 1, "to": 2, "to_port": 0}, {"from": 2, "to": 3, "to_port": 0}],
            "next_id": 4
        }"#;
        let loaded = Graph::from_json(old).unwrap();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [1.0, 0.0]);
        let sat = g.add_node(NodeKind::HueSaturation, [2.0, 0.0]);
        g.connect(src, exp, 0).unwrap();
        g.connect(exp, sat, 0).unwrap();
        g.node_mut(exp).unwrap().set_param("ev", A, 1.0);
        let n = g.node_mut(sat).unwrap();
        n.mode = Mode::Individual;
        n.set_param("saturation", ImageId(4), 1.5);
        assert_eq!(loaded, g);
        assert_eq!(loaded.edges()[0].from_port, 0);
        // Old features serialize without any of the new keys.
        let text = g.to_json();
        assert!(!text.contains("from_port") && !text.contains("\"data\"") && !text.contains("individual_data"), "{text}");
        assert_eq!(Graph::from_json(&text), Ok(g));
    }

    #[test]
    fn connect_is_connect_ports_with_output_zero() {
        let mut a = Graph::new();
        let mut b = Graph::new();
        for g in [&mut a, &mut b] {
            g.add_node(NodeKind::Source, [0.0, 0.0]);
            g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        }
        a.connect(NodeId(1), NodeId(2), 0).unwrap();
        b.connect_ports(NodeId(1), 0, NodeId(2), 0).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.input_edge(NodeId(2), 0), Some((NodeId(1), 0)));
        assert_eq!(a.input_edge(NodeId(2), 1), None);
        assert_eq!(a.input_of(NodeId(2), 0), Some(NodeId(1)));
    }

    #[test]
    fn output_ports_are_checked_when_connecting() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let split = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let sharpen = g.add_node(NodeKind::Sharpen, [0.0, 0.0]);
        let brush = g.add_node(NodeKind::Draw, [0.0, 0.0]);
        let out = g.add_node(NodeKind::Output, [0.0, 0.0]);
        g.connect(src, split, 0).unwrap();

        assert_eq!(g.connect_ports(split, 13, exp, 0), Err(GraphError::NoSuchPort { node: split, port: 13 }));
        assert_eq!(g.connect_ports(src, 1, exp, 0), Err(GraphError::NoSuchPort { node: src, port: 1 }));
        assert_eq!(g.connect_ports(out, 0, exp, 0), Err(GraphError::NoOutput(out)));
        assert_eq!(g.connect_ports(brush, 1, sharpen, 1), Err(GraphError::NoSuchPort { node: brush, port: 1 }));
        for port in 0..=SPLIT_UNMATCHED_PORT {
            assert_eq!(g.connect_ports(split, port, exp, 0), Ok(()), "port {port}");
            assert_eq!(g.input_edges(exp, 0).last().map(|e| (e.from, e.from_port)), Some((split, port)));
            assert_eq!(g.edges().len(), port + 2);
        }
        let amount = g.expose_parameter(sharpen, "amount", PortType::Images).unwrap();
        assert_eq!(g.connect_ports(split, 3, sharpen, amount), Ok(()));
        assert_eq!(g.connect_ports(brush, 0, sharpen, amount), Ok(()));
        assert_eq!(g.connect_ports(brush, 0, sharpen, 0), Ok(()));
        // Feeding a split from its own output loops.
        assert_eq!(g.connect_ports(split, 2, split, 0), Err(GraphError::WouldCycle));
        g.connect_ports(split, SPLIT_UNMATCHED_PORT, sharpen, 0).unwrap();
        assert_eq!(Graph::from_json(&g.to_json()), Ok(g.clone()));
        assert!(g.to_json().contains("\"from_port\": 12"));
    }

    #[test]
    fn from_json_checks_output_ports() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let split = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let brush = g.add_node(NodeKind::Draw, [0.0, 0.0]);
        g.connect(src, split, 0).unwrap();
        g.connect_ports(split, 5, exp, 0).unwrap();
        let ev = g.expose_parameter(exp, "ev", PortType::Images).unwrap();
        g.connect(brush, exp, ev).unwrap();
        let load = |edit: &dyn Fn(&mut serde_json::Value)| {
            let mut v: serde_json::Value = serde_json::from_str(&g.to_json()).unwrap();
            edit(&mut v);
            Graph::from_json(&v.to_string())
        };
        assert!(load(&|_| {}).is_ok());
        // Edge 1 is split(2) port 5 -> exposure(3); edge 2 is brush(4) -> exposure port 1.
        assert_rejected(load(&|v| v["edges"][1]["from_port"] = json!(13)), "no output port 13");
        assert_rejected(load(&|v| v["edges"][0]["from_port"] = json!(1)), "no output port 1");
        assert_rejected(load(&|v| v["edges"][2]["from_port"] = json!(1)), "no output port 1");
        assert_rejected(load(&|v| v["edges"][1]["from_port"] = json!(-1)), "");
    }

    #[test]
    fn outputs_are_consistent_with_output_for_every_kind() {
        for kind in NodeKind::ALL {
            let outs = kind.outputs();
            assert_eq!(kind.output(), outs.first().map(|o| o.ty), "{kind:?}");
            match kind {
                NodeKind::Output | NodeKind::Export | NodeKind::VirtualWebcam => assert!(outs.is_empty()),
                NodeKind::MetadataSplit => {
                    assert_eq!(outs.len(), 13);
                    let labels: Vec<String> = outs.iter().map(|o| o.label.to_owned()).collect();
                    let mut want: Vec<String> = (1..=12).map(|i| format!("Range {i}")).collect();
                    want.push("Unmatched".to_owned());
                    assert_eq!(labels, want);
                    assert!(outs.iter().all(|o| o.ty == PortType::Images));
                }
                _ => assert_eq!(outs.len(), 1, "{kind:?}"),
            }
        }
        assert_eq!(NodeKind::Draw.output(), Some(PortType::Images));
        assert_eq!(NodeKind::PointCurve.output(), Some(PortType::Images));
    }

    #[test]
    fn data_kind_per_node_kind() {
        for kind in NodeKind::ALL {
            let expected = match kind {
                NodeKind::Generator => Some(DataKind::GradientRamp),
                NodeKind::PointCurve => Some(DataKind::Curve),
                NodeKind::Draw => Some(DataKind::Strokes),
                NodeKind::MetadataSplit => Some(DataKind::Ranges),
                NodeKind::Source => Some(DataKind::Folder),
                NodeKind::Timelapse => Some(DataKind::Timelapse),
                NodeKind::Export => Some(DataKind::Export),
                NodeKind::Lut => Some(DataKind::LutFile),
                NodeKind::Stabilize => Some(DataKind::Tracking),
                NodeKind::Metadata => Some(DataKind::MetaEdits),
                NodeKind::SpotRemoval => Some(DataKind::Spots),
                _ => None,
            };
            assert_eq!(kind.data_kind(), expected, "{kind:?}");
            assert_eq!(kind.data_kinds().first().copied(), expected, "{kind:?}");
        }
    }

    #[test]
    fn the_three_new_kinds_have_the_specified_shape() {
        let c = NodeKind::PointCurve;
        assert_eq!((c.label(), c.category()), ("Curves", "Tone"));
        assert_eq!(c.inputs().len(), 1);
        assert_eq!((c.inputs()[0].ty, c.inputs()[0].required), (PortType::Images, true));
        let ch = c.param_spec("channel").unwrap();
        assert_eq!(
            ch.kind,
            ParamKind::Choice(&["Luminance", "Red", "Green", "Blue", "Sat vs Sat", "Hue vs Hue", "Hue vs Sat"])
        );
        assert_eq!(ch.default, 0.0);
        let mode = c.param_spec("curve_mode").unwrap();
        assert_eq!(mode.kind, ParamKind::Choice(&["Points", "Parametric"]));
        assert_eq!(mode.default, 0.0);
        assert_eq!(default_curve(), NodeData::Curve(vec![[0.0, 0.0], [1.0, 1.0]]));
        let mut g = Graph::new();
        let curve_node = g.add_node(c, [0.0, 0.0]);
        assert!(g.node_mut(curve_node).unwrap().set_data(A, Some(default_curve())));

        let b = NodeKind::Draw;
        assert_eq!((b.label(), b.category()), ("Draw", "Generators"));
        assert_eq!(b.inputs(), OPTIONAL_IMAGE_INPUTS);
        assert_eq!(b.params(), DRAW_PARAMS);

        let s = NodeKind::MetadataSplit;
        assert_eq!((s.label(), s.category()), ("Metadata Filter", "Collection"));
        assert_eq!(s.inputs().len(), 1);
        assert_eq!(s.param_spec("measure").unwrap().kind, ParamKind::Choice(&Measure::LABELS));
        assert_eq!(s.param_spec("missing").unwrap().kind, ParamKind::Choice(&["Unmatched", "Exclude"]));
        // Appended params keep their place: keyword_op (#141), then measure_on (#143, content keys).
        let names: Vec<&str> = s.params().iter().map(|p| p.name).collect();
        assert_eq!(names, ["measure", "missing", "keyword_op", "measure_on"]);
        assert_eq!(s.param_spec("keyword_op").unwrap().kind, ParamKind::Choice(&["contains", "does not contain"]));
        let on = s.param_spec("measure_on").unwrap();
        assert_eq!((on.kind, on.default), (ParamKind::Choice(MEASURE_ON_OPTIONS), 0.0));
        assert!(NodeKind::ALL.contains(&c) && NodeKind::ALL.contains(&b) && NodeKind::ALL.contains(&s));
        assert_eq!(NodeKind::ALL.len(), 39);
    }

    #[test]
    fn set_data_enforces_the_curve_limits() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::PointCurve, [0.0, 0.0]);
        let n = g.node_mut(id).unwrap();
        let curve = |p: &[[f32; 2]]| Some(NodeData::Curve(p.to_vec()));
        assert!(n.data(A).is_none(), "no data means identity");
        assert!(n.set_data(A, curve(&[[0.0, 0.0], [1.0, 1.0]])));
        assert!(n.set_data(A, curve(&[[0.0, 1.0], [0.25, 0.0], [1.0, 0.5]])));
        let before = n.data(A).cloned();
        assert!(!n.set_data(A, curve(&[[0.5, 0.5]])), "one point");
        assert!(!n.set_data(A, curve(&[])), "no points");
        assert!(!n.set_data(A, curve(&[[0.0, 0.0], [0.5, 0.5], [0.5, 0.6]])), "x must strictly increase");
        assert!(!n.set_data(A, curve(&[[0.0, 0.0], [0.6, 0.5], [0.5, 0.6]])), "x going back");
        assert!(!n.set_data(A, curve(&[[0.0, 0.0], [1.1, 1.0]])), "x above 1");
        assert!(!n.set_data(A, curve(&[[-0.1, 0.0], [1.0, 1.0]])), "x below 0");
        assert!(!n.set_data(A, curve(&[[0.0, 0.0], [1.0, 1.5]])), "y above 1");
        assert!(!n.set_data(A, curve(&[[0.0, -0.5], [1.0, 1.0]])), "y below 0");
        assert!(!n.set_data(A, curve(&[[0.0, 0.0], [f32::NAN, 1.0]])));
        assert!(!n.set_data(A, curve(&[[0.0, f32::INFINITY], [1.0, 1.0]])));
        let many = |k: usize| (0..k).map(|i| [i as f32 / 40.0, 0.5]).collect::<Vec<_>>();
        assert!(n.set_data(A, curve(&many(32))));
        assert!(!n.set_data(A, curve(&many(33))), "33 points");
        assert_eq!(n.data(A), Some(&NodeData::Curve(many(32))), "a rejected call leaves the data alone");
        assert_ne!(before, n.data(A).cloned());
        // Wrong kinds.
        assert!(!n.set_data(A, Some(NodeData::Strokes(vec![]))));
        assert!(!n.set_data(A, Some(ranges(&[]))));
        // None removes.
        assert!(n.set_data(A, None));
        assert!(n.data(A).is_none());
    }

    #[test]
    fn set_data_enforces_the_stroke_limits_and_clamps() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::Draw, [0.0, 0.0]);
        let n = g.node_mut(id).unwrap();
        let strokes = |s: Vec<BrushStroke>| Some(NodeData::Strokes(s));
        assert!(n.set_data(A, strokes(vec![])));
        assert!(n.set_data(A, strokes(vec![stroke(0), stroke(1), stroke(20_000)])));
        assert!(!n.set_data(A, strokes(vec![stroke(20_001)])), "too many points in one stroke");
        assert!(n.set_data(A, strokes(vec![stroke(1); 2_000])));
        assert!(!n.set_data(A, strokes(vec![stroke(1); 2_001])), "too many strokes");

        let mut s = stroke(2);
        s.radius = 9.0;
        s.hardness = -1.0;
        s.flow = 3.0;
        assert!(n.set_data(B, strokes(vec![s.clone()])));
        let Some(NodeData::Strokes(stored)) = n.data(B) else { panic!("no strokes") };
        assert_eq!((stored[0].radius, stored[0].hardness, stored[0].flow), (0.5, 0.0, 1.0));
        s.radius = 0.0;
        assert!(n.set_data(B, strokes(vec![s.clone()])));
        let Some(NodeData::Strokes(stored)) = n.data(B) else { panic!("no strokes") };
        assert_eq!(stored[0].radius, 0.0005);

        // Points may slightly exceed the image but must be finite.
        s.radius = 0.1;
        s.points = vec![[-0.1, 1.2]].into();
        assert!(n.set_data(B, strokes(vec![s.clone()])));
        for bad in [[f32::NAN, 0.0], [0.0, f32::INFINITY]] {
            s.points = vec![bad].into();
            assert!(!n.set_data(B, strokes(vec![s.clone()])), "{bad:?}");
        }
        s.points = vec![[0.5, 0.5]].into();
        for set in [|s: &mut BrushStroke| s.radius = f32::NAN, |s: &mut BrushStroke| s.flow = f32::NAN, |s: &mut BrushStroke| s.hardness = f32::NAN] {
            let mut t = s.clone();
            set(&mut t);
            assert!(!n.set_data(B, strokes(vec![t])));
        }
        assert!(!n.set_data(B, Some(default_curve())), "wrong kind");
    }

    #[test]
    fn set_data_enforces_the_range_limits() {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        let n = g.node_mut(id).unwrap();
        assert!(n.set_data(A, Some(ranges(&[]))));
        assert!(n.set_data(A, Some(ranges(&[("a", 0.0, 0.0)]))), "min == max is a point range");
        let twelve: Vec<(String, f32, f32)> = (0..12).map(|i| (format!("r{i}"), i as f32, i as f32 + 1.0)).collect();
        let as_data = |v: &[(String, f32, f32)]| NodeData::Ranges(v.iter().map(|(n, lo, hi)| range(n, *lo, *hi)).collect());
        assert!(n.set_data(A, Some(as_data(&twelve))), "12 ranges");
        let mut thirteen = twelve.clone();
        thirteen.push(("r12".to_owned(), 12.0, 13.0));
        assert!(!n.set_data(A, Some(as_data(&thirteen))), "13 ranges");
        assert!(n.set_data(A, Some(ranges(&[("", 0.0, 1.0), ("", 2.0, 3.0)]))), "unnamed ranges are fine (the output keeps its Range n label)");
        assert!(n.set_data(A, Some(ranges(&[(&"x".repeat(40), 0.0, 1.0)]))));
        assert!(!n.set_data(A, Some(ranges(&[(&"x".repeat(41), 0.0, 1.0)]))), "41 characters");
        let umlauts = "\u{e4}".repeat(40);
        assert!(n.set_data(A, Some(ranges(&[(&umlauts, 0.0, 1.0)]))), "40 characters, not bytes");
        assert!(!n.set_data(A, Some(ranges(&[("a", 0.0, 1.0), ("a", 2.0, 3.0)]))), "names are unique");
        assert!(n.set_data(A, Some(ranges(&[("a", 2.0, 1.0)]))), "min > max is stored (a wrapping Hue range); the editors check it per key");
        assert!(!n.set_data(A, Some(ranges(&[("a", f32::NAN, 1.0)]))));
        assert!(!n.set_data(A, Some(ranges(&[("a", 0.0, f32::INFINITY)]))));
        let mut r = range("t", 0.0, 0.0);
        r.choices = vec![1, 2];
        r.from = Some(1_700_000_000_000);
        assert!(n.set_data(A, Some(NodeData::Ranges(vec![r.clone()]))));
        r.choices = vec![200];
        assert!(!n.set_data(A, Some(NodeData::Ranges(vec![r.clone()]))), "option index out of range");
        r.choices.clear();
        r.to = Some(i64::MAX);
        assert!(!n.set_data(A, Some(NodeData::Ranges(vec![r]))), "time out of range");
        assert!(!n.set_data(A, Some(NodeData::Curve(vec![[0.0, 0.0], [1.0, 1.0]]))), "wrong kind");
        // Kinds without data refuse everything.
        let e = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        assert!(!g.node_mut(e).unwrap().set_data(A, Some(default_curve())));
        assert!(g.node(e).unwrap().data(A).is_none());
    }

    #[test]
    fn from_json_rejects_the_same_data_violations() {
        let bad = |node: &str, field: &str, image: bool, data: serde_json::Value, needle: &str| {
            let r = load_data_edited(|v| {
                if image {
                    v["nodes"][node][field]["1"] = data;
                } else {
                    v["nodes"][node][field] = data;
                }
            });
            assert_rejected(r, needle);
        };
        assert!(load_data_edited(|_| {}).is_ok());
        let pts = |n: usize| (0..n).map(|i| json!([i as f32 / 64.0, 0.5])).collect::<Vec<_>>();
        for (field, image) in [("data", false), ("individual_data", true)] {
            bad("1", field, image, json!({"Curve": [[0.5, 0.5]]}), "curve has 1 points");
            bad("1", field, image, json!({"Curve": pts(33)}), "curve has 33 points");
            bad("1", field, image, json!({"Curve": [[0.0, 0.0], [0.5, 0.5], [0.5, 0.6]]}), "strictly increasing");
            bad("1", field, image, json!({"Curve": [[0.0, 0.0], [1.5, 1.0]]}), "outside 0..1");
            bad("1", field, image, json!({"Curve": [[0.0, -0.2], [1.0, 1.0]]}), "outside 0..1");
            bad("1", field, image, json!({"Strokes": []}), "takes Curve data");
            let stroke_json = |points: usize, radius: f32, hardness: f32, flow: f32| {
                json!({"points": vec![json!([0.5, 0.5]); points], "radius": radius, "hardness": hardness, "flow": flow, "erase": false})
            };
            bad("2", field, image, json!({"Strokes": vec![stroke_json(1, 0.1, 0.5, 0.5); 2001]}), "2001 strokes exceed");
            bad("2", field, image, json!({"Strokes": [stroke_json(20_001, 0.1, 0.5, 0.5)]}), "20001 points");
            bad("2", field, image, json!({"Strokes": [stroke_json(1, 0.9, 0.5, 0.5)]}), "radius");
            bad("2", field, image, json!({"Strokes": [stroke_json(1, 0.0, 0.5, 0.5)]}), "radius");
            bad("2", field, image, json!({"Strokes": [stroke_json(1, 0.1, 1.5, 0.5)]}), "hardness or flow");
            bad("2", field, image, json!({"Strokes": [stroke_json(1, 0.1, 0.5, -0.5)]}), "hardness or flow");
            bad("2", field, image, json!({"Curve": [[0.0, 0.0], [1.0, 1.0]]}), "takes Strokes data");
            let r = |name: &str, lo: f32, hi: f32| json!({"name": name, "min": lo, "max": hi});
            bad("3", field, image, json!({"Ranges": (0..13).map(|i| r(&format!("r{i}"), 0.0, 1.0)).collect::<Vec<_>>()}), "13 ranges exceed");
            bad("3", field, image, json!({"Ranges": [r(&"y".repeat(41), 0.0, 1.0)]}), "at most 40 characters");
            bad("3", field, image, json!({"Ranges": [r("a", 0.0, 1.0), r("a", 1.0, 2.0)]}), "used twice");
            bad("3", field, image, json!({"Curve": [[0.0, 0.0], [1.0, 1.0]]}), "takes Ranges data");
            bad("4", field, image, json!({"Curve": [[0.0, 0.0], [1.0, 1.0]]}), "takes no data");
        }
        // Not representable at all.
        let r = load_data_edited(|v| v["nodes"]["1"]["data"] = json!({"Curve": [[0.0, 0.0], [1e39, 1.0]]}));
        assert!(matches!(r, Err(GraphError::Parse(_))), "{r:?}");
        let r = load_data_edited(|v| v["nodes"]["1"]["data"] = json!({"Blob": []}));
        assert!(matches!(r, Err(GraphError::Parse(_))), "{r:?}");
    }

    #[test]
    fn data_follows_the_all_individual_semantics() {
        let curve = |y: f32| Some(NodeData::Curve(vec![[0.0, 0.0], [0.5, y], [1.0, 1.0]]));
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::PointCurve, [0.0, 0.0]);
        let n = g.node_mut(id).unwrap();
        assert_eq!((n.individual_count(), n.has_individual(A)), (0, false));

        // All mode: one curve for everybody.
        assert!(n.set_data(A, curve(0.6)));
        assert_eq!(n.data(A), n.data(B));
        assert!(!n.has_individual_data(A) && !n.has_individual(A));

        // Individual mode: A gets its own, B inherits.
        n.mode = Mode::Individual;
        assert!(n.set_data(A, curve(0.8)));
        assert_eq!(n.data(A), curve(0.8).as_ref());
        assert_eq!(n.data(B), curve(0.6).as_ref());
        assert!(n.has_individual_data(A) && n.has_individual(A) && !n.has_individual(B));
        assert_eq!(n.individual_count(), 1);

        // Switching modes never discards anything.
        n.mode = Mode::All;
        assert_eq!(n.data(A), curve(0.6).as_ref());
        assert!(n.has_individual_data(A), "stored data survives while in All mode");
        n.mode = Mode::Individual;
        assert_eq!(n.data(A), curve(0.8).as_ref());

        // Parameters and data count as one set of per-image edits.
        n.set_param("channel", B, 2.0);
        assert_eq!(n.individual_count(), 2);
        n.set_param("channel", A, 1.0);
        assert_eq!(n.individual_count(), 2, "A has both a value and data but counts once");
        assert!(n.has_individual(B) && !n.has_individual_data(B));

        // Removing in Individual mode removes only the image's data.
        assert!(n.set_data(A, None));
        assert_eq!(n.data(A), curve(0.6).as_ref());
        assert!(n.has_individual(A), "A still has its parameter value");
        assert!(n.set_data(A, curve(0.9)));
        n.clear_individual(A);
        assert_eq!((n.data(A), n.param("channel", A)), (curve(0.6).as_ref(), 0.0));
        assert!(!n.has_individual(A) && !n.has_individual_data(A));
        assert_eq!(n.individual_count(), 1);
        n.clear_individual(B);
        assert_eq!(n.individual_count(), 0);

        // None in All mode drops the All data.
        n.mode = Mode::All;
        assert!(n.set_data(A, None));
        assert!(n.data(A).is_none() && n.data(B).is_none());
        // A data-only individual image is reported by the count.
        n.mode = Mode::Individual;
        assert!(n.set_data(B, curve(0.7)));
        assert_eq!((n.individual_count(), n.has_individual(B)), (1, true));
    }

    #[test]
    fn draw_starts_in_individual_mode() {
        let mut g = Graph::new();
        for kind in NodeKind::ALL {
            let id = g.add_node(kind, [0.0, 0.0]);
            let expected = if matches!(kind, NodeKind::Draw | NodeKind::SpotRemoval) { Mode::Individual } else { Mode::All };
            assert_eq!(g.node(id).unwrap().mode, expected, "{kind:?}");
        }
        let brush = g.add_node(NodeKind::Draw, [0.0, 0.0]);
        let n = g.node_mut(brush).unwrap();
        assert!(n.set_data(A, Some(NodeData::Strokes(vec![stroke(2)]))));
        assert!(n.data(A).is_some(), "painted for A");
        assert!(n.data(B).is_none(), "B is untouched");
        let capture = |_: ImageId| None;
        assert!(!g.contains(brush, B, &capture));
        assert!(g.contains(brush, ImageId(u64::MAX - brush.0), &capture));
        let source = g.add_node(NodeKind::Source, [0.0; 2]);
        g.connect(source, brush, 0).unwrap();
        assert!(g.contains(brush, B, &capture));
        assert_eq!(Graph::from_json(&g.to_json()), Ok(g));
    }

    #[test]
    fn data_round_trips_through_json_in_both_scopes() {
        let mut g = data_graph();
        let curve = g.nodes().next().unwrap().id;
        let n = g.node_mut(curve).unwrap();
        n.set_data(A, Some(NodeData::Curve(vec![[0.0, 0.1], [1.0, 0.9]])));
        n.mode = Mode::Individual;
        n.set_data(B, Some(default_curve()));
        let text = g.to_json();
        assert!(text.contains("individual_data") && text.contains("\"data\""));
        assert_eq!(Graph::from_json(&text), Ok(g));
    }

    #[test]
    fn output_labels_name_split_ranges() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let split = split_node(&mut g, src, &[("Low", 0.0, 100.0), ("High", 100.0, 800.0)]);
        assert_eq!(g.output_label(split, 0, A), "Low");
        assert_eq!(g.output_label(split, 1, A), "High");
        assert_eq!(g.output_label(split, 2, A), "Range 3", "undefined ranges keep the static label");
        assert_eq!(g.output_label(split, 5, A), "Range 6");
        assert_eq!(g.output_label(split, 11, A), "Range 12");
        assert_eq!(g.output_label(split, SPLIT_UNMATCHED_PORT, A), "Unmatched");
        assert_eq!(g.output_label(split, 13, A), "");
        assert_eq!(g.output_label(NodeId(99), 0, A), "");
        assert_eq!(g.output_label(src, 0, A), "Images");
        let brush = g.add_node(NodeKind::Draw, [0.0, 0.0]);
        assert_eq!(g.output_label(brush, 0, A), "Images");
        // Individual ranges are per image.
        let n = g.node_mut(split).unwrap();
        n.mode = Mode::Individual;
        n.set_data(B, Some(ranges(&[("Only", 0.0, 1.0)])));
        assert_eq!((g.output_label(split, 0, B), g.output_label(split, 1, B)), ("Only".to_owned(), "Range 2".to_owned()));
        assert_eq!(g.output_label(split, 0, A), "Low");
    }

    #[test]
    fn split_sends_each_image_through_exactly_one_port() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let split = split_node(&mut g, src, &[("low", 0.0, 100.0), ("mid", 250.0, 400.0)]);
        // 1 (50) and 2 (100) low; 3 (200) lies in no range; 4 (400) mid; 5 (800) none; 6, 7 have no ISO.
        let port = |i: u64| g.split_port(split, ImageId(i), &capture);
        let u = SPLIT_UNMATCHED_PORT;
        assert_eq!(
            (port(1), port(2), port(3), port(4), port(5), port(6), port(7)),
            (Some(0), Some(0), Some(u), Some(1), Some(u), Some(u), Some(u))
        );
        assert_eq!(port_members(&g, split, 0, &capture), vec![1, 2]);
        assert_eq!(port_members(&g, split, 1, &capture), vec![4]);
        assert_eq!(port_members(&g, split, u, &capture), vec![3, 5, 6, 7]);
        for dead in 2..12 {
            assert!(port_members(&g, split, dead, &capture).is_empty(), "undefined range {dead}");
        }
        assert!(port_members(&g, split, u + 1, &capture).is_empty(), "no such port");
        assert_eq!(members(&g, split, &capture), (1..=7).collect::<Vec<_>>(), "contains(split) = in the input");
        let total: usize = (0..=u).map(|p| port_members(&g, split, p, &capture).len()).sum();
        assert_eq!(total, 7);
        assert_eq!(g.split_port(src, A, &capture), None, "not a split");
        assert_eq!(g.split_port(NodeId(99), A, &capture), None);
        // Single-output nodes only have port 0.
        assert!(g.contains_output(src, 0, A, &capture));
        assert!(!g.contains_output(src, 1, A, &capture));
    }

    #[test]
    fn overlapping_ranges_first_one_wins() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let split = split_node(&mut g, src, &[("wide", 0.0, 400.0), ("narrow", 100.0, 200.0), ("rest", 100.0, 1000.0)]);
        assert_eq!(port_members(&g, split, 0, &capture), vec![1, 2, 3, 4]);
        assert!(port_members(&g, split, 1, &capture).is_empty(), "fully shadowed by the first range");
        assert_eq!(port_members(&g, split, 2, &capture), vec![5]);
        assert_eq!(g.split_port(split, ImageId(2), &capture), Some(0), "bounds are inclusive");
    }

    #[test]
    fn missing_values_follow_the_missing_option() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let split = split_node(&mut g, src, &[("all", 0.0, 1_000_000.0)]);
        assert_eq!(port_members(&g, split, SPLIT_UNMATCHED_PORT, &capture), vec![6, 7], "Unmatched is the default");
        assert_eq!(g.split_port(split, ImageId(6), &capture), Some(SPLIT_UNMATCHED_PORT));
        g.node_mut(split).unwrap().set_param("missing", A, 1.0); // Exclude
        assert_eq!(g.split_port(split, ImageId(6), &capture), None, "no ISO");
        assert_eq!(g.split_port(split, ImageId(7), &capture), None, "no capture info");
        assert_eq!(port_members(&g, split, 0, &capture), vec![1, 2, 3, 4, 5]);
        assert!(port_members(&g, split, SPLIT_UNMATCHED_PORT, &capture).is_empty());
        assert!((0..=SPLIT_UNMATCHED_PORT).all(|p| !port_members(&g, split, p, &capture).contains(&6)));
    }

    #[test]
    fn images_outside_the_input_collection_leave_through_no_port() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let filter = filter_node(&mut g, src, 100.0, 400.0); // images 2, 3, 4
        let split = split_node(&mut g, filter, &[("a", 0.0, 200.0), ("b", 200.0, 1000.0)]);
        assert_eq!(port_members(&g, split, 0, &capture), vec![2, 3]);
        assert_eq!(port_members(&g, split, 1, &capture), vec![4]);
        assert!(port_members(&g, split, SPLIT_UNMATCHED_PORT, &capture).is_empty(), "6 and 7 are not in the input at all");
        assert_eq!(g.split_port(split, ImageId(1), &capture), None);
        assert_eq!(g.split_port(split, ImageId(5), &capture), None);
        assert_eq!(members(&g, split, &capture), vec![2, 3, 4]);
        // An unconnected split carries nothing.
        let lonely = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        assert_eq!(g.split_port(lonely, A, &capture), None);
        assert!(!g.contains(lonely, A, &capture));
    }

    #[test]
    fn consumers_follow_their_input_port() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let split = split_node(&mut g, src, &[("low", 0.0, 100.0), ("high", 400.0, 1000.0)]);
        let low = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        let high = g.add_node(NodeKind::Contrast, [0.0, 0.0]);
        let rest = g.add_node(NodeKind::HueSaturation, [0.0, 0.0]);
        let undefined = g.add_node(NodeKind::Blur, [0.0, 0.0]);
        let out = g.add_node(NodeKind::Output, [0.0, 0.0]);
        g.connect_ports(split, 0, low, 0).unwrap();
        g.connect_ports(split, 1, high, 0).unwrap();
        g.connect_ports(split, SPLIT_UNMATCHED_PORT, rest, 0).unwrap();
        g.connect_ports(split, 4, undefined, 0).unwrap();
        g.connect(low, out, 0).unwrap();
        assert_eq!(members(&g, low, &capture), vec![1, 2]);
        assert_eq!(members(&g, high, &capture), vec![4, 5]);
        assert_eq!(members(&g, rest, &capture), vec![3, 6, 7]);
        assert_eq!(members(&g, undefined, &capture), Vec::<u64>::new(), "range 5 is not defined");
        assert_eq!(members(&g, out, &capture), vec![1, 2], "membership continues down the chain");
        // The same node on the other branch of a merge still resolves per edge.
        let merge = g.add_node(NodeKind::Merge, [0.0, 0.0]);
        g.connect(high, merge, 0).unwrap();
        g.connect(rest, merge, 1).unwrap();
        assert_eq!(members(&g, merge, &capture), vec![3, 4, 5, 6, 7]);
        assert!(g.validate().iter().all(|i| i.node == undefined || i.node == merge || i.node == out), "{:?}", g.validate());
    }

    #[test]
    fn branches_recombine_through_merge_with_every_image_once() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let split = split_node(&mut g, src, &[("low", 0.0, 100.0), ("mid", 250.0, 400.0)]);
        let merge = g.add_node(NodeKind::Merge, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        g.connect_ports(split, 0, merge, 0).unwrap();
        g.connect_ports(split, 1, exp, 0).unwrap();
        g.connect(exp, merge, 1).unwrap();
        g.connect_ports(split, SPLIT_UNMATCHED_PORT, merge, 2).unwrap();
        assert_eq!(members(&g, merge, &capture), (1..=7).collect::<Vec<_>>());
        let mut seen = Vec::new();
        for i in 1..=7 {
            let id = ImageId(i);
            assert_eq!(g.merge_candidates(merge, id, &capture), 1, "image {i} must arrive exactly once");
            seen.push(g.merge_source(merge, id, &capture).unwrap());
        }
        assert_eq!(seen, vec![0, 0, 2, 1, 2, 2, 2]);
        let counts: Vec<usize> = [0, 1, 2].iter().map(|p| seen.iter().filter(|s| *s == p).count()).collect();
        assert_eq!(counts.iter().sum::<usize>(), 7, "counts add up: {counts:?}");
        // Excluding images without a value drops them from the recombined collection.
        g.node_mut(split).unwrap().set_param("missing", A, 1.0);
        assert_eq!(members(&g, merge, &capture), vec![1, 2, 3, 4, 5]);
        // Feeding the same range twice is a duplicate, resolved by port order.
        g.connect_ports(split, 0, merge, 3).unwrap();
        assert_eq!(g.merge_candidates(merge, ImageId(1), &capture), 2);
        assert_eq!(g.merge_source(merge, ImageId(1), &capture), Some(0));
    }

    #[test]
    fn split_ranges_can_differ_per_image_in_individual_mode() {
        let capture = standard_caps();
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let split = split_node(&mut g, src, &[("shared", 0.0, 100.0)]);
        let n = g.node_mut(split).unwrap();
        n.mode = Mode::Individual;
        assert!(n.set_data(ImageId(3), Some(ranges(&[("none", 9000.0, 9001.0), ("own", 200.0, 200.0)]))));
        n.set_param("measure", ImageId(5), 2.0); // image 5 is measured by aperture, which it lacks
        let port = |i: u64| g.split_port(split, ImageId(i), &capture);
        assert_eq!(port(1), Some(0), "inherits the shared range");
        assert_eq!(port(2), Some(0));
        assert_eq!(port(3), Some(1), "its own second range");
        assert_eq!(port(4), Some(SPLIT_UNMATCHED_PORT), "outside the shared range");
        assert_eq!(port(5), Some(SPLIT_UNMATCHED_PORT), "no aperture value, missing = Unmatched");
        assert_eq!(port_members(&g, split, 1, &capture), vec![3]);
        assert_eq!(g.output_label(split, 1, ImageId(3)), "own");
        assert_eq!(g.output_label(split, 1, ImageId(4)), "Range 2");
    }

    #[test]
    fn capture_ev_delta_flows_through_split_ports() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let cap = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        g.node_mut(cap).unwrap().set_param("ev_mode", A, 1.0);
        g.node_mut(cap).unwrap().set_param("ev", A, 1.0);
        g.connect(src, cap, 0).unwrap();
        let split = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        g.connect(cap, split, 0).unwrap();
        let exp = g.add_node(NodeKind::Exposure, [0.0, 0.0]);
        g.connect_ports(split, SPLIT_UNMATCHED_PORT, exp, 0).unwrap();
        assert_eq!(g.capture_ev_delta(exp, A), 1.0);
    }

    // ---- sub-graphs ---------------------------------------------------------

    /// 1 Source, 2 Exposure, 3 Saturation, 4 Draw, 5 Output, 6 MetadataSplit, 7 Contrast.
    fn recipe_graph() -> Graph {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let exp = g.add_node(NodeKind::Exposure, [10.0, 0.0]);
        let sat = g.add_node(NodeKind::HueSaturation, [20.0, 0.0]);
        let brush = g.add_node(NodeKind::Draw, [20.0, 10.0]);
        let out = g.add_node(NodeKind::Output, [30.0, 0.0]);
        let split = g.add_node(NodeKind::MetadataSplit, [10.0, 20.0]);
        let con = g.add_node(NodeKind::Contrast, [20.0, 20.0]);
        g.connect(src, exp, 0).unwrap();
        g.connect(exp, sat, 0).unwrap();
        let amount = g.expose_parameter(sat, "saturation", PortType::Images).unwrap();
        g.connect(brush, sat, amount).unwrap();
        g.connect(sat, out, 0).unwrap();
        g.connect(exp, split, 0).unwrap();
        g.connect_ports(split, 3, con, 0).unwrap();
        g.node_mut(exp).unwrap().set_param("ev", A, 1.5);
        // Saturation: All value 1.2 plus a per-image value for A.
        let n = g.node_mut(sat).unwrap();
        n.set_param("saturation", A, 1.2);
        n.mode = Mode::Individual;
        n.set_param("saturation", A, 1.8);
        // Draw: All data plus strokes for A.
        let n = g.node_mut(brush).unwrap();
        n.mode = Mode::All;
        assert!(n.set_data(A, Some(NodeData::Strokes(vec![stroke(1)]))));
        n.mode = Mode::Individual;
        assert!(n.set_data(A, Some(NodeData::Strokes(vec![stroke(5), stroke(6)]))));
        assert!(g.node_mut(split).unwrap().set_data(A, Some(ranges(&[("x", 0.0, 1.0)]))));
        g
    }

    #[test]
    fn extracting_keeps_internal_edges_and_drops_external_ones() {
        let g = recipe_graph();
        let (exp, sat, brush, split, con) = (NodeId(2), NodeId(3), NodeId(4), NodeId(6), NodeId(7));
        let sub = g.extract_subgraph(&[exp, sat, brush, split, con]);
        assert_eq!(sub.node_count(), 5);
        assert!(!sub.is_empty());
        assert_eq!(
            sub.kinds(),
            vec![NodeKind::Exposure, NodeKind::HueSaturation, NodeKind::Draw, NodeKind::MetadataSplit, NodeKind::Contrast]
        );

        let mut target = Graph::new();
        let ids = target.insert_subgraph(&sub, [0.0, 0.0]);
        assert_eq!(ids.len(), 5);
        // Source -> Exposure and Saturation -> Output left the selection and are gone.
        assert_eq!(target.edges().len(), 4);
        assert_eq!(target.input_edge(ids[1], 0), Some((ids[0], 0)));
        assert_eq!(target.input_edge(ids[1], 1), Some((ids[2], 0)));
        assert_eq!(target.input_edge(ids[3], 0), Some((ids[0], 0)));
        assert_eq!(target.input_edge(ids[4], 0), Some((ids[3], 3)), "the output port is kept");
        assert_eq!(target.input_edge(ids[0], 0), None);
        assert!(target.nodes().all(|n| n.kind != NodeKind::Source && n.kind != NodeKind::Output));
        assert_eq!(Graph::from_json(&target.to_json()), Ok(target.clone()));
    }

    #[test]
    fn extracting_leaves_per_image_values_and_data_behind() {
        let g = recipe_graph();
        let sub = g.extract_subgraph(&[NodeId(2), NodeId(3), NodeId(4), NodeId(6)]);
        let mut target = Graph::new();
        let ids = target.insert_subgraph(&sub, [0.0, 0.0]);
        let (exp, sat, brush, split) = (ids[0], ids[1], ids[2], ids[3]);
        assert_eq!(target.node(exp).unwrap().param("ev", B), 1.5, "All values come along");
        let n = target.node(sat).unwrap();
        assert_eq!(n.mode, Mode::Individual, "the mode is kept");
        assert_eq!(n.param("saturation", A), 1.2, "the All value comes along, the per-image one does not");
        assert!(!n.has_individual(A));
        let n = target.node(brush).unwrap();
        assert_eq!(n.mode, Mode::Individual);
        assert_eq!(n.data(A), Some(&NodeData::Strokes(vec![stroke(1)])), "All data comes along");
        assert!(!n.has_individual_data(A));
        let n = target.node(split).unwrap();
        assert_eq!(n.mode, Mode::All);
        assert_eq!(n.data(A), Some(&ranges(&[("x", 0.0, 1.0)])));
        // Nothing of the original changed.
        assert!(g.node(NodeId(3)).unwrap().has_individual(A));
        assert!(g.node(NodeId(4)).unwrap().has_individual_data(A));
    }

    #[test]
    fn inserting_uses_fresh_ids_and_shifts_positions() {
        let mut g = recipe_graph();
        let before: Vec<NodeId> = g.nodes().map(|n| n.id).collect();
        let edges_before = g.edges().to_vec();
        let sub = g.extract_subgraph(&[NodeId(3), NodeId(2), NodeId(4)]);
        let ids = g.insert_subgraph(&sub, [100.0, 50.0]);
        assert_eq!(ids.len(), 3);
        assert!(ids.iter().all(|id| !before.contains(id)), "fresh ids");
        assert_eq!(ids, vec![NodeId(8), NodeId(9), NodeId(10)]);
        assert_eq!(g.node(ids[0]).unwrap().kind, NodeKind::HueSaturation, "the order of the extraction call");
        assert_eq!(g.node(ids[0]).unwrap().pos, [120.0, 50.0]);
        assert_eq!(g.node(ids[1]).unwrap().pos, [110.0, 50.0]);
        assert_eq!(g.node(ids[2]).unwrap().pos, [120.0, 60.0]);
        // Existing nodes and edges are untouched; the copy is wired to itself only.
        assert_eq!(&g.edges()[..edges_before.len()], &edges_before[..]);
        let new_edges: Vec<&Edge> = g.edges()[edges_before.len()..].iter().collect();
        assert_eq!(new_edges.len(), 2);
        assert!(new_edges.iter().all(|e| ids.contains(&e.from) && ids.contains(&e.to)));
        assert_eq!(g.nodes().filter(|n| n.kind == NodeKind::Source).count(), 1, "no second Source");
        // Inserting twice gives two independent copies.
        let again = g.insert_subgraph(&sub, [0.0, 0.0]);
        assert!(again.iter().all(|id| !ids.contains(id)));
        assert_eq!(Graph::from_json(&g.to_json()), Ok(g));
    }

    #[test]
    fn a_source_is_only_copied_when_the_subgraph_contains_one() {
        let mut g = recipe_graph();
        let sub = g.extract_subgraph(&[NodeId(1), NodeId(2)]);
        let ids = g.insert_subgraph(&sub, [0.0, 100.0]);
        assert_eq!(g.nodes().filter(|n| n.kind == NodeKind::Source).count(), 2);
        assert_eq!(g.input_edge(ids[1], 0), Some((ids[0], 0)));
        let none = g.extract_subgraph(&[NodeId(2)]);
        g.insert_subgraph(&none, [0.0, 0.0]);
        assert_eq!(g.nodes().filter(|n| n.kind == NodeKind::Source).count(), 2);
    }

    #[test]
    fn empty_and_unknown_selections_give_an_empty_subgraph() {
        let mut g = recipe_graph();
        let sub = g.extract_subgraph(&[]);
        assert!(sub.is_empty());
        assert!(g.extract_subgraph(&[NodeId(99)]).is_empty());
        let count = g.nodes().count();
        assert!(g.insert_subgraph(&sub, [1.0, 1.0]).is_empty());
        assert_eq!(g.nodes().count(), count);
        assert_eq!(Subgraph::from_json(&sub.to_json()), Ok(sub));
        // Repeated ids count once.
        assert_eq!(g.extract_subgraph(&[NodeId(2), NodeId(2)]).node_count(), 1);
    }

    #[test]
    fn subgraph_json_round_trips() {
        let g = recipe_graph();
        let all: Vec<NodeId> = g.nodes().map(|n| n.id).collect();
        let sub = g.extract_subgraph(&all);
        assert_eq!(Subgraph::from_json(&sub.to_json()), Ok(sub.clone()));
        let text = sub.to_json();
        assert!(!text.contains("individual"), "{text}");
        let mut a = Graph::new();
        let mut b = Graph::new();
        a.insert_subgraph(&sub, [0.0, 0.0]);
        b.insert_subgraph(&Subgraph::from_json(&text).unwrap(), [0.0, 0.0]);
        assert_eq!(a, b);
    }

    #[test]
    fn invalid_subgraph_json_is_rejected() {
        let g = recipe_graph();
        // Order: 0 Exposure, 1 Saturation, 2 Draw, 3 MetadataSplit, 4 Contrast.
        let sub = g.extract_subgraph(&[NodeId(2), NodeId(3), NodeId(4), NodeId(6), NodeId(7)]);
        let base: serde_json::Value = serde_json::from_str(&sub.to_json()).unwrap();
        let load = |edit: &dyn Fn(&mut serde_json::Value)| {
            let mut v = base.clone();
            edit(&mut v);
            Subgraph::from_json(&v.to_string())
        };
        assert!(load(&|_| {}).is_ok());
        let parse_err = |r: Result<Subgraph, GraphError>, needle: &str| match r {
            Err(GraphError::Parse(m)) => assert!(m.contains(needle), "{m:?} lacks {needle:?}"),
            other => panic!("expected a Parse error mentioning {needle:?}, got {other:?}"),
        };
        assert!(matches!(Subgraph::from_json("nope"), Err(GraphError::Parse(_))));
        assert!(matches!(Subgraph::from_json("{}"), Err(GraphError::Parse(_))));
        assert_eq!(load(&|v| v["format_version"] = json!(99)), Err(GraphError::UnsupportedSubgraphVersion(99)));
        parse_err(load(&|v| v["nodes"][0]["kind"] = json!("Teleporter")), "Teleporter");
        parse_err(load(&|v| v["nodes"][0]["all"]["ev"] = json!(9.0)), "outside -6..6");
        parse_err(load(&|v| v["nodes"][0]["all"]["nope"] = json!(1.0)), "unknown parameter");
        parse_err(load(&|v| v["nodes"][1]["all"]["saturation"] = json!(-1.0)), "outside 0..2");
        parse_err(load(&|v| v["edges"][0]["to"] = json!(40)), "has 5 nodes");
        parse_err(load(&|v| v["edges"][0]["to_port"] = json!(9)), "has no input 9");
        parse_err(load(&|v| v["edges"][0]["from_port"] = json!(3)), "no output port 3");
        parse_err(load(&|v| { let edge = v["edges"][1].clone(); v["edges"].as_array_mut().unwrap().push(edge); }), "connected more than once");
        // exposure -> saturation plus saturation -> exposure.
        parse_err(
            load(&|v| {
                v["edges"] = json!([{"from": 0, "to": 1, "to_port": 0}, {"from": 1, "to": 0, "to_port": 0}]);
            }),
            "cycle",
        );
        parse_err(load(&|v| v["nodes"][3]["data"] = json!({"Ranges": [{"name": "y".repeat(41), "min": 0.0, "max": 1.0}]})), "characters");
        parse_err(load(&|v| v["nodes"][2]["data"] = json!({"Curve": [[0.0, 0.0], [1.0, 1.0]]})), "takes Strokes");
        parse_err(load(&|v| v["nodes"][0]["data"] = json!({"Curve": [[0.0, 0.0], [1.0, 1.0]]})), "takes no data");
    }

    #[test]
    fn a_graph_with_every_kind_data_and_ports_round_trips() {
        let mut g = Graph::new();
        let ids: Vec<NodeId> = NodeKind::ALL.iter().map(|k| g.add_node(*k, [1.0, 2.0])).collect();
        let id = |k: NodeKind| ids[NodeKind::ALL.iter().position(|x| *x == k).unwrap()];
        g.connect(id(NodeKind::Source), id(NodeKind::MetadataSplit), 0).unwrap();
        g.connect_ports(id(NodeKind::MetadataSplit), 0, id(NodeKind::PointCurve), 0).unwrap();
        g.connect_ports(id(NodeKind::MetadataSplit), SPLIT_UNMATCHED_PORT, id(NodeKind::Merge), 1).unwrap();
        g.connect(id(NodeKind::PointCurve), id(NodeKind::Merge), 0).unwrap();
        g.connect(id(NodeKind::Merge), id(NodeKind::Exposure), 0).unwrap();
        let ev = g.expose_parameter(id(NodeKind::Exposure), "ev", PortType::Images).unwrap();
        g.connect(id(NodeKind::Draw), id(NodeKind::Exposure), ev).unwrap();
        g.connect(id(NodeKind::Exposure), id(NodeKind::Output), 0).unwrap();
        for kind in NodeKind::ALL {
            let node = g.node_mut(id(kind)).unwrap();
            let specs: Vec<ParamSpec> = kind.params().to_vec();
            for (i, spec) in specs.iter().enumerate() {
                node.set_param(spec.name, A, spec.min + (spec.max - spec.min) * (i as f32 + 1.0) / 7.0);
            }
        }
        let n = g.node_mut(id(NodeKind::PointCurve)).unwrap();
        assert!(n.set_data(A, Some(NodeData::Curve(vec![[0.0, 0.2], [0.4, 0.5], [1.0, 0.9]]))));
        n.mode = Mode::Individual;
        assert!(n.set_data(B, Some(default_curve())));
        let n = g.node_mut(id(NodeKind::Draw)).unwrap();
        assert!(n.set_data(A, Some(NodeData::Strokes(vec![stroke(4)]))));
        n.mode = Mode::All;
        assert!(n.set_data(A, Some(NodeData::Strokes(vec![stroke(2)]))));
        let n = g.node_mut(id(NodeKind::MetadataSplit)).unwrap();
        assert!(n.set_data(A, Some(ranges(&[("dark", 0.0, 100.0), ("bright", 100.0, 5000.0)]))));
        assert_eq!(Graph::from_json(&g.to_json()), Ok(g));
    }

    // ---- wave 7: colour wheels, clarity, ISO-adaptive noise reduction -------

    #[test]
    fn colour_wheels_and_clarity_parameter_tables() {
        let cw = NodeKind::ColorWheels;
        let t = table(cw);
        let mut want = Vec::new();
        for (base, lo, hi) in [("lift", -0.5, 0.5), ("gamma", -1.0, 1.0), ("gain", -2.0, 2.0)] {
            want.push((base.to_owned(), lo, hi, 0.0));
            for c in ["r", "g", "b"] {
                want.push((format!("{base}_{c}"), lo, hi, 0.0));
            }
        }
        assert_eq!(t.len(), 12);
        for (got, w) in t.iter().zip(&want) {
            assert_eq!((got.0, got.1, got.2, got.3), (w.0.as_str(), w.1, w.2, w.3));
        }
        for s in cw.params() {
            assert_eq!(s.kind, ParamKind::Continuous);
            assert_eq!(s.unit, if s.name.starts_with("gain") { "EV" } else { "" }, "{}", s.name);
        }
        assert_eq!(table(NodeKind::Clarity), vec![("clarity", -1.0, 1.0, 0.0), ("texture", -1.0, 1.0, 0.0)]);
        for kind in [cw, NodeKind::Clarity] {
            let ins: Vec<_> = kind.inputs().iter().map(|i| (i.ty, i.required)).collect();
            assert_eq!(ins, vec![(PortType::Images, true)]);
            assert_eq!(kind.outputs(), IMAGE_OUTPUTS);
            assert_eq!(kind.data_kind(), None);
            assert!(NodeKind::ALL.contains(&kind));
        }
    }

    #[test]
    fn noise_reduction_gained_a_trailing_iso_adaptive_toggle() {
        let t = NodeKind::NoiseReduction.params();
        assert_eq!(t.len(), 4);
        assert_eq!(t[3].name, "iso_adaptive");
        assert_eq!((t[3].kind, t[3].min, t[3].max, t[3].default), (ParamKind::Toggle, 0.0, 1.0, 0.0));
        assert_eq!(t[0].name, "luma");
        assert_eq!(t[2].name, "radius");
    }

    #[test]
    fn graphs_saved_before_iso_adaptive_load_with_the_default() {
        let old = r#"{
            "format_version": 1,
            "nodes": {"1": {"id": 1, "kind": "NoiseReduction", "mode": "All",
                "all": {"luma": 0.4, "chroma": 0.6, "radius": 0.5}, "individual": {}, "pos": [0.0, 0.0]}},
            "edges": [], "next_id": 2
        }"#;
        let g = Graph::from_json(old).unwrap();
        let n = g.node(NodeId(1)).unwrap();
        assert!(!n.toggle("iso_adaptive", A));
        assert_eq!(n.param("luma", A), 0.4);
    }

    fn wheels() -> (Graph, NodeId) {
        let mut g = Graph::new();
        let id = g.add_node(NodeKind::ColorWheels, [0.0, 0.0]);
        (g, id)
    }

    fn close3(a: [f32; 3], b: [f32; 3]) {
        for c in 0..3 {
            assert!((a[c] - b[c]).abs() < 1e-6, "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn cdl_params_default_is_exactly_identity() {
        let (g, id) = wheels();
        let p = cdl_params(g.node(id).unwrap(), A);
        assert_eq!(p, CdlParams::IDENTITY);
        assert!(p.is_identity());
        // Other kinds report identity too.
        let mut g2 = Graph::new();
        let e = g2.add_node(NodeKind::Exposure, [0.0, 0.0]);
        assert!(cdl_params(g2.node(e).unwrap(), A).is_identity());
    }

    #[test]
    fn cdl_params_master_and_channel_parameters() {
        let (mut g, id) = wheels();
        let n = g.node_mut(id).unwrap();
        n.set_param("gain", A, 1.0);
        let p = cdl_params(n, A);
        assert_eq!((p.slope, p.offset, p.power), ([2.0; 3], [0.0; 3], [1.0; 3]));
        assert!(!p.is_identity());
        n.set_param("gain", A, 0.0);

        n.set_param("lift", A, 0.5);
        close3(cdl_params(n, A).offset, [0.09; 3]);
        n.set_param("lift", A, 0.0);

        n.set_param("gamma", A, 1.0);
        close3(cdl_params(n, A).power, [0.5; 3]);
        n.set_param("gamma", A, -1.0);
        close3(cdl_params(n, A).power, [2.0; 3]);
        n.set_param("gamma", A, 0.0);

        // Each channel parameter touches only its own channel and quantity.
        n.set_param("gain_g", A, -1.0);
        let p = cdl_params(n, A);
        assert_eq!((p.slope, p.offset, p.power), ([1.0, 0.5, 1.0], [0.0; 3], [1.0; 3]));
        n.set_param("gain_g", A, 0.0);
        n.set_param("lift_b", A, -0.5);
        let p = cdl_params(n, A);
        assert_eq!((p.slope, p.power), ([1.0; 3], [1.0; 3]));
        close3(p.offset, [0.0, 0.0, -0.09]);
        n.set_param("lift_b", A, 0.0);
        n.set_param("gamma_r", A, 1.0);
        let p = cdl_params(n, A);
        close3(p.power, [0.5, 1.0, 1.0]);
        assert_eq!((p.slope, p.offset), ([1.0; 3], [0.0; 3]));
        n.set_param("gamma_r", A, 0.0);
        assert!(cdl_params(n, A).is_identity());
    }

    #[test]
    fn cdl_params_combine_master_and_channel() {
        let (mut g, id) = wheels();
        let n = g.node_mut(id).unwrap();
        n.set_param("gain", A, 1.0);
        n.set_param("gain_r", A, 0.5);
        n.set_param("gain_b", A, -1.0);
        n.set_param("lift", A, 0.2);
        n.set_param("lift_g", A, 0.1);
        n.set_param("gamma", A, 0.5);
        n.set_param("gamma_b", A, 0.5);
        let p = cdl_params(n, A);
        close3(p.slope, [2f32.powf(1.5), 2.0, 1.0]);
        close3(p.offset, [0.18 * 0.2, 0.18 * 0.3, 0.18 * 0.2]);
        close3(p.power, [2f32.powf(-0.5), 2f32.powf(-0.5), 0.5]);
    }

    #[test]
    fn cdl_params_follow_individual_mode() {
        let (mut g, id) = wheels();
        let n = g.node_mut(id).unwrap();
        n.set_param("gain", A, 1.0);
        n.mode = Mode::Individual;
        n.set_param("gain", B, -1.0);
        n.set_param("lift_r", B, 0.5);
        assert_eq!(cdl_params(n, A).slope, [2.0; 3], "A inherits the All values");
        let pb = cdl_params(n, B);
        assert_eq!(pb.slope, [0.5; 3]);
        close3(pb.offset, [0.09, 0.0, 0.0]);
        assert!(!cdl_params(n, A).is_identity());
    }

    #[test]
    fn iso_noise_scale_values() {
        assert_eq!(iso_noise_scale(Some(2500.0)), 1.0);
        assert!((iso_noise_scale(Some(10000.0)) - 2.0).abs() < 1e-6);
        assert_eq!(iso_noise_scale(Some(100.0)), 0.25, "sqrt(0.04) = 0.2 is clamped up");
        assert!((iso_noise_scale(Some(400.0)) - 0.4).abs() < 1e-6);
        assert_eq!(iso_noise_scale(Some(1_000_000.0)), 2.5);
        for bad in [None, Some(0.0), Some(-100.0), Some(f32::NAN), Some(f32::INFINITY), Some(f32::NEG_INFINITY)] {
            assert_eq!(iso_noise_scale(bad), 1.0, "{bad:?}");
        }
    }

    #[test]
    fn from_json_rejects_out_of_range_wave_7_values() {
        let mut g = Graph::new();
        let cw = g.add_node(NodeKind::ColorWheels, [0.0, 0.0]);
        let cl = g.add_node(NodeKind::Clarity, [0.0, 0.0]);
        let nr = g.add_node(NodeKind::NoiseReduction, [0.0, 0.0]);
        let load = |id: NodeId, param: &str, value: serde_json::Value| {
            let mut v: serde_json::Value = serde_json::from_str(&g.to_json()).unwrap();
            v["nodes"][id.0.to_string()]["all"][param] = value;
            Graph::from_json(&v.to_string())
        };
        use serde_json::json;
        assert!(load(cw, "lift", json!(0.5)).is_ok());
        assert_rejected(load(cw, "lift", json!(0.51)), "outside -0.5..0.5");
        assert_rejected(load(cw, "lift_b", json!(-0.6)), "outside -0.5..0.5");
        assert_rejected(load(cw, "gamma", json!(1.1)), "outside -1..1");
        assert_rejected(load(cw, "gamma_g", json!(-1.1)), "outside -1..1");
        assert_rejected(load(cw, "gain", json!(2.5)), "outside -2..2");
        assert_rejected(load(cw, "gain_r", json!(-2.5)), "outside -2..2");
        assert_rejected(load(cl, "clarity", json!(1.5)), "outside -1..1");
        assert_rejected(load(cl, "texture", json!(-1.5)), "outside -1..1");
        assert!(load(nr, "iso_adaptive", json!(1)).is_ok());
        assert_rejected(load(nr, "iso_adaptive", json!(2)), "outside 0..1");
        assert_rejected(load(nr, "iso_adaptive", json!(0.5)), "not a whole option");
    }

    #[test]
    fn membership_of_wave_7_kinds_follows_the_image_input() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0, 0.0]);
        let filter = g.add_node(NodeKind::MetadataSplit, [0.0, 0.0]);
        let cw = g.add_node(NodeKind::ColorWheels, [0.0, 0.0]);
        let cl = g.add_node(NodeKind::Clarity, [0.0, 0.0]);
        let loose = g.add_node(NodeKind::Clarity, [0.0, 0.0]);
        g.connect(src, filter, 0).unwrap();
        g.connect_ports(filter, 0, cw, 0).unwrap();
        g.connect(cw, cl, 0).unwrap();
        let f = g.node_mut(filter).unwrap();
        f.set_param("measure", A, 0.0);
        assert!(f.set_data(A, Some(NodeData::Ranges(vec![NamedRange::number("r", 0.0, 800.0)]))));
        let iso = |i: ImageId| {
            Some(CaptureInfo { iso: Some(if i == A { 400.0 } else { 3200.0 }), ..Default::default() })
        };
        for n in [cw, cl] {
            assert!(g.contains(n, A, &iso));
            assert!(!g.contains(n, B, &iso));
        }
        assert!(!g.contains(loose, A, &iso), "unconnected required input");
    }
}

#[cfg(test)]
mod exposed_port_tests {
    use super::*;
    #[test]
    fn removed_node_kinds_are_rejected_by_name() {
        let mut g = Graph::new();
        g.add_node(NodeKind::Generator, [0.0; 2]);
        for kind in ["GradientMask", "RadialMask", "LuminanceMask", "HueMask", "MaskAdjust", "MaskCombine", "BrushMask", "DepthEstimate", "Normals"] {
            let text = g.to_json().replace("\"Generator\"", &format!("\"{kind}\""));
            let err = Graph::from_json(&text).unwrap_err();
            assert!(err.to_string().contains(&format!("unknown variant `{kind}`")), "{err}");
        }
    }

    #[test]
    fn fixed_ports_only_carry_images() {
        for kind in NodeKind::ALL {
            let count = match kind { NodeKind::Source | NodeKind::LiveCapture => 0, NodeKind::Merge => 4, NodeKind::Displace => 2, _ => 1 };
            assert_eq!(kind.inputs().len(), count, "{kind:?}");
            assert!(kind.inputs().iter().all(|p| p.ty == PortType::Images));
            assert!(kind.outputs().iter().all(|p| p.ty == PortType::Images));
        }
    }

    #[test]
    fn exposed_ports_are_stable_validated_and_auxiliary() {
        let mut g = Graph::new();
        let src = g.add_node(NodeKind::Source, [0.0; 2]);
        let other = g.add_node(NodeKind::Source, [0.0; 2]);
        let exp = g.add_node(NodeKind::Exposure, [0.0; 2]);
        let mask = g.add_node(NodeKind::Generator, [0.0; 2]);
        g.connect(src, exp, 0).unwrap();
        let p = g.expose_parameter(exp, "ev", PortType::Images).unwrap();
        g.connect(other, exp, p).unwrap();
        assert_eq!(g.connect(mask, exp, p), Ok(()));
        let alias = g.expose_output(src, 0, "copy").unwrap();
        let ids = [ImageId(1), ImageId(2)];
        let catalog = Catalog { images: &ids, capture: &|_| None, memo: None };
        assert_eq!(g.members(src, alias, &catalog), g.members(src, 0, &catalog));
        let sub = g.extract_subgraph(&[src, exp, other]);
        let sub = Subgraph::from_json(&sub.to_json()).unwrap();
        let mut copied = Graph::new();
        copied.insert_subgraph(&sub, [0.0; 2]);
        assert_eq!(Graph::from_json(&copied.to_json()), Ok(copied));
        assert_eq!(Graph::from_json(&g.to_json()), Ok(g.clone()));
        assert!(g.remove_exposed_input(exp, p));
        assert!(g.input_of(exp, p).is_none());
        let p2 = g.expose_parameter(exp, "ev", PortType::Images).unwrap();
        assert!(p2 > p);
        assert!(matches!(g.connect(other, exp, p), Err(GraphError::NoSuchPort { .. })));
        assert!(g.remove_exposed_output(src, alias));
        assert!(g.expose_output(src, 0, "again").unwrap() > alias);
        let mut json: serde_json::Value = serde_json::from_str(&g.to_json()).unwrap();
        json["nodes"][exp.0.to_string()]["exposed_inputs"][p2 - g.node(exp).unwrap().kind.inputs().len()]["parameter"] = "not_a_parameter".into();
        assert!(Graph::from_json(&json.to_string()).is_err());
    }
}
