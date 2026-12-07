//! Pure timelapse logic (no UI, no image decoding, no dependency on the graph crate).
//!
//! * [`sequence`]: frames in capture order, interval and gaps.
//! * [`exposure`]: camera EV from EXIF, exposure jumps, luminance measuring, Holy Grail compensation.
//! * [`deflicker`]: Gaussian target curve and iterative offsets.
//! * [`keyframes`]: automatic keyframes (Douglas-Peucker).
//! * [`interp`]: interpolation between keyframes (linear, hold, ease, Catmull-Rom, PCHIP) with smoothing.
//!
//! Frames are addressed by their index in the sequence; ids are plain `u64` so the graph crate can
//! map its `ImageId` onto them without a dependency in either direction.

pub mod deflicker;
pub mod exposure;
pub mod interp;
pub mod keyframes;
pub mod sequence;

pub use deflicker::{
    deflicker_pass, deflicker_residual, deflicker_residual_to, deflicker_step, deflicker_target, gaussian_smooth, gaussian_smooth_edge, is_converged, Edge,
    DEFLICKER_THRESHOLD_EV,
};
pub use exposure::{camera_ev, ev_jumps, holy_grail, measure_luma, EvJump, HolyGrail, JUMP_MIN_EV};
pub use interp::{sample, series, Interp, Scale, SMOOTHING_RELEASE_FROM};
pub use keyframes::{auto_keyframes_count, auto_keyframes_tolerance};
pub use sequence::{Frame, Gap, Sequence};
