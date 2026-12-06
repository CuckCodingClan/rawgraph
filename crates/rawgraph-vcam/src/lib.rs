//! Virtual Webcam: publishes the result of a graph as a Windows camera (Teams, Zoom, OBS,
//! browsers can select it). Toolkit-free: the frontends hold a [`Vcam`], push the graph into it
//! and show its [`Panel`]. The camera itself is the media source DLL (`rawgraph-vcam-source`);
//! the two talk through the shared memory defined in `rawgraph-vcam-proto`.

pub mod convert;
pub mod platform;
pub mod publisher;
pub mod source;
pub mod stream;

pub use convert::{Fit, Rgba};
pub use platform::{driver_dll_path, driver_installed, driver_state, install_driver, uninstall_driver, DriverState, DRIVER_DLL};
pub use publisher::{settings_of, Panel, Publisher, Status, Vcam};
pub use source::{pick_image, GraphSource, PickCache, VcamSource};
pub use stream::{Phase, Settings, Streamer};
