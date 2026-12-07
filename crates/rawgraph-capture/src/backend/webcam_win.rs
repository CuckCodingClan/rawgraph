//! Windows webcam capture: Media Foundation enumeration + source reader.
//!
//! * Device id = the device's symbolic link (stable across enumeration order).
//! * Output type is negotiated to RGB32 (source reader video processing
//!   converts MJPG/YUY2/NV12 from standard UVC cameras). The real frame size
//!   and stride are read back from the negotiated type / locked buffer.
//! * COM + Media Foundation are initialised per thread and released by RAII.
//! * OS camera privacy ("Let desktop apps access your camera") is respected;
//!   an access-denied error is surfaced, never worked around.

use super::convert::{bgrx_buffer_to_rgba, bgrx_row_to_rgba, checked_rgba_len};
use super::worker::FrameSource;
use super::{Device, Frame};
use windows::core::{Error, Interface, PWSTR};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};

const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const WARMUP_FRAMES: u32 = 4;
const MAX_READS_PER_FRAME: u32 = 64;

fn describe(ctx: &str, e: &Error) -> String {
    let code = e.code().0 as u32;
    let hint = match code {
        0x8007_0005 => " (access denied — check Windows camera privacy settings)",
        0xC00D_3704 | 0xC00D_3EA2 | 0x8007_001F => " (device busy or unavailable)",
        0xC00D_36B2 => " (no suitable video format)",
        _ => "",
    };
    format!("{ctx}: {e}{hint}")
}

/// COM + Media Foundation lifetime for the current thread.
struct MfSession {
    com_owned: bool,
}
impl MfSession {
    fn new() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let com_owned = if hr.is_ok() {
            true
        } else if hr == RPC_E_CHANGED_MODE {
            false // already initialised differently on this thread; usable, not ours to undo
        } else {
            return Err(describe("COM initialisation failed", &Error::from(hr)));
        };
        if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
            if com_owned {
                unsafe { CoUninitialize() };
            }
            return Err(describe("Media Foundation startup failed", &e));
        }
        Ok(Self { com_owned })
    }
}
impl Drop for MfSession {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            if self.com_owned {
                CoUninitialize();
            }
        }
    }
}

fn get_string(attrs: &IMFAttributes, key: &windows::core::GUID) -> Option<String> {
    let mut p = PWSTR::null();
    let mut len = 0u32;
    unsafe {
        attrs.GetAllocatedString(key, &mut p, &mut len).ok()?;
        if p.is_null() {
            return None;
        }
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// The camera's native mode that `pick_mode` prefers (at least 30 fps, up to full HD).
fn fastest_native_type(reader: &IMFSourceReader) -> Option<IMFMediaType> {
    let mut types = Vec::new();
    let mut modes = Vec::new();
    for i in 0..512u32 {
        let Ok(t) = (unsafe { reader.GetNativeMediaType(FIRST_VIDEO, i) }) else { break };
        let size = unsafe { t.GetUINT64(&MF_MT_FRAME_SIZE) }.ok()?;
        let rate = unsafe { t.GetUINT64(&MF_MT_FRAME_RATE) }.unwrap_or(0);
        let (num, den) = ((rate >> 32) as f32, (rate as u32).max(1) as f32);
        modes.push(((size >> 32) as u32, size as u32, num / den));
        types.push(t);
    }
    let best = super::convert::pick_mode(&modes)?;
    types.into_iter().nth(best)
}

struct Found {
    activate: IMFActivate,
    link: String,
    name: String,
}

/// Enumerate video capture sources. Must run with an `MfSession` alive.
fn enumerate() -> Result<Vec<Found>, String> {
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1).map_err(|e| describe("MFCreateAttributes", &e))?;
        let attrs = attrs.ok_or("MFCreateAttributes returned nothing")?;
        attrs
            .SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )
            .map_err(|e| describe("SetGUID", &e))?;
        let mut array: *mut Option<IMFActivate> = core::ptr::null_mut();
        let mut count = 0u32;
        MFEnumDeviceSources(&attrs, &mut array, &mut count)
            .map_err(|e| describe("camera enumeration failed", &e))?;
        let mut out = Vec::new();
        if !array.is_null() {
            for i in 0..count as usize {
                // Take ownership of each interface pointer; the array itself
                // is then freed without dropping the (moved-out) elements.
                if let Some(act) = core::ptr::read(array.add(i)) {
                    let link = get_string(
                        &act,
                        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
                    );
                    let name = get_string(&act, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME);
                    if let Some(link) = link {
                        out.push(Found {
                            activate: act,
                            name: name.unwrap_or_else(|| "Camera".to_string()),
                            link,
                        });
                    }
                }
            }
            CoTaskMemFree(Some(array as *const _));
        }
        Ok(out)
    }
}

