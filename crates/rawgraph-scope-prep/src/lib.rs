//! UI-free preparation of the RawGraph scope pictures: premultiplied RGBA8 traces for the
//! waveform, parade and vectorscope, histogram data and rasteriser, trace tints and the
//! clipping / saturation readout text. Shared by the egui scope widgets
//! (`rawgraph-scope-views`) and the Slint frontend; depends on no UI toolkit.

pub mod prepare;
pub mod readout;
pub mod render;
pub mod style;

pub use prepare::{
    analyze_panes, analyze_panes_at, prepare_frequency, PreparedFrequency, prepare, PrepareSettings, PreparedHistogram, PreparedScopes, PreparedTrace, HISTOGRAM_BINS,
    PARADE_COLUMNS, PARADE_LEVELS, VECTORSCOPE_SIZE, WAVEFORM_COLUMNS, WAVEFORM_LEVELS,
};
pub use rawgraph_scopes::{ClipStats, ParadeMode};
pub use style::{
    parade_mode_label, plane_tints, HistogramMode, ScaleKind, WaveformMode, CB_TINT, CHANNEL_TINTS, CR_TINT,
    LUMA_TINT, PRIMARY_TINTS,
};
