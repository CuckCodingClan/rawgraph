//! Windows monitor capture via GDI. One monitor only, selected by its stable
//! GDI device name (e.g. `\\.\DISPLAY2`). The monitor is re-resolved about once a second and
//! after a failed grab, so a moved/resized monitor is followed and an unplugged one is an
//! error — never a silent switch to another display. The screen DC, memory DC and DIB section
//! live across grabs and are only rebuilt when the monitor's size changes.

use super::convert::{bgrx_buffer_to_rgba, checked_rgba_len};
use super::worker::FrameSource;
use super::{Device, Frame};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{GetLastError, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayDevicesW,
    EnumDisplayMonitors, GdiFlush, GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DISPLAY_DEVICEW, HDC, HMONITOR,
    MONITORINFOEXW, SRCCOPY,
};
use windows_sys::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

const MONITORINFOF_PRIMARY: u32 = 1;

/// Makes this thread per-monitor DPI aware for its lifetime so rectangles and
/// blits are in physical pixels (negative origins included); restores after.
struct DpiGuard(*mut core::ffi::c_void);
impl DpiGuard {
    fn new() -> Self {
        // Returns the previous context (NULL if unsupported, e.g. old Windows).
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}
impl Drop for DpiGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

struct Mon {
    name: String,
    rect: RECT,
    primary: bool,
}

fn wide_to_string(w: &[u16]) -> String {
    let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..n])
}

unsafe extern "system" fn enum_cb(h: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> i32 {
    // EnumDisplayMonitors calls back synchronously with a pointer to the live list in monitors().
    let list = unsafe { &mut *(data as *mut Vec<Mon>) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = core::mem::size_of::<MONITORINFOEXW>() as u32;
    // MONITORINFOEXW starts with MONITORINFO; cbSize tells Windows the full writable size.
    if unsafe { GetMonitorInfoW(h, &mut info.monitorInfo) } != 0 {
        list.push(Mon {
            name: wide_to_string(&info.szDevice),
            rect: info.monitorInfo.rcMonitor,
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    1 // continue
}

fn monitors() -> Result<Vec<Mon>, String> {
    let _dpi = DpiGuard::new();
    let mut list: Vec<Mon> = Vec::new();
    let ok = unsafe { EnumDisplayMonitors(null_mut(), null(), Some(enum_cb), &mut list as *mut _ as LPARAM) };
    if ok == 0 {
        return Err(format!("EnumDisplayMonitors failed (error {})", unsafe { GetLastError() }));
    }
    // Stable order: primary first, then by position, then name.
    list.sort_by(|a, b| {
        b.primary
            .cmp(&a.primary)
            .then(a.rect.left.cmp(&b.rect.left))
            .then(a.rect.top.cmp(&b.rect.top))
            .then(a.name.cmp(&b.name))
    });
    Ok(list)
}

fn friendly_name(device_name: &str) -> Option<String> {
    let wname: Vec<u16> = device_name.encode_utf16().chain(Some(0)).collect();
    let mut dd: DISPLAY_DEVICEW = unsafe { core::mem::zeroed() };
    dd.cb = core::mem::size_of::<DISPLAY_DEVICEW>() as u32;
    // Child 0 of the adapter output is the attached monitor.
    if unsafe { EnumDisplayDevicesW(wname.as_ptr(), 0, &mut dd, 0) } == 0 {
        return None;
    }
    let s = wide_to_string(&dd.DeviceString);
    (!s.is_empty()).then_some(s)
}

pub fn devices() -> Result<Vec<Device>, String> {
    let mons = monitors()?;
    if mons.is_empty() {
        return Err("no monitors found".to_string());
    }
    Ok(mons
        .into_iter()
        .map(|m| {
            let w = m.rect.right - m.rect.left;
            let h = m.rect.bottom - m.rect.top;
            let nice = friendly_name(&m.name).unwrap_or_else(|| "Display".to_string());
            let label = format!(
                "{nice} — {w}×{h} at ({}, {}){} [{}]",
                m.rect.left,
                m.rect.top,
                if m.primary { ", primary" } else { "" },
                m.name
            );
            Device { id: m.name, label }
        })
        .collect())
}

/// How often the monitor rectangle is looked up again while grabs succeed.
const RESOLVE_EVERY: Duration = Duration::from_secs(1);

pub fn open(id: &str) -> Result<Box<dyn FrameSource>, String> {
    let mut src = MonitorSource { name: id.to_string(), rect: None, resolved_at: None, gdi: None };
    src.resolve()?; // fail early if absent
    Ok(Box::new(src))
}

/// The GDI objects of one capture size; released together when dropped or replaced.
struct Gdi {
    screen: HDC,
    mem: HDC,
    bmp: *mut core::ffi::c_void,
    old: *mut core::ffi::c_void,
    bits: *const u8,
    w: u32,
    h: u32,
}

impl Gdi {
    fn new(w: u32, h: u32) -> Result<Self, String> {
        checked_rgba_len(w, h)?;
        unsafe {
            let screen = GetDC(null_mut());
            if screen.is_null() {
                return Err("could not access the screen (is the session locked?)".to_string());
            }
            let mem = CreateCompatibleDC(screen);
            if mem.is_null() {
                ReleaseDC(null_mut(), screen);
                return Err("CreateCompatibleDC failed".to_string());
            }
            let mut bmi: BITMAPINFO = core::mem::zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: core::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // negative = top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..core::mem::zeroed()
            };
            let mut bits: *mut core::ffi::c_void = null_mut();
            let bmp = CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                DeleteDC(mem);
                ReleaseDC(null_mut(), screen);
                return Err("could not allocate the capture bitmap".to_string());
            }
            let old = SelectObject(mem, bmp);
            if old.is_null() {
                DeleteObject(bmp);
                DeleteDC(mem);
                ReleaseDC(null_mut(), screen);
                return Err("SelectObject failed".to_string());
            }
            Ok(Self { screen, mem, bmp, old, bits: bits as *const u8, w, h })
        }
    }
}

impl Drop for Gdi {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.mem);
            ReleaseDC(null_mut(), self.screen);
        }
    }
}