pub fn devices() -> Result<Vec<Device>, String> {
    // Own short-lived thread: keeps COM/MF state off the caller (UI) thread.
    std::thread::Builder::new()
        .name("capture-webcam-enum".into())
        .spawn(|| {
            let _s = MfSession::new()?;
            let list = enumerate()?
                .into_iter()
                .map(|f| Device {
                    id: f.link,
                    label: f.name,
                })
                .collect();
            Ok(list)
        })
        .map_err(|e| format!("could not start enumeration thread: {e}"))?
        .join()
        .map_err(|_| "camera enumeration thread panicked".to_string())?
}

pub fn open(id: &str) -> Result<Box<dyn FrameSource>, String> {
    let session = MfSession::new()?;
    let found = enumerate()?
        .into_iter()
        .find(|f| f.link == id)
        .ok_or_else(|| "the selected camera is no longer connected".to_string())?;
    let label = found.name.clone();
    unsafe {
        let source: IMFMediaSource = found
            .activate
            .ActivateObject()
            .map_err(|e| describe(&format!("could not open camera \"{label}\""), &e))?;
        // From here the source must be shut down on every path.
        let mut cam = WebcamSource {
            reader: None,
            source,
            width: 0,
            height: 0,
            stride: 0,
            warmed: false,
            label,
            _session: session,
        };
        cam.setup()?;
        Ok(Box::new(cam))
    }
}

struct WebcamSource {
    // Field order = drop order: reader first, then source, then MF/COM.
    reader: Option<IMFSourceReader>,
    source: IMFMediaSource,
    width: u32,
    height: u32,
    /// Signed bytes per row of the negotiated type (negative = bottom-up).
    stride: i32,
    warmed: bool,
    label: String,
    _session: MfSession,
}

impl Drop for WebcamSource {
    fn drop(&mut self) {
        self.reader = None;
        unsafe {
            let _ = self.source.Shutdown();
        }
    }
}

