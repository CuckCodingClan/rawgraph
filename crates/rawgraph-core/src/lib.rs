//! RawGraph core: data model and math shared by every other crate.
//!
//! UI-independent and deterministic: 32-bit float image buffers in
//! scene-referred linear ACEScg, colour math, capture metadata, the typed
//! node graph with All/Individual parameters, and the CPU reference pixel
//! operations. Execution lives in `rawgraph-engine`, display transform and
//! scopes in `rawgraph-scopes`.

pub mod capture;
pub mod content;
pub mod color;
pub mod develop;
pub mod edited_content;
pub mod export;
pub mod graph;
pub mod generator;
pub mod image;
pub mod layer;
pub mod lens;
pub mod keywords;
mod migrate;
pub mod lut;
pub mod metadata_edit;
pub mod ops;
pub mod source_picks;
pub mod stack;
pub mod tracking;

#[cfg(test)]
mod migrate_tests;
#[cfg(test)]
mod wave8_tests;
#[cfg(test)]
mod hdr_tests;
#[cfg(test)]
mod time_fix_tests;
#[cfg(test)]
mod pano_tests;

pub use capture::{normalize_path, path_in_folder, CaptureInfo, KeyKind, KeyValue, Measure, CONTENT_VERSION, MIN_HUE_STRENGTH};
pub use content::{analyse, lightness_of, AiContent, ContentStats, Small, AI_CONTENT_VERSION, MAX_EDGE as CONTENT_EDGE};
pub use color::{OutputSpace, Transfer, OUTPUT_SPACES};
pub use develop::{develop_settings, wb_target, DevelopSettings};
pub use graph::WB_PRESETS;
pub use graph::CROP_ASPECTS;
pub use export::{
    export_spec, ExportCollision, ExportDepth, ExportFileFormat, ExportSize, ExportSpec, ExportText, EXPORT_COLLISIONS,
    EXPORT_FORMATS, EXPORT_MAX_PIXELS, EXPORT_MP_MAX, EXPORT_MP_MIN, EXPORT_PERCENT_MAX, EXPORT_PX_MAX, EXPORT_PX_MIN,
    EXPORT_SIZES, PREVIEW_MAX_PIXELS,
};
pub use graph::{
    cdl_params, curve_set, default_curve, iso_noise_scale, lut_file, lut_file_status, neutral_curve, BrushStroke, StrokePoints, Catalog, CaptureFn, CdlParams,
    CurveEntry, DataKind, Edge, Graph, GraphError, ImageId, Issue, Mode, NamedRange, Node, NodeData, NodeId, NodeKind, QueryMemo,
    OutputSpec, ParamKind, ParamSpec, PortType, Subgraph, CURVE_CHANNELS, GRAPH_FORMAT_VERSION, KEYWORD_OPS,
};
pub use graph::{Spot, SpotMode};
pub use graph::{TimelapseData, MAX_DEFLICKER_WIDTH, MAX_TIMELAPSE_KEYFRAMES, MAX_TIMELAPSE_OFFSETS, TIMELAPSE_OFFSET_LIMIT_EV};
pub use graph::{End, GroupDef, GroupPort, LevelEdge, MacroFile, Published, MACRO_FORMAT_VERSION, MAX_GROUP_DEPTH};
pub use generator::{ColorStop, OpacityStop, GradientRamp};
pub use tracking::{AnalysedFrame, AnalysedPose, Fnv, LineKind, StabilizeAnalysis, TrackLine, TrackPoint, TrackSet, MAX_ANALYSED_FRAMES, MAX_ANALYSIS_NOTES, MAX_TRACK_LINES, MAX_TRACK_POINTS};
pub use image::{image_dims_ok, ImageBuf, MaskBuf, MAX_IMAGE_PIXELS};
pub use layer::{
    layer_key, layer_of_param, layer_settings, BlendMode, FitMode, LayerId, LayerSettings, ResampleFilter, DEFAULT_LAYERS,
    LAYER_BLEND_MODES, LAYER_FIELDS, LAYER_FILTERS, LAYER_FITS,
};
pub use lut::{Lut, LutError, LutSpace, LutState};
pub use stack::{exposure_ev, group_exposure_evs, group_images, group_kind, GroupKindSpec, GroupRule, GroupSettings, ImageGroup, Reference, GROUP_RULES, PANORAMA_GROUP_RULES};
pub use lens::{default_lens_mode, LensProfile, LensfunProfile, VignetteRadial, WarpRectilinear, LENS_MODES, LENS_MODE_PROFILE};
pub use metadata_edit::{resolve_tokens, resolve_tokens_with, CameraId, CameraSync, FieldEdit, MetaEdits, MetaKey, TimeFix};
