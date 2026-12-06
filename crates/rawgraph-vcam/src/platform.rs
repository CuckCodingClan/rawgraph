//! Operating-system side of the Virtual Webcam: the driver registration check, the elevated
//! installer, `MFCreateVirtualCamera` (loaded dynamically, Windows 11 only) and the shared
//! memory the camera's media source creates. Everything else is stubbed with a clear message.

use std::any::Any;
use std::path::{Path, PathBuf};

use rawgraph_vcam_proto::Shared;

/// File name of the media source DLL (shipped next to the executable).
pub const DRIVER_DLL: &str = "rawgraph_vcam_source.dll";

pub const UNSUPPORTED: &str = "Virtual Webcam is only implemented on Windows 11";
pub const NOT_INSTALLED: &str = "RawGraph camera driver not installed";

/// Where the media source DLL is expected: next to the running executable.
pub fn driver_dll_path_in(exe_dir: &Path) -> PathBuf {
    exe_dir.join(DRIVER_DLL)
}

pub fn driver_dll_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(driver_dll_path_in(exe.parent()?))
}

/// Mapped shared memory; the guard keeps the mapping alive.
pub struct Link {
    pub shared: Shared,
    _guard: Box<dyn Any + Send>,
}

impl Link {
    pub fn new(shared: Shared, guard: Box<dyn Any + Send>) -> Self {
        Link { shared, _guard: guard }
    }
}

/// What the publisher thread needs from the system (faked in tests).
pub trait Platform: Send {
    fn driver_installed(&self) -> bool;
    /// Creates and starts the session camera.
    fn start_camera(&mut self) -> Result<(), String>;
    fn stop_camera(&mut self);
    /// The mapping the media source created, once a client app opened the camera.
    fn open_link(&mut self) -> Option<Link>;
    /// Milliseconds on the clock the media source uses for its heartbeat.
    fn now_ms(&self) -> u64;
}

#[cfg(windows)]
pub use win::{driver_installed, install_driver, system_platform};
#[cfg(not(windows))]
pub use other::{driver_installed, install_driver, system_platform};

#[cfg(not(windows))]
mod other {
    use super::*;

    pub fn driver_installed() -> bool {
        false
    }

    pub fn install_driver() -> Result<(), String> {
        Err(UNSUPPORTED.to_owned())
    }

    struct Unsupported(std::time::Instant);
    impl Platform for Unsupported {
        fn driver_installed(&self) -> bool {
            true
        }
        fn start_camera(&mut self) -> Result<(), String> {
            Err(UNSUPPORTED.to_owned())
        }
        fn stop_camera(&mut self) {}
        fn open_link(&mut self) -> Option<Link> {
            None
        }
        fn now_ms(&self) -> u64 {
            self.0.elapsed().as_millis() as u64 + 1
        }
    }

    pub fn system_platform() -> Box<dyn Platform> {
        Box::new(Unsupported(std::time::Instant::now()))
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use rawgraph_vcam_proto::{MAPPING_NAME, MAPPING_SIZE, SOURCE_CLSID};
    use std::ffi::c_void;
    use windows::core::{s, w, Interface, HRESULT, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
    use windows::Win32::Media::MediaFoundation::{
        IMFVirtualCamera, MFStartup, MFVirtualCameraAccess, MFVirtualCameraAccess_CurrentUser, MFVirtualCameraLifetime,
        MFVirtualCameraLifetime_Session, MFVirtualCameraType, MFVirtualCameraType_SoftwareCameraSource, MFSTARTUP_FULL, MF_VERSION,
    };
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Memory::{MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS};
    use windows::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// `HKLM\Software\Classes\CLSID\{..}\InProcServer32` exists (written by `regsvr32`).
    pub fn driver_installed() -> bool {
        let path = wide(&format!("Software\\Classes\\CLSID\\{SOURCE_CLSID}\\InProcServer32"));
        let mut key = HKEY::default();
        // SAFETY: `path` is NUL terminated and outlives the call; the key is closed again.
        unsafe {
            let status = RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr()), None, KEY_READ | KEY_WOW64_64KEY, &mut key);
            if status.is_ok() {
                let _ = RegCloseKey(key);
                true
            } else {
                false
            }
        }
    }

    /// Registers the DLL with `regsvr32 /s`, elevated through the UAC prompt (never silently):
    /// the user confirms the administrator dialog. Returns once the installer was launched.
    pub fn install_driver() -> Result<(), String> {
        let dll = driver_dll_path().filter(|p| p.is_file()).ok_or_else(|| format!("{DRIVER_DLL} not found next to RawGraph"))?;
        let params = wide(&format!("/s \"{}\"", dll.display()));
        // SAFETY: all strings are NUL terminated and live across the call.
        let result = unsafe { ShellExecuteW(None, w!("runas"), w!("regsvr32.exe"), PCWSTR(params.as_ptr()), None, SW_HIDE) };
        if result.0 as isize > 32 {
            Ok(())
        } else {
            Err("The administrator confirmation was cancelled or the installer could not start".to_owned())
        }
    }

    type CreateFn = unsafe extern "system" fn(
        MFVirtualCameraType,
        MFVirtualCameraLifetime,
        MFVirtualCameraAccess,
        PCWSTR,
        PCWSTR,
        *const windows::core::GUID,
        u32,
        *mut *mut c_void,
    ) -> HRESULT;