impl WebcamSource {
    fn setup(&mut self) -> Result<(), String> {
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 1).map_err(|e| describe("MFCreateAttributes", &e))?;
            let attrs = attrs.ok_or("MFCreateAttributes returned nothing")?;
            // Lets the reader convert MJPG/YUY2/NV12 to RGB32.
            attrs
                .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
                .map_err(|e| describe("reader attributes", &e))?;
            let reader = MFCreateSourceReaderFromMediaSource(&self.source, &attrs)
                .map_err(|e| describe("could not create camera reader", &e))?;
            reader
                .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
                .map_err(|e| describe("stream selection", &e))?;
            reader
                .SetStreamSelection(FIRST_VIDEO, true)
                .map_err(|e| describe("camera has no video stream", &e))?;
            // Without this the reader opens the camera's first mode, which is often a slow
            // uncompressed one (a few fps at 1080p). Failing to pick is not fatal.
            if let Some(native) = fastest_native_type(&reader) {
                let _ = reader.SetCurrentMediaType(FIRST_VIDEO, None, &native);
            }
            let mt = MFCreateMediaType().map_err(|e| describe("MFCreateMediaType", &e))?;
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .and_then(|_| mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32))
                .map_err(|e| describe("media type", &e))?;
            reader
                .SetCurrentMediaType(FIRST_VIDEO, None, &mt)
                .map_err(|e| describe("camera does not provide an RGB32 conversion", &e))?;
            self.reader = Some(reader);
            self.refresh_type()
        }
    }

    /// Read frame size / stride from the currently negotiated output type.
    fn refresh_type(&mut self) -> Result<(), String> {
        unsafe {
            let reader = self.reader.as_ref().ok_or("camera reader closed")?;
            let t = reader
                .GetCurrentMediaType(FIRST_VIDEO)
                .map_err(|e| describe("GetCurrentMediaType", &e))?;
            let packed = t
                .GetUINT64(&MF_MT_FRAME_SIZE)
                .map_err(|e| describe("camera did not report a frame size", &e))?;
            let (w, h) = ((packed >> 32) as u32, packed as u32);
            checked_rgba_len(w, h)?;
            // MF_MT_DEFAULT_STRIDE is a signed value stored in a UINT32.
            // RGB defaults to bottom-up (negative) when it is absent.
            let stride = t
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|v| v as i32)
                .unwrap_or(-((w as i64 * 4) as i32));
            self.width = w;
            self.height = h;
            self.stride = stride;
        }
        Ok(())
    }

    fn read_one(&mut self) -> Result<Frame, String> {
        for _ in 0..MAX_READS_PER_FRAME {
            let mut flags = 0u32;
            let mut sample: Option<IMFSample> = None;
            let reader = self.reader.as_ref().ok_or("camera reader closed")?;
            unsafe {
                reader
                    .ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags as *mut u32), None, Some(&mut sample as *mut Option<IMFSample>))
                    .map_err(|e| describe(&format!("camera \"{}\" read failed", self.label), &e))?;
            }
            let f = flags as i32;
            if f & MF_SOURCE_READERF_ERROR.0 != 0 {
                return Err(format!("camera \"{}\" reported an error (disconnected?)", self.label));
            }
            if f & MF_SOURCE_READERF_ENDOFSTREAM.0 != 0 {
                return Err(format!("camera \"{}\" stopped streaming (disconnected?)", self.label));
            }
            if f & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 != 0 {
                self.refresh_type()?;
            }
            let Some(sample) = sample else { continue }; // gap/tick: try again
            return self.convert(&sample);
        }
        Err("camera produced no frames".to_string())
    }

    fn convert(&self, sample: &IMFSample) -> Result<Frame, String> {
        let (w, h) = (self.width, self.height);
        let total = checked_rgba_len(w, h)?;
        let row_bytes = w as usize * 4;
        unsafe {
            let buf = sample
                .ConvertToContiguousBuffer()
                .map_err(|e| describe("sample buffer", &e))?;
            // Preferred: IMF2DBuffer reports the true pitch and top-row pointer.
            if let Ok(b2) = buf.cast::<IMF2DBuffer2>() {
                let mut top: *mut u8 = core::ptr::null_mut();
                let mut pitch = 0i32;
                let mut start: *mut u8 = core::ptr::null_mut();
                let mut len = 0u32;
                b2.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut top, &mut pitch, &mut start, &mut len)
                    .map_err(|e| describe("Lock2DSize", &e))?;
                let _unlock = Unlock2D(&b2);
                if top.is_null() || start.is_null() || (pitch.unsigned_abs() as usize) < row_bytes {
                    return Err("camera returned an inconsistent 2D buffer".to_string());
                }
                let (lo, hi) = (start as usize, start as usize + len as usize);
                let mut rgba = vec![0u8; total];
                for (y, dst) in rgba.chunks_exact_mut(row_bytes).enumerate() {
                    let addr = (top as isize + y as isize * pitch as isize) as usize;
                    if addr < lo || addr + row_bytes > hi {
                        return Err("camera buffer smaller than its frame".to_string());
                    }
                    let row = core::slice::from_raw_parts(addr as *const u8, row_bytes);
                    bgrx_row_to_rgba(row, dst);
                }
                return Ok(Frame { width: w, height: h, rgba });
            }
            // Fallback: flat buffer laid out per the negotiated stride.
            let mut p: *mut u8 = core::ptr::null_mut();
            let mut cur = 0u32;
            buf.Lock(&mut p, None, Some(&mut cur as *mut u32))
                .map_err(|e| describe("buffer lock", &e))?;
            let _unlock = Unlock1D(&buf);
            if p.is_null() {
                return Err("camera returned an empty buffer".to_string());
            }
            let data = core::slice::from_raw_parts(p as *const u8, cur as usize);
            let rgba = bgrx_buffer_to_rgba(data, w, h, self.stride)?;
            Ok(Frame { width: w, height: h, rgba })
        }
    }
}

struct Unlock2D<'a>(&'a IMF2DBuffer2);
impl Drop for Unlock2D<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Unlock2D();
        }
    }
}
struct Unlock1D<'a>(&'a IMFMediaBuffer);
impl Drop for Unlock1D<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Unlock();
        }
    }
}

impl FrameSource for WebcamSource {
    fn grab(&mut self) -> Result<Frame, String> {
        if !self.warmed {
            // Let auto-exposure / white balance settle; discard first frames.
            for _ in 0..WARMUP_FRAMES {
                self.read_one()?;
            }
            self.warmed = true;
        }
        self.read_one()
    }
}
