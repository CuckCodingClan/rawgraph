//! Layer node: blend modes, fit modes, resampling filters and the settings of
//! one layer of a Layer node.

use serde::{Deserialize, Serialize};

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::graph::{ImageId, Node, NodeKind, ParamKind, ParamSpec};

/// Stable identity of one layer of a Layer node. It never changes while the layer exists, whatever
/// is added or removed around it, so parameters, published parameters and undo steps name a layer
/// by this number while wires and the stacking order use its position (position 0 is the bottom).
pub type LayerId = u32;

/// Number of layers a new Layer node starts with.
pub const DEFAULT_LAYERS: usize = 2;

/// The settings every layer has, as the suffixes of its parameter names.
pub const LAYER_FIELDS: [&str; 5] = ["on", "blend", "opacity", "fit", "filter"];

/// Parameter name of `field` (one of [`LAYER_FIELDS`]) of layer `id`: `l3_blend`.
pub fn layer_key(id: LayerId, field: &str) -> String {
    format!("l{id}_{field}")
}

/// The layer a parameter name belongs to, `None` for every other name.
pub fn layer_of_param(name: &str) -> Option<LayerId> {
    let (id, field) = name.strip_prefix('l')?.split_once('_')?;
    let id: LayerId = id.parse().ok()?;
    (LAYER_FIELDS.contains(&field) && layer_key(id, field) == name).then_some(id)
}

/// Spec of a layer parameter. The names are open-ended, so each spec is built once and kept for
/// the rest of the run (a few bytes per layer number ever used).
pub(crate) fn layer_param_spec(name: &str) -> Option<&'static ParamSpec> {
    static CACHE: OnceLock<Mutex<HashMap<String, &'static ParamSpec>>> = OnceLock::new();
    let id = layer_of_param(name)?;
    let field = name.split_once('_')?.1;
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    if let Some(spec) = cache.get(name) {
        return Some(spec);
    }
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    let label = leak(format!("Layer {id} {field}"));
    let (min, max, default, kind): (f32, f32, f32, ParamKind) = match field {
        "on" => (0.0, 1.0, 1.0, ParamKind::Toggle),
        "blend" => (0.0, (LAYER_BLEND_MODES.len() - 1) as f32, 0.0, ParamKind::Choice(&LAYER_BLEND_MODES)),
        "opacity" => (0.0, 1.0, 1.0, ParamKind::Continuous),
        "fit" => (0.0, (LAYER_FITS.len() - 1) as f32, 0.0, ParamKind::Choice(&LAYER_FITS)),
        _ => (0.0, (LAYER_FILTERS.len() - 1) as f32, 0.0, ParamKind::Choice(&LAYER_FILTERS)),
    };
    let spec: &'static ParamSpec =
        Box::leak(Box::new(ParamSpec { name: leak(name.to_owned()), label, unit: "", min, max, default, kind, logarithmic: false }));
    cache.insert(name.to_owned(), spec);
    Some(spec)
}

pub const LAYER_BLEND_MODES: [&str; 15] = [
    "Normal", "Add", "Subtract", "Multiply", "Screen", "Overlay", "Darken", "Lighten", "Difference",
    "Soft Light", "Hard Light", "Color Dodge", "Color Burn", "Exclusion", "Grain Merge",
];
pub const LAYER_FITS: [&str; 4] = ["Fit", "Fill", "Crop", "Stretch"];
pub const LAYER_FILTERS: [&str; 3] = ["Linear", "Bicubic", "Nearest"];
pub const LAYER_MODES: [&str; 2] = ["Match", "All combinations"];

/// How a layer is combined with what lies below it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BlendMode {
    #[default]
    Normal,
    Add,
    Subtract,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    Difference,
    SoftLight,
    HardLight,
    ColorDodge,
    ColorBurn,
    Exclusion,
    /// Film grain: the layer is an encoded noise field (`0.5 + n / 8`, see `rawgraph_fx::grain_merge`)
    /// that modulates the base like film grain; the layer opacity is the grain amount.
    GrainMerge,
}

impl BlendMode {
    pub const ALL: [BlendMode; 15] = [
        BlendMode::Normal,
        BlendMode::Add,
        BlendMode::Subtract,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::Darken,
        BlendMode::Lighten,
        BlendMode::Difference,
        BlendMode::SoftLight,
        BlendMode::HardLight,
        BlendMode::ColorDodge,
        BlendMode::ColorBurn,
        BlendMode::Exclusion,
        BlendMode::GrainMerge,
    ];

    /// Mode with this index in [`LAYER_BLEND_MODES`]; out of range gives Normal.
    pub fn from_index(i: usize) -> BlendMode {
        Self::ALL.get(i).copied().unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        LAYER_BLEND_MODES[Self::ALL.iter().position(|m| *m == self).unwrap_or(0)]
    }
}

/// How a layer is fitted to the canvas (the canvas is the bottom layer's frame).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FitMode {
    /// Uniform scale until the whole layer is visible, centred.
    #[default]
    Fit,
    /// Uniform scale until the canvas is covered, centred, cropped.
    Fill,
    /// No scaling: one layer pixel per canvas pixel, centred.
    Crop,
    /// Non-uniform scale to the canvas.
    Stretch,
}

impl FitMode {
    pub const ALL: [FitMode; 4] = [FitMode::Fit, FitMode::Fill, FitMode::Crop, FitMode::Stretch];

    pub fn from_index(i: usize) -> FitMode {
        Self::ALL.get(i).copied().unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        LAYER_FITS[Self::ALL.iter().position(|m| *m == self).unwrap_or(0)]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResampleFilter {
    #[default]
    Linear,
    Bicubic,
    Nearest,
}

impl ResampleFilter {
    pub const ALL: [ResampleFilter; 3] = [ResampleFilter::Linear, ResampleFilter::Bicubic, ResampleFilter::Nearest];

    pub fn from_index(i: usize) -> ResampleFilter {
        Self::ALL.get(i).copied().unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        LAYER_FILTERS[Self::ALL.iter().position(|m| *m == self).unwrap_or(0)]
    }
}

/// Settings of one layer of a Layer node for one output image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayerSettings {
    pub on: bool,
    pub blend: BlendMode,
    /// 0..=1.
    pub opacity: f32,
    pub fit: FitMode,
    pub filter: ResampleFilter,
}

impl Default for LayerSettings {
    fn default() -> Self {
        LayerSettings {
            on: true,
            blend: BlendMode::Normal,
            opacity: 1.0,
            fit: FitMode::Fit,
            filter: ResampleFilter::Linear,
        }
    }
}

/// Settings of the layer at position `layer` (0-based; `0` is the bottom) of a Layer node for the
/// output image `image`. Anything that is not a Layer node, or a position past its last layer,
/// gives the defaults. A non-finite opacity reads as 1.
pub fn layer_settings(node: &Node, layer: usize, image: ImageId) -> LayerSettings {
    let Some(&id) = node.layers().get(layer).filter(|_| node.kind == NodeKind::Layer) else {
        return LayerSettings::default();
    };
    let opacity = node.param(&layer_key(id, "opacity"), image);
    LayerSettings {
        on: node.toggle(&layer_key(id, "on"), image),
        blend: BlendMode::from_index(node.choice(&layer_key(id, "blend"), image)),
        opacity: if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 1.0 },
        fit: FitMode::from_index(node.choice(&layer_key(id, "fit"), image)),
        filter: ResampleFilter::from_index(node.choice(&layer_key(id, "filter"), image)),
    }
}