    fn create_camera() -> Result<IMFVirtualCamera, String> {
        const NEEDS_11: &str = "Virtual Webcam needs Windows 11 (mfsensorgroup.dll is not available)";
        // SAFETY: plain library loading and calling the documented export with valid arguments.
        unsafe {
            let lib: HMODULE = LoadLibraryW(w!("mfsensorgroup.dll")).map_err(|_| NEEDS_11.to_owned())?;
            let proc = GetProcAddress(lib, s!("MFCreateVirtualCamera")).ok_or_else(|| NEEDS_11.to_owned())?;
            let create: CreateFn = std::mem::transmute(proc);
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| format!("Media Foundation could not start: {e}"))?;
            let name = wide(rawgraph_vcam_proto::FRIENDLY_NAME);
            let clsid = wide(SOURCE_CLSID);
            let mut raw: *mut c_void = std::ptr::null_mut();
            let hr = create(
                MFVirtualCameraType_SoftwareCameraSource,
                MFVirtualCameraLifetime_Session,
                MFVirtualCameraAccess_CurrentUser,
                PCWSTR(name.as_ptr()),
                PCWSTR(clsid.as_ptr()),
                std::ptr::null(),
                0,
                &mut raw,
            );
            hr.ok().map_err(|e| format!("Could not create the virtual camera: {e}"))?;
            if raw.is_null() {
                return Err("Could not create the virtual camera".to_owned());
            }
            Ok(IMFVirtualCamera::from_raw(raw))
        }
    }

    struct View {
        handle: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
    }
    // The view is plain shared memory; the handle is only closed on drop.
    unsafe impl Send for View {}
    impl Drop for View {
        fn drop(&mut self) {
            // SAFETY: both were returned by the OS and are released exactly once.
            unsafe {
                let _ = UnmapViewOfFile(self.view);
                let _ = CloseHandle(self.handle);
            }
        }
    }

    /// Opens the named mapping the media source created; `None` while it does not exist or is
    /// not initialised yet.
    pub fn open_mapping(name: &str) -> Option<Link> {
        let name = wide(name);
        // SAFETY: NUL terminated name; the view stays mapped as long as the returned guard lives.
        unsafe {
            let handle = OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, PCWSTR(name.as_ptr())).ok()?;
            let view = MapViewOfFile(handle, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, MAPPING_SIZE);
            if view.Value.is_null() {
                let _ = CloseHandle(handle);
                return None;
            }
            let guard = View { handle, view };
            let shared = Shared::from_raw(view.Value as *mut u8);
            shared.is_valid().then(|| Link::new(shared, Box::new(guard)))
        }
    }

    pub fn tick_ms() -> u64 {
        // SAFETY: no arguments.
        unsafe { GetTickCount64() }
    }

    struct Windows {
        camera: Option<IMFVirtualCamera>,
    }

    // The camera object is created and used on the publisher thread only.
    unsafe impl Send for Windows {}

    impl Platform for Windows {
        fn driver_installed(&self) -> bool {
            driver_installed()
        }
        fn start_camera(&mut self) -> Result<(), String> {
            let cam = create_camera()?;
            // SAFETY: valid interface; no callback.
            unsafe { cam.Start(None) }.map_err(|e| format!("Could not start the virtual camera: {e}"))?;
            self.camera = Some(cam);
            Ok(())
        }
        fn stop_camera(&mut self) {
            if let Some(cam) = self.camera.take() {
                // SAFETY: valid interface; Shutdown removes the session camera.
                unsafe {
                    let _ = cam.Shutdown();
                }
            }
        }
        fn open_link(&mut self) -> Option<Link> {
            open_mapping(MAPPING_NAME)
        }
        fn now_ms(&self) -> u64 {
            tick_ms()
        }
    }

    pub fn system_platform() -> Box<dyn Platform> {
        Box::new(Windows { camera: None })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};
        use windows::Win32::Foundation::INVALID_HANDLE_VALUE;

        #[test]
        fn a_mapping_created_elsewhere_is_opened_and_shared() {
            let name = format!("Local\\RawGraphVcamTest{}", std::process::id());
            assert!(open_mapping(&name).is_none(), "absent mapping");
            let wname = wide(&name);
            // SAFETY: test-only mapping with a private name, closed at the end.
            unsafe {
                let h = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, MAPPING_SIZE as u32, PCWSTR(wname.as_ptr())).unwrap();
                assert!(open_mapping(&name).is_none(), "zeroed mapping is not initialised yet");
                let view = MapViewOfFile(h, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, MAPPING_SIZE);
                let dll_side = Shared::from_raw(view.Value as *mut u8);
                dll_side.init();
                dll_side.set_request(Some((1280, 720, 30, rawgraph_vcam_proto::Format::Nv12)));
                dll_side.consumer_heartbeat(tick_ms());
                let link = open_mapping(&name).expect("initialised mapping");
                assert_eq!(link.shared.request().map(|r| r.width), Some(1280));
                link.shared.write_frame(2, 2, rawgraph_vcam_proto::Format::Bgra, &[1; 16]).unwrap();
                let mut out = Vec::new();
                assert!(dll_side.read_frame(&mut out).is_some());
                drop(link);
                let _ = UnmapViewOfFile(view);
                let _ = CloseHandle(h);
            }
        }

        #[test]
        fn the_clock_runs_and_the_registry_check_does_not_panic() {
            let a = tick_ms();
            assert!(a > 0);
            let _ = driver_installed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_driver_dll_sits_next_to_the_exe() {
        let p = driver_dll_path_in(Path::new("app"));
        assert_eq!(p.file_name().and_then(|n| n.to_str()), Some("rawgraph_vcam_source.dll"));
        assert_eq!(p.parent(), Some(Path::new("app")));
    }
}
