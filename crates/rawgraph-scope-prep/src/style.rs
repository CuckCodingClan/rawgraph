//! Pure style vocabulary of the scopes: modes, scale kinds and trace tints (no UI types).

/// Unit of the vertical axis of waveform / parade scales.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ScaleKind {
    /// 10-bit code values: 0, 128, 256, ... 896, 1023.
    #[default]
    TenBit,
    /// Percent, 0 to 100.
    Percent,
}

impl ScaleKind {
    pub fn label(self) -> &'static str {
        match self {
            ScaleKind::TenBit => "10-bit",
            ScaleKind::Percent => "%",
        }
    }
}

/// What the waveform shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum WaveformMode {
    /// Luma (Y') trace.
    #[default]
    Luma,
    /// Additive R/G/B overlay.
    Rgb,
    Red,
    Green,
    Blue,
}

impl WaveformMode {
    pub const ALL: [WaveformMode; 5] = [
        WaveformMode::Luma,
        WaveformMode::Rgb,
        WaveformMode::Red,
        WaveformMode::Green,
        WaveformMode::Blue,
    ];

    pub fn label(self) -> &'static str {
        match self {
            WaveformMode::Luma => "Luma",
            WaveformMode::Rgb => "RGB",
            WaveformMode::Red => "R",
            WaveformMode::Green => "G",
            WaveformMode::Blue => "B",
        }
    }

    /// Single channel the waveform is computed for (`None` for the RGB overlay).
    pub fn channel(self) -> Option<rawgraph_scopes::WaveformChannel> {
        use rawgraph_scopes::WaveformChannel as C;
        match self {
            WaveformMode::Luma => Some(C::Luma),
            WaveformMode::Rgb => None,
            WaveformMode::Red => Some(C::Red),
            WaveformMode::Green => Some(C::Green),
            WaveformMode::Blue => Some(C::Blue),
        }
    }
}

/// How the histogram is drawn (same data in every mode).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum HistogramMode {
    /// R, G, B and luma over each other.
    #[default]
    Overlay,
    /// Four rows: R, G, B, luma.
    Stacked,
    /// Luma only.
    Luma,
}

impl HistogramMode {
    pub const ALL: [HistogramMode; 3] =
        [HistogramMode::Overlay, HistogramMode::Stacked, HistogramMode::Luma];

    pub fn label(self) -> &'static str {
        match self {
            HistogramMode::Overlay => "Overlay",
            HistogramMode::Stacked => "Stacked",
            HistogramMode::Luma => "Luma",
        }
    }
}

/// Menu / title text of a parade mode.
pub fn parade_mode_label(mode: rawgraph_scopes::ParadeMode) -> &'static str {
    match mode {
        rawgraph_scopes::ParadeMode::Rgb => "RGB",
        rawgraph_scopes::ParadeMode::Yrgb => "YRGB",
        rawgraph_scopes::ParadeMode::YCbCr => "YCbCr",
    }
}

/// Tint of the luma waveform / vectorscope trace (near-white with a green cast).
pub const LUMA_TINT: [f32; 3] = [0.72, 1.0, 0.78];
/// Tints of the R, G, B waveform / parade traces.
pub const CHANNEL_TINTS: [[f32; 3]; 3] = [[1.0, 0.22, 0.22], [0.28, 1.0, 0.32], [0.30, 0.48, 1.0]];

/// Pure red, green and blue: the traces of the RGB overlay in the Colorize look, so that
/// equal channels add up to a neutral trace.
pub const PRIMARY_TINTS: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// Tint of the Cb trace of the YCbCr parade.
pub const CB_TINT: [f32; 3] = [0.30, 0.55, 1.0];
/// Tint of the Cr trace of the YCbCr parade.
pub const CR_TINT: [f32; 3] = [1.0, 0.36, 0.30];

/// Trace tints of the parade planes, left to right.
pub fn plane_tints(mode: rawgraph_scopes::ParadeMode) -> Vec<[f32; 3]> {
    use rawgraph_scopes::ParadeMode as M;
    match mode {
        M::Rgb => CHANNEL_TINTS.to_vec(),
        M::Yrgb => vec![LUMA_TINT, CHANNEL_TINTS[0], CHANNEL_TINTS[1], CHANNEL_TINTS[2]],
        M::YCbCr => vec![LUMA_TINT, CB_TINT, CR_TINT],
    }
}
