//! Visual style shared by all scope views. The pure enums and tints live in
//! `rawgraph-scope-prep` and are re-exported here.

use egui::Color32;

pub use rawgraph_scope_prep::style::{
    parade_mode_label, plane_tints, HistogramMode, ScaleKind, WaveformMode, CB_TINT, CHANNEL_TINTS,
    CR_TINT, LUMA_TINT, PRIMARY_TINTS,
};

/// Appearance and behaviour switches for the scope views.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ScopeStyle {
    /// Trace brightness multiplier (1.0 = neutral). Also scales histogram height.
    pub gain: f32,
    /// Draw graticule lines, targets and labels.
    pub graticule: bool,
    /// Waveform / parade vertical scale.
    pub scale: ScaleKind,
    /// "Colorize" (default on): the traces are coloured like the picture. Luma waveform:
    /// every point takes the colour of the content that produced it; RGB overlay: pure
    /// red, green and blue, added; vectorscope: hue and saturation of the position;
    /// histogram: bright R, G, B areas that add up to white. Off gives a monochrome look
    /// (single phosphor colour, also for the parade planes and single-channel waveforms). Needs new data when changed.
    pub colourise: bool,
    /// Vectorscope: magnify the centre region by 2x.
    pub zoom: bool,
    /// Waveform: show the additive R/G/B overlay instead of the luma trace.
    pub waveform_rgb: bool,
    /// Histogram: logarithmic vertical scale.
    pub histogram_log: bool,
    /// Vectorscope: also draw the 100 % target boxes.
    pub targets_100: bool,
    /// Vectorscope: draw the skin-tone line.
    pub skin_line: bool,
    /// Soft glow around single-texel waveform / parade traces.
    pub glow: bool,
    /// Hover readouts (cursor line / values under the pointer).
    pub readout: bool,
    /// Waveform mode; `waveform_rgb = true` still forces the RGB overlay.
    pub waveform_mode: WaveformMode,
    /// Parade layout (needs new data when changed).
    pub parade_mode: rawgraph_scopes::ParadeMode,
    /// Histogram drawing mode.
    pub histogram_mode: HistogramMode,
    /// Horizontal low-pass over waveform / parade columns (needs new data when changed).
    pub lowpass: bool,
    /// One-line readout under the toolbar: clipping shares (only when something is
    /// clipped) and the mean saturation.
    pub clip_readout: bool,
    /// Thin marker lines at the top / bottom edge of waveform / parade columns that
    /// contain clipped pixels.
    pub clip_markers: bool,
    /// Frequency scope: also draw the Cb / Cr curves.
    pub frequency_chroma: bool,
    /// Frequency scope: show the 2D spectrum instead of the radial curve.
    pub frequency_2d: bool,
    /// Replaces the real pointer position (screen coordinates); for tests and screenshots.
    #[serde(skip)]
    pub pointer_override: Option<egui::Pos2>,
    #[serde(skip, default = "default_background")]
    pub background: Color32,
    #[serde(skip, default = "default_graticule_color")]
    pub graticule_color: Color32,
    /// Slightly brighter graticule colour used for outer rings, targets, 0 / 100 lines.
    #[serde(skip, default = "default_graticule_strong")]
    pub graticule_strong: Color32,
    #[serde(skip, default = "default_label_color")]
    pub label_color: Color32,
    pub label_size: f32,
}

fn default_background() -> Color32 { ScopeStyle::default().background }
fn default_graticule_color() -> Color32 { ScopeStyle::default().graticule_color }
fn default_graticule_strong() -> Color32 { ScopeStyle::default().graticule_strong }
fn default_label_color() -> Color32 { ScopeStyle::default().label_color }

impl Default for ScopeStyle {
    fn default() -> Self {
        Self {
            gain: 1.0,
            graticule: true,
            scale: ScaleKind::TenBit,
            colourise: true,
            zoom: false,
            waveform_rgb: false,
            histogram_log: false,
            targets_100: false,
            skin_line: true,
            glow: true,
            readout: true,
            waveform_mode: WaveformMode::Luma,
            parade_mode: rawgraph_scopes::ParadeMode::Rgb,
            histogram_mode: HistogramMode::Overlay,
            lowpass: false,
            clip_readout: true,
            clip_markers: true,
            frequency_chroma: false,
            frequency_2d: false,
            pointer_override: None,
            background: Color32::BLACK,
            graticule_color: Color32::from_rgb(62, 62, 66),
            graticule_strong: Color32::from_rgb(98, 98, 104),
            label_color: Color32::from_rgb(140, 140, 146),
            label_size: 10.0,
        }
    }
}
