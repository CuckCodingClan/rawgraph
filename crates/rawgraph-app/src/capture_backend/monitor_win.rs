//! Windows monitor capture via GDI. One monitor only, selected by its stable
//! GDI device name (e.g. `\\.\DISPLAY2`). The monitor is re-resolved on every
//! grab, so a moved/resized monitor is followed and an unplugged one is an
//! error — never a silent switch to another display.

use super::convert::{bgrx_buffer_to_rgba, checked_rgba_len};
use super::worker::FrameSource;
use super::{Device, Frame};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{GetLastError, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayDevicesW,
    EnumDisplayMonitors, GdiFlush, GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, DISPLAY_DEVICEW, HDC, HMONITOR,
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

pub fn open(id: &str) -> Result<Box<dyn FrameSource>, String> {
    let src = MonitorSource { name: id.to_string() };
    src.resolve()?; // fail early if absent
    Ok(Box::new(src))
}

struct MonitorSource {
    name: String,
}

impl MonitorSource {
    fn resolve(&self) -> Result<RECT, String> {
        monitors()?
            .into_iter()
            .find(|m| m.name == self.name)
            .map(|m| m.rect)
            .ok_or_else(|| format!("monitor {} is no longer available", self.name))
    }
}

// RAII wrappers so every error path releases GDI objects.
struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) {
        unsafe { ReleaseDC(null_mut(), self.0) };
    }
}
struct MemDc(HDC);
impl Drop for MemDc {
    fn drop(&mut self) {
        unsafe { DeleteDC(self.0) };
    }
}
struct Bitmap(*mut core::ffi::c_void);
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.0) };
    }
}

impl FrameSource for MonitorSource {
    fn grab(&mut self) -> Result<Frame, String> {
        let _dpi = DpiGuard::new();
        let rect = self.resolve()?;
        let w = (rect.right - rect.left).max(0) as u32;
        let h = (rect.bottom - rect.top).max(0) as u32;
        let total = checked_rgba_len(w, h)?;
        let _ = total;

        unsafe {
            let screen = GetDC(null_mut());
            if screen.is_null() {
                return Err("could not access the screen (is the session locked?)".to_string());
            }
            let screen = ScreenDc(screen);
            let mem = CreateCompatibleDC(screen.0);
            if mem.is_null() {
                return Err("CreateCompatibleDC failed".to_string());
            }
            let mem = MemDc(mem);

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
            let bmp = CreateDIBSection(mem.0, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                return Err("could not allocate the capture bitmap".to_string());
            }
            let bmp = Bitmap(bmp);
            let old = SelectObject(mem.0, bmp.0);
            if old.is_null() {
                return Err("SelectObject failed".to_string());
            }
            // Screen DC coordinates are virtual-screen coordinates, so a
            // monitor left/above the primary has a negative origin.
            let ok = BitBlt(mem.0, 0, 0, w as i32, h as i32, screen.0, rect.left, rect.top, SRCCOPY | CAPTUREBLT);
            GdiFlush();
            let err = if ok == 0 { Some(GetLastError()) } else { None };
            // Deselect before reading/dropping the bitmap.
            SelectObject(mem.0, old);
            if let Some(e) = err {
                return Err(format!(
                    "screen grab of {} failed (error {e}); the desktop may be locked or secured",
                    self.name
                ));
            }
            let len = w as usize * h as usize * 4;
            let slice = core::slice::from_raw_parts(bits as *const u8, len);
            let rgba = bgrx_buffer_to_rgba(slice, w, h, (w * 4) as i32)?;
            Ok(Frame { width: w, height: h, rgba })
        }
    }
}
