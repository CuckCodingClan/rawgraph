//! Native, user-triggered, purely local capture transport for the Capture node.
//!
//! * `Mode::Monitor` – one selected display, grabbed with GDI (`BitBlt` from
//!   the virtual-screen DC at that monitor's rectangle, so negative origins
//!   work). Windows only.
//! * `Mode::Webcam` – Media Foundation device enumeration (stable symbolic
//!   link as id) and a source reader negotiated to RGB32. Windows only.
//!
//! Hardware handles are created, read and dropped on one dedicated worker
//! thread (see `worker`); `Stream` only talks to it over channels. Nothing is
//! sent over a network, nothing is recorded, nothing is captured unless the
//! caller asks for a frame. There is never a silent fallback to another
//! monitor or camera: an id that no longer resolves is an error.
//!
//! Known limitations (also reported at runtime where detectable):
//! * GDI cannot see DRM/protected surfaces or some exclusive-fullscreen
//!   content (they come out black); no OS privacy control is bypassed.
//! * Pixel coordinates are physical only when the process is per-monitor DPI
//!   aware (eframe/winit and Slint's winit backend are). Otherwise Windows virtualises them consistently
//!   for both the rectangle and the blit, giving a scaled capture.
//! * Webcam OS privacy settings may deny access; that error is surfaced.
//! * The first few webcam frames are discarded so auto-exposure can settle.// Conversion helpers and the worker are only used by the Windows backends.
#![allow(dead_code)]

mod convert;
#[cfg(windows)]
mod monitor_win;
#[cfg(windows)]
mod webcam_win;
mod worker;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Webcam,
    Monitor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Stable identifier to pass to `Stream::open`.
    pub id: String,
    /// Human-readable label for a selector.
    pub label: String,
}

/// Tightly packed, top-down, opaque RGBA8 (`rgba.len() == width * height * 4`).
#[derive(Clone, Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

const UNSUPPORTED: &str = "native capture is only implemented on Windows";

/// List the devices for `mode`. Never opens a capture stream.
pub fn devices(mode: Mode) -> Result<Vec<Device>, String> {
    #[cfg(windows)]
    {
        match mode {
            Mode::Monitor => monitor_win::devices(),
            Mode::Webcam => webcam_win::devices(),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = mode;
        Err(UNSUPPORTED.to_string())
    }
}

pub struct Stream {
    handle: worker::Handle,
}

impl Stream {
    /// Open exactly the device `id` (as returned by `devices`).
    pub fn open(mode: Mode, id: &str) -> Result<Self, String> {
        #[cfg(windows)]
        {
            let id = id.to_string();
            let handle = match mode {
                Mode::Monitor => worker::Handle::spawn(
                    "capture-monitor",
                    move || monitor_win::open(&id),
                    worker::OPEN_TIMEOUT,
                )?,
                Mode::Webcam => worker::Handle::spawn(
                    "capture-webcam",
                    move || webcam_win::open(&id),
                    worker::OPEN_TIMEOUT,
                )?,
            };
            Ok(Self { handle })
        }
        #[cfg(not(windows))]
        {
            let _ = (mode, id);
            Err(UNSUPPORTED.to_string())
        }
    }

    /// While paused the device thread reads no frames (a bypassed Live Capture node).
    pub fn set_paused(&mut self, paused: bool) {
        self.handle.set_paused(paused);
    }

    /// Grab one frame. Blocks up to a bounded timeout.
    pub fn next_frame(&mut self) -> Result<Frame, String> {
        self.handle.next(worker::FRAME_TIMEOUT)
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn non_windows_is_explicitly_unsupported() {
        assert!(devices(Mode::Monitor).unwrap_err().contains("Windows"));
        assert!(devices(Mode::Webcam).is_err());
        assert!(Stream::open(Mode::Webcam, "x").is_err());
        assert!(Stream::open(Mode::Monitor, "x").is_err());
    }
}
