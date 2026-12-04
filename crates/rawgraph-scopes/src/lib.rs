//! RawGraph scopes: SDR display transform (ACES 2.0 Output Transform), scope computations
//! (histogram, waveform, RGB parade, vectorscope, frequency analysis) and generated test patterns.
//!
//! No UI code lives here; the crate only produces numbers and buffers that the
//! UI layers draw.

pub mod aces2;
pub mod aces2_lut;
pub mod display;
pub mod frequency;
pub mod patterns;
pub mod scopes;

pub use display::*;
pub use frequency::{frequency, FrequencyAnalysis, FrequencyRequest, Spectrum2d};
pub use scopes::*;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_aces2;
#[cfg(test)]
mod tests_spaces;