struct MonitorSource {
    name: String,
    rect: Option<RECT>,
    resolved_at: Option<Instant>,
    gdi: Option<Gdi>,
}

impl MonitorSource {
    /// Looks the monitor up (enumerates the displays) and remembers its rectangle.
    fn resolve(&mut self) -> Result<RECT, String> {
        let rect = monitors()?
            .into_iter()
            .find(|m| m.name == self.name)
            .map(|m| m.rect)
            .ok_or_else(|| format!("monitor {} is no longer available", self.name))?;
        self.rect = Some(rect);
        self.resolved_at = Some(Instant::now());
        Ok(rect)
    }

    /// The cached rectangle, looked up again when it is older than [`RESOLVE_EVERY`].
    fn current_rect(&mut self) -> Result<RECT, String> {
        match (self.rect, self.resolved_at) {
            (Some(r), Some(t)) if t.elapsed() < RESOLVE_EVERY => Ok(r),
            _ => self.resolve(),
        }
    }

    fn blit(&mut self, rect: RECT) -> Result<Frame, String> {
        let w = (rect.right - rect.left).max(0) as u32;
        let h = (rect.bottom - rect.top).max(0) as u32;
        checked_rgba_len(w, h)?;
        if self.gdi.as_ref().is_none_or(|g| (g.w, g.h) != (w, h)) {
            self.gdi = None; // release the old objects before allocating new ones
            self.gdi = Some(Gdi::new(w, h)?);
        }
        let gdi = self.gdi.as_ref().ok_or("capture bitmap missing")?;
        unsafe {
            // Screen DC coordinates are virtual-screen coordinates, so a
            // monitor left/above the primary has a negative origin. No CAPTUREBLT: it makes
            // Windows hide and re-show the mouse pointer on every grab (the pointer flickers at
            // the capture rate); DWM composes layered windows into the screen DC anyway.
            let ok = BitBlt(gdi.mem, 0, 0, w as i32, h as i32, gdi.screen, rect.left, rect.top, SRCCOPY);
            GdiFlush();
            if ok == 0 {
                let e = GetLastError();
                return Err(format!("screen grab of {} failed (error {e}); the desktop may be locked or secured", self.name));
            }
            let slice = core::slice::from_raw_parts(gdi.bits, w as usize * h as usize * 4);
            let rgba = bgrx_buffer_to_rgba(slice, w, h, (w * 4) as i32)?;
            Ok(Frame { width: w, height: h, rgba })
        }
    }
}

impl FrameSource for MonitorSource {
    fn grab(&mut self) -> Result<Frame, String> {
        let _dpi = DpiGuard::new();
        let rect = self.current_rect()?;
        match self.blit(rect) {
            Ok(f) => Ok(f),
            Err(_) => {
                // The display may have changed (resolution, session switch): look again and rebuild
                // the GDI objects once before giving up.
                self.gdi = None;
                let rect = self.resolve()?;
                self.blit(rect)
            }
        }
    }
}
