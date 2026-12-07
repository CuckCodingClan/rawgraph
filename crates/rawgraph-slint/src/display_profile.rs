//! Per-window display profile tracking. All callbacks run on the Slint thread.
use rawgraph_core::color::DisplayProfile;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::path::PathBuf;
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq)]
pub struct MonitorInfo {
    pub id: String,
    pub name: String,
    pub rect: [i32; 4],
    pub primary: bool,
    /// Device interface path of the monitor (stable while the display names are renumbered), where known.
    pub device: Option<String>,
}

type Listener = Box<dyn Fn(&DisplayProfile)>;
static ENABLED: AtomicBool = AtomicBool::new(true);
thread_local! {
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
    static LAST: RefCell<DisplayProfile> = RefCell::new(DisplayProfile::srgb());
}

pub fn on_change(f: impl Fn(&DisplayProfile) + 'static) {
    LISTENERS.with(|listeners| listeners.borrow_mut().push(Box::new(f)));
}
pub fn notify_main(profile: &DisplayProfile) {
    LAST.with(|p| *p.borrow_mut() = profile.clone());
    let effective = effective(profile);
    LISTENERS.with(|listeners| {
        for listener in listeners.borrow().iter() { listener(&effective); }
    });
}
pub fn effective(profile: &DisplayProfile) -> DisplayProfile {
    if enabled() { profile.clone() } else { DisplayProfile::srgb() }
}
pub fn enabled() -> bool { ENABLED.load(Ordering::SeqCst) }
pub fn set_enabled(value: bool) {
    if ENABLED.swap(value, Ordering::SeqCst) != value {
        let profile = LAST.with(|p| p.borrow().clone());
        notify_main(&profile);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Key { monitor: Option<String>, path: Option<PathBuf>, modified: Option<SystemTime> }
fn key(monitor: Option<String>, path: Option<PathBuf>) -> Key {
    let modified = path.as_ref().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok());
    Key { monitor, path, modified }
}
fn profile_path(id: &str) -> Result<Option<PathBuf>, String> {
    if let Some(path) = std::env::var_os("RAWGRAPH_DISPLAY_ICC") { return Ok(Some(path.into())); }
    platform::profile_path(id)
}
fn read_profile(path: Result<Option<PathBuf>, String>) -> (DisplayProfile, String) {
    let result = path.and_then(|path| {
        let path = path.ok_or_else(|| "no profile assigned".to_string())?;
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        rawgraph_io::display_profile_from_icc(&bytes)
    });
    match result { Ok(p) => (p, String::new()), Err(e) => (DisplayProfile::srgb(), e) }
}
pub fn profile_for_monitor(id: &str) -> (DisplayProfile, String) { read_profile(profile_path(id)) }
pub fn monitors() -> Vec<MonitorInfo> { platform::monitors() }
pub fn monitor_of_window(w: &slint::Window) -> Option<String> { platform::monitor_of_window(w) }
pub fn mouse_down() -> bool { platform::mouse_down() }

/// Starts a re-announcement of the main window's profile (a window that borrowed the viewer profile gives it back).
pub fn renotify() {
    let p = LAST.with(|p| p.borrow().clone());
    notify_main(&p);
}

pub struct ProfileWatch { key: Option<Key>, profile: DisplayProfile, note: String }
impl Default for ProfileWatch {
    fn default() -> Self { Self::new() }
}
impl ProfileWatch {
    pub fn new() -> Self { Self { key: None, profile: DisplayProfile::srgb(), note: String::new() } }
    pub fn current(&self) -> &DisplayProfile { &self.profile }
    pub fn note(&self) -> &str { &self.note }
    pub fn poll(&mut self, w: &slint::Window) -> Option<DisplayProfile> {
        let monitor = monitor_of_window(w);
        let path = profile_path(monitor.as_deref().unwrap_or(""));
        let next = key(monitor, path.as_ref().ok().cloned().flatten());
        if self.key.as_ref() == Some(&next) { return None; }
        self.key = Some(next);
        (self.profile, self.note) = read_profile(path);
        Some(self.profile.clone())
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr};
    use windows_sys::Win32::Foundation::{LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::ColorSystem::GetICMProfileW;

    fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }
    fn text(s: &[u16]) -> String {
        String::from_utf16_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())])
    }
    fn info(monitor: HMONITOR) -> Option<MONITORINFOEXW> {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } == 0 { None } else { Some(info) }
    }
    unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        if let Some(info) = info(monitor) {
            let id = text(&info.szDevice);
            let mut device = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            let name = if unsafe { EnumDisplayDevicesW(info.szDevice.as_ptr(), 0, &mut device, 0) } != 0 {
                text(&device.DeviceString)
            } else { id.clone() };
            let r = info.monitorInfo.rcMonitor;
            // EDD_GET_DEVICE_INTERFACE_NAME (1): DeviceID is the device path of the monitor.
            let mut interface = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            let device = (unsafe { EnumDisplayDevicesW(info.szDevice.as_ptr(), 0, &mut interface, 1) } != 0).then(|| text(&interface.DeviceID)).filter(|d| !d.is_empty());
            let entry = MonitorInfo { id, name, rect: [r.left, r.top, r.right - r.left, r.bottom - r.top], primary: info.monitorInfo.dwFlags & 1 != 0, device };
            unsafe { &mut *(data as *mut Vec<MonitorInfo>) }.push(entry);
        }
        1
    }
    pub fn monitors() -> Vec<MonitorInfo> {
        let mut result = Vec::new();
        unsafe { EnumDisplayMonitors(ptr::null_mut(), ptr::null(), Some(collect), &mut result as *mut _ as LPARAM); }
        result
    }
    pub fn monitor_of_window(w: &slint::Window) -> Option<String> {
        let provider = w.window_handle();
        let handle = provider.window_handle().ok()?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else { return None };
        let monitor = unsafe { MonitorFromWindow(handle.hwnd.get() as _, MONITOR_DEFAULTTONEAREST) };
        info(monitor).map(|i| text(&i.szDevice))
    }
    /// True while a mouse button is held (a window is being dragged or resized). Both physical buttons count:
    /// with swapped buttons the right one drags.
    pub fn mouse_down() -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        let held = |vk: i32| (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0;
        held(0x01) || held(0x02)
    }
    pub fn profile_path(id: &str) -> Result<Option<PathBuf>, String> {
        if id.is_empty() { return Ok(None); }
        let device = wide(id);
        let dc = unsafe { CreateDCW(ptr::null(), device.as_ptr(), ptr::null(), ptr::null()) };
        if dc.is_null() { return Err(format!("cannot open display {id}")); }
        let mut size = 0;
        unsafe { GetICMProfileW(dc, &mut size, ptr::null_mut()); }
        let mut buffer = vec![0u16; size as usize];
        let ok = size > 0 && unsafe { GetICMProfileW(dc, &mut size, buffer.as_mut_ptr()) } != 0;
        unsafe { DeleteDC(dc); }
        if !ok { return Ok(None); }
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        Ok(Some(OsString::from_wide(&buffer[..end]).into()))
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    pub fn monitors() -> Vec<MonitorInfo> { Vec::new() }
    pub fn monitor_of_window(_: &slint::Window) -> Option<String> { None }
    pub fn mouse_down() -> bool { false }
    pub fn profile_path(_: &str) -> Result<Option<PathBuf>, String> { Ok(None) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_tracks_monitor_path_and_mtime() {
        let t = SystemTime::UNIX_EPOCH;
        let original = Key { monitor: Some("display1".into()), path: Some("a.icc".into()), modified: Some(t) };
        let mut changed = original.clone();
        changed.monitor = Some("display2".into());
        assert_ne!(original, changed);
        changed = original.clone();
        changed.path = Some("b.icc".into());
        assert_ne!(original, changed);
        changed = original.clone();
        changed.modified = Some(t + std::time::Duration::from_secs(1));
        assert_ne!(original, changed);
        assert_eq!(original, original.clone());
    }
    #[test]
    fn disabled_uses_srgb() {
        let mut profile = DisplayProfile::srgb();
        profile.name = "custom".into();
        set_enabled(true);
        assert_eq!(effective(&profile).name, "custom");
        set_enabled(false);
        assert!(effective(&profile).is_srgb());
        set_enabled(true);
    }
}
