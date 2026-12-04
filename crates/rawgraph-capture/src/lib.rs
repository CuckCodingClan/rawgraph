//! Frontend-agnostic Live Capture: native webcam / monitor capture backends (Windows), the
//! per-node Live Capture runtime that publishes the newest frame to an image provider, and the
//! background re-read of capture metadata. No UI toolkit in here: frontends pass a [`Notify`]
//! callback (egui `request_repaint`, Slint `invoke_from_event_loop`, ...) and implement
//! [`LiveSink`] on their image provider.

pub mod backend;
pub mod live;
pub mod refresh;

pub use backend::{devices, Device, Frame, Mode, Stream};
pub use live::{
    frame_to_image, norm_point, rates_line, reduce_rect, LiveCaptures, LiveNode, LiveSink, mode_label, RateCounter, Region,
    Status, Thumb, MIN_REGION,
};
pub use refresh::{failure_marker, is_failure_marker, CaptureRefresh};

/// Called from worker threads when something a UI shows has changed (wake the frontend up).
pub type Notify = std::sync::Arc<dyn Fn() + Send + Sync>;
