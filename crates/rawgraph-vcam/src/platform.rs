//! Operating-system side of the Virtual Webcam: the driver registration check, the elevated
//! installer, `MFCreateVirtualCamera` (loaded dynamically, Windows 11 only) and the shared
//! memory the camera's media source creates. Everything else is stubbed with a clear message.
//!
//! Driver install: the DLL is loaded by the Windows Frame Server (a service), so it must not stay
//! in a user-writable folder. One elevated step (the user confirms the UAC prompt) copies it to
//! `%ProgramFiles%\RawGraph\VirtualCamera\` (writable by administrators only) and registers that
//! copy, using full paths into the system folder only (no bare program names).
//!
//! The copy has a versioned name (`rawgraph_vcam_source-<version>-<hash of the bytes>.dll`): the
//! Frame Server keeps the registered DLL loaded for minutes after the last app closed, so an update
//! never overwrites it. The new file is registered, older ones are deleted best-effort (a locked one
//! goes with a later install or uninstall).

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rawgraph_vcam_proto::Shared;

/// File name of the media source DLL (shipped next to the executable).
pub const DRIVER_DLL: &str = "rawgraph_vcam_source.dll";
/// Folder below `%ProgramFiles%` the registered copy lives in.
pub const INSTALL_SUBDIR: [&str; 2] = ["RawGraph", "VirtualCamera"];

pub const UNSUPPORTED: &str = "Virtual Webcam is only implemented on Windows 11";
pub const NOT_INSTALLED: &str = "RawGraph camera driver not installed";
/// `MFCreateVirtualCamera` exists from Windows 11 (build 22000); `mfsensorgroup.dll` alone exists earlier.
pub const NEEDS_11: &str = "Virtual Webcam needs Windows 11 (build 22000): MFCreateVirtualCamera is not available";
/// Only one RawGraph process may publish the camera.
pub const PRODUCER_MUTEX: &str = "Local\\RawGraphVirtualCameraProducer";
pub const ALREADY_PUBLISHING: &str = "Another RawGraph window already publishes the camera";

/// Where the media source DLL ships: next to the running executable (the copy source).
pub fn driver_dll_path_in(exe_dir: &Path) -> PathBuf {
    exe_dir.join(DRIVER_DLL)
}

pub fn driver_dll_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(driver_dll_path_in(exe.parent()?))
}

/// The unversioned name below the install folder (marks the folder; also what older builds registered).
pub fn installed_dll_path_in(program_files: &Path) -> PathBuf {
    let mut p = program_files.to_path_buf();
    p.extend(INSTALL_SUBDIR);
    p.join(DRIVER_DLL)
}

/// Short content hash for the file name (FNV-1a 64, folded to 32 bits, 8 hex digits).
pub fn short_hash(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:08x}", (h ^ (h >> 32)) as u32)
}

/// File name of the registered copy: `rawgraph_vcam_source-<version>-<hash>.dll`.
pub fn versioned_dll_name(version: &str, hash: &str) -> String {
    let stem = DRIVER_DLL.strip_suffix(".dll").unwrap_or(DRIVER_DLL);
    format!("{stem}-{version}-{hash}.dll")
}

/// The registered copy for a shipped DLL with this content hash.
pub fn installed_versioned_path_with_hash(program_files: &Path, hash: &str) -> PathBuf {
    let dir = installed_dll_path_in(program_files).parent().map(Path::to_path_buf).unwrap_or_default();
    dir.join(versioned_dll_name(env!("CARGO_PKG_VERSION"), hash))
}

/// The registered copy for the shipped DLL bytes.
pub fn installed_versioned_path_in(program_files: &Path, dll_bytes: &[u8]) -> PathBuf {
    installed_versioned_path_with_hash(program_files, &short_hash(dll_bytes))
}

/// How the camera driver is registered on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverState {
    /// Not registered, or registered with a file that no longer exists.
    Missing,
    /// Registered and its file exists, but it is not the current copy in Program Files (older
    /// RawGraph, other location, older build). It works; an update replaces it.
    Outdated,
    /// The shipped DLL is installed in Program Files and registered there.
    Installed,
}

impl DriverState {
    /// The camera can be created (something usable is registered).
    pub fn usable(self) -> bool {
        self != DriverState::Missing
    }
}

/// Compares two Windows paths the way the file system does (case, slash direction, quotes).
pub fn same_windows_path(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        s.trim().trim_matches('"').replace('/', "\\").trim_end_matches('\\').to_lowercase()
    }
    norm(a) == norm(b)
}

/// Pure rule behind `driver_state`. `registered` is the InProcServer32 default value;
/// `current` tells whether the installed copy equals the shipped DLL (`None` when it cannot
/// be compared, which counts as current).
pub fn classify_driver(registered: Option<&str>, expected: &str, registered_exists: bool, current: Option<bool>) -> DriverState {
    let Some(reg) = registered else { return DriverState::Missing };
    if !registered_exists {
        return DriverState::Missing;
    }
    if !same_windows_path(reg, expected) || current == Some(false) {
        DriverState::Outdated
    } else {
        DriverState::Installed
    }
}

/// What the Install / Update / Uninstall buttons offer for a state: (install label, uninstall).
pub fn driver_offers(state: DriverState, windows: bool) -> (Option<&'static str>, bool) {
    if !windows {
        return (None, false);
    }
    match state {
        DriverState::Missing => (Some("Install camera driver"), false),
        DriverState::Outdated => (Some("Update camera driver"), true),
        DriverState::Installed => (None, true),
    }
}

/// A program to start elevated (`ShellExecute` verb `runas`) with its parameter line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Elevated {
    pub program: String,
    pub params: String,
}

/// A path as a `cmd.exe` argument. It is wrapped in quotes, so spaces and `&` are safe; a quote
/// or a `%` (variable expansion happens inside quotes) cannot be quoted and is refused.
fn cmd_quote(path: &str) -> Result<String, String> {
    if path.is_empty() || path.contains(['"', '%', '\r', '\n', '\0']) {
        return Err(format!("The path \"{path}\" cannot be used by the installer"));
    }
    Ok(format!("\"{path}\""))
}

fn join_win(dir: &str, name: &str) -> String {
    format!("{}\\{name}", dir.trim_end_matches('\\'))
}

fn parent_win(path: &str) -> Option<&str> {
    path.rsplit_once('\\').map(|(dir, _)| dir).filter(|d| !d.is_empty())
}

/// `cmd.exe /c "<commands>"` with the system tools by full path. `/s` removes exactly the
/// outer quotes, so every inner path keeps its own quotes.
fn cmd_line(system32: &str, commands: &str) -> Elevated {
    Elevated { program: join_win(system32, "cmd.exe"), params: format!("/d /v:off /e:on /s /c \"{commands}\"") }
}

/// Whether `name` is a copy of our DLL (`rawgraph_vcam_source*.dll`, any case).
pub fn is_our_dll(name: &str) -> bool {
    let stem = DRIVER_DLL.strip_suffix(".dll").unwrap_or(DRIVER_DLL).to_ascii_lowercase();
    let lower = name.to_ascii_lowercase();
    lower.starts_with(&stem) && lower.ends_with(".dll")
}

/// The single elevated install step (no `%` anywhere, so no environment variable can be expanded
/// into the elevated line): create the folder, put the DLL under its versioned name (copied to a
/// temporary name and moved into place, so a partial copy never carries the final name; `reuse` =
/// the final file is already complete and is kept, it may be loaded), register it, then delete the
/// `old` copies, given as full paths (best effort). If the copy or registration fails the final
/// file is removed again and the exit code is 1.
pub fn install_command(system32: &str, source: &str, installed: &str, old: &[String], reuse: bool) -> Result<Elevated, String> {
    let dir = parent_win(installed).ok_or_else(|| "The install folder is unknown".to_owned())?;
    let (qdir, src, dst) = (cmd_quote(dir)?, cmd_quote(source)?, cmd_quote(installed)?);
    let tmp = cmd_quote(&format!("{installed}.tmp"))?;
    let regsvr = cmd_quote(&join_win(system32, "regsvr32.exe"))?;
    let put = if reuse { "ver >nul".to_owned() } else { format!("copy /y {src} {tmp} >nul && move /y {tmp} {dst} >nul") };
    let mut cleanup = String::new();
    // A name cmd cannot quote safely is skipped (it stays; it cannot occur in the admin folder).
    for q in old.iter().filter_map(|o| cmd_quote(o).ok()) {
        cleanup.push_str(&format!("del /f /q {q} 2>nul & "));
    }
    Ok(cmd_line(
        system32,
        &format!("md {qdir} 2>nul & del /f /q {tmp} 2>nul & {put} && {regsvr} /s {dst} && ({cleanup}exit /b 0) || (del /f /q {dst} 2>nul & del /f /q {tmp} 2>nul & exit /b 1)"),
    ))
}

/// Removes the registration, then every copy of the DLL in the install folder (best effort: one the
/// Frame Server still has loaded stays until a later install or uninstall) and the folders when
/// empty. `installed` is any file name in the install folder. The key is deleted with `reg.exe`, so
/// no DLL is loaded as administrator: an older registration may point at a file the user can
/// change. Exit code 0 when the key is gone.
pub fn uninstall_command(system32: &str, installed: &str, clsid: &str) -> Result<Elevated, String> {
    let dir = parent_win(installed).ok_or_else(|| "The install folder is unknown".to_owned())?;
    let vendor = parent_win(dir);
    let stem = DRIVER_DLL.strip_suffix(".dll").unwrap_or(DRIVER_DLL);
    let pattern = cmd_quote(&join_win(dir, &format!("{stem}*.dll")))?;
    let tmps = cmd_quote(&join_win(dir, &format!("{stem}*.dll.tmp")))?;
    let qdir = cmd_quote(dir)?;
    let key = cmd_quote(&format!("HKLM\\Software\\Classes\\CLSID\\{clsid}"))?;
    let reg = cmd_quote(&join_win(system32, "reg.exe"))?;
    let mut cleanup = format!("del /f /q {pattern} 2>nul & del /f /q {tmps} 2>nul & rd {qdir} 2>nul");
    if let Some(v) = vendor {
        cleanup.push_str(&format!(" & rd {} 2>nul", cmd_quote(v)?));
    }
    Ok(cmd_line(system32, &format!("{reg} delete {key} /f >nul && ({cleanup} & exit /b 0)")))
}

/// The message for a finished elevated step with a non-zero exit code.
pub fn elevated_failure(code: u32, installing: bool) -> String {
    if installing {
        format!("The camera driver could not be installed (code {code}). Close apps that use the RawGraph camera and try again")
    } else {
        format!("The camera driver could not be removed (code {code}). Close apps that use the RawGraph camera and try again")
    }
}

/// Mapped shared memory; the guard keeps the mapping alive.
pub struct Link {
    pub shared: Shared,
    _guard: Box<dyn Any + Send + Sync>,
}

impl Link {
    pub fn new(shared: Shared, guard: Box<dyn Any + Send + Sync>) -> Self {
        Link { shared, _guard: guard }
    }
}

/// A clock usable from another thread (the heartbeat thread).
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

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
    /// The same clock as a shareable closure.
    fn clock(&self) -> Clock;
}

#[cfg(windows)]
pub use win::{driver_installed, driver_state, install_driver, system_platform, uninstall_driver};
#[cfg(not(windows))]
pub use other::{driver_installed, driver_state, install_driver, system_platform, uninstall_driver};

#[cfg(not(windows))]
mod other {
    use super::*;

    pub fn driver_state() -> DriverState {
        DriverState::Missing
    }

    pub fn driver_installed() -> bool {
        false
    }

    pub fn install_driver() -> Result<(), String> {
        Err(UNSUPPORTED.to_owned())
    }

    pub fn uninstall_driver() -> Result<(), String> {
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
        fn clock(&self) -> Clock {
            let start = self.0;
            Arc::new(move || start.elapsed().as_millis() as u64 + 1)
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
    use std::sync::{Mutex, OnceLock};
    use windows::core::{s, w, Interface, HRESULT, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HMODULE, WAIT_OBJECT_0};
    use windows::Win32::Media::MediaFoundation::{
        IMFVirtualCamera, MFShutdown, MFStartup, MFVirtualCameraAccess, MFVirtualCameraAccess_CurrentUser, MFVirtualCameraLifetime,
        MFVirtualCameraLifetime_Session, MFVirtualCameraType, MFVirtualCameraType_SoftwareCameraSource, MFSTARTUP_FULL, MF_VERSION,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    use windows::Win32::System::Memory::{MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    };
    use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetTickCount64};
    use windows::Win32::System::Threading::{CreateMutexW, GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{
        FOLDERID_ProgramFiles, SHGetKnownFolderPath, ShellExecuteExW, KF_FLAG_DEFAULT, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// `%ProgramFiles%` of the 64-bit system, from the shell (not from an environment variable).
    fn program_files() -> Option<PathBuf> {
        // SAFETY: the returned string is copied and freed with `CoTaskMemFree` exactly once.
        unsafe {
            let p = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None).ok()?;
            let text = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const c_void));
            text.map(PathBuf::from)
        }
    }

    /// `%SystemRoot%\System32`, from the API.
    fn system32() -> Option<String> {
        let mut buf = [0u16; 260];
        // SAFETY: the buffer is valid for its length.
        let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
        (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n]))
    }

    /// Where the registered copy of the shipped DLL has to live (None when the shell cannot tell
    /// or the shipped DLL cannot be read).
    pub fn installed_dll_path() -> Option<PathBuf> {
        Some(installed_versioned_path_with_hash(&program_files()?, &shipped_hash(false)?))
    }

    /// Content hash of the shipped DLL. The file is read only when its size or modification time
    /// changed (the state is asked for every couple of seconds); `fresh` always reads it.
    fn shipped_hash(fresh: bool) -> Option<String> {
        static CACHE: Mutex<Option<(u64, std::time::SystemTime, String)>> = Mutex::new(None);
        let path = driver_dll_path()?;
        let meta = std::fs::metadata(&path).ok()?;
        let key = (meta.len(), meta.modified().ok()?);
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if !fresh {
            if let Some((len, time, hash)) = cache.as_ref() {
                if (*len, *time) == key {
                    return Some(hash.clone());
                }
            }
        }
        let hash = short_hash(&std::fs::read(&path).ok()?);
        *cache = Some((key.0, key.1, hash.clone()));
        Some(hash)
    }

    /// Default value of `HKLM\Software\Classes\CLSID\{..}\InProcServer32`.
    fn registered_path() -> Option<String> {
        let sub = wide(&format!("Software\\Classes\\CLSID\\{SOURCE_CLSID}\\InProcServer32"));
        let mut key = HKEY::default();
        // SAFETY: NUL terminated names, buffers sized from the first query, the key is closed again.
        unsafe {
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(sub.as_ptr()), None, KEY_READ | KEY_WOW64_64KEY, &mut key).is_err() {
                return None;
            }
            let mut ty = REG_VALUE_TYPE(0);
            let mut size = 0u32;
            let first = RegQueryValueExW(key, PCWSTR::null(), None, Some(&mut ty), None, Some(&mut size));
            let result = if first.is_ok() && size > 0 && size < 65_536 {
                let mut buf = vec![0u16; size as usize / 2 + 2];
                let mut size2 = (buf.len() * 2) as u32;
                let second = RegQueryValueExW(key, PCWSTR::null(), None, Some(&mut ty), Some(buf.as_mut_ptr() as *mut u8), Some(&mut size2));
                (second.is_ok() && (ty == REG_SZ || ty == REG_EXPAND_SZ)).then(|| {
                    let n = (size2 as usize / 2).min(buf.len());
                    String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').to_owned()
                })
            } else {
                None
            };
            let _ = RegCloseKey(key);
            result.filter(|s| !s.is_empty())
        }
    }

    /// Registered / outdated / missing, from the registry and the files. Installed = the registered
    /// path is the versioned copy of the shipped DLL.
    pub fn driver_state() -> DriverState {
        let registered = registered_path();
        let Some(reg) = registered.as_deref() else { return DriverState::Missing };
        let expected = installed_dll_path();
        let expected_text = expected.as_deref().and_then(Path::to_str).unwrap_or("");
        let exists = Path::new(reg.trim_matches('"')).is_file();
        classify_driver(registered.as_deref(), expected_text, exists, None)
    }

    /// A usable driver is registered (an outdated one works until it is updated).
    pub fn driver_installed() -> bool {
        driver_state().usable()
    }

    /// Runs `cmd` elevated (the UAC prompt: the user confirms, nothing is silent) and waits for
    /// its exit code. Blocking: call it from a worker thread.
    fn run_elevated(cmd: &Elevated, installing: bool) -> Result<(), String> {
        let (file, params) = (wide(&cmd.program), wide(&cmd.params));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        // SAFETY: `info` and the strings it points to live across the calls; the process handle is closed once.
        unsafe {
            ShellExecuteExW(&mut info).map_err(|e| {
                if e.code() == HRESULT(0x800704C7u32 as i32) {
                    "The administrator confirmation was cancelled".to_owned()
                } else {
                    format!("The administrator step could not start: {e}")
                }
            })?;
            let process = info.hProcess;
            if process.is_invalid() {
                return Err("The administrator step could not be followed".to_owned());
            }
            let waited = WaitForSingleObject(process, 120_000);
            let mut code = 1u32;
            let got = waited == WAIT_OBJECT_0 && GetExitCodeProcess(process, &mut code).is_ok();
            let _ = CloseHandle(process);
            if !got {
                return Err("The administrator step did not finish in time".to_owned());
            }
            if code == 0 {
                Ok(())
            } else {
                Err(elevated_failure(code, installing))
            }
        }
    }

    /// Copies the shipped DLL to Program Files under its versioned name and registers that copy, in one elevated step.
    pub fn install_driver() -> Result<(), String> {
        let source = driver_dll_path().filter(|p| p.is_file()).ok_or_else(|| format!("{DRIVER_DLL} not found next to RawGraph"))?;
        let hash = shipped_hash(true).ok_or_else(|| format!("{DRIVER_DLL} cannot be read"))?;
        let installed = installed_versioned_path_with_hash(&program_files().ok_or("The Program Files folder is unknown")?, &hash);
        let sys = system32().ok_or("The Windows system folder is unknown")?;
        // The final file is kept when it is already complete (it may be loaded); other copies are listed here, not by the shell.
        let reuse = std::fs::read(&installed).is_ok_and(|b| short_hash(&b) == hash);
        let old: Vec<String> = installed
            .parent()
            .and_then(|d| std::fs::read_dir(d).ok())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path() != installed && e.file_name().to_str().is_some_and(is_our_dll))
            .filter_map(|e| e.path().to_str().map(str::to_owned))
            .collect();
        let cmd = install_command(&sys, source.to_str().ok_or("The RawGraph folder name is not valid text")?, installed.to_str().ok_or("The Program Files path is not valid text")?, &old, reuse)?;
        run_elevated(&cmd, true)
    }

    /// Unregisters the driver and removes the installed copies, in one elevated step.
    pub fn uninstall_driver() -> Result<(), String> {
        let installed = program_files().map(|p| installed_dll_path_in(&p)).ok_or("The Program Files folder is unknown")?;
        let installed_text = installed.to_str().ok_or("The Program Files path is not valid text")?.to_owned();
        let sys = system32().ok_or("The Windows system folder is unknown")?;
        let cmd = uninstall_command(&sys, &installed_text, SOURCE_CLSID)?;
        run_elevated(&cmd, false)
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

    /// `MFCreateVirtualCamera`, loaded once from the system folder only (the library stays
    /// loaded for the life of the process).
    fn create_fn() -> Result<CreateFn, String> {
        static CREATE: OnceLock<Result<usize, String>> = OnceLock::new();
        let found = CREATE.get_or_init(|| {
            // SAFETY: plain library loading from System32 and a lookup of the documented export.
            unsafe {
                let lib: HMODULE = LoadLibraryExW(w!("mfsensorgroup.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).map_err(|_| NEEDS_11.to_owned())?;
                let proc = GetProcAddress(lib, s!("MFCreateVirtualCamera")).ok_or_else(|| NEEDS_11.to_owned())?;
                Ok(proc as usize)
            }
        });
        match found {
            // SAFETY: the address is the `MFCreateVirtualCamera` export with this documented signature.
            Ok(addr) => Ok(unsafe { std::mem::transmute::<usize, CreateFn>(*addr) }),
            Err(e) => Err(e.clone()),
        }
    }

    /// COM + Media Foundation for the publisher thread, balanced when the thread ends.
    struct MfRuntime {
        com: bool,
    }

    impl MfRuntime {
        fn start() -> Result<Self, String> {
            // SAFETY: balanced by `Drop`; S_OK and S_FALSE both need a CoUninitialize.
            unsafe {
                let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                    if com {
                        CoUninitialize();
                    }
                    return Err(format!("Media Foundation could not start: {e}"));
                }
                Ok(MfRuntime { com })
            }
        }
    }

    impl Drop for MfRuntime {
        fn drop(&mut self) {
            // SAFETY: pairs with the calls in `start`.
            unsafe {
                let _ = MFShutdown();
                if self.com {
                    CoUninitialize();
                }
            }
        }
    }

    fn create_camera() -> Result<IMFVirtualCamera, String> {
        let create = create_fn()?;
        let name = wide(rawgraph_vcam_proto::FRIENDLY_NAME);
        let clsid = wide(SOURCE_CLSID);
        let mut raw: *mut c_void = std::ptr::null_mut();
        // SAFETY: documented export called with valid, NUL terminated strings and an out pointer.
        unsafe {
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

    /// A named mutex that exists once per session: only one process publishes the camera.
    struct ProducerLock(HANDLE);
    // A mutex handle is only closed on drop.
    unsafe impl Send for ProducerLock {}
    impl ProducerLock {
        fn acquire(name: &str) -> Result<Self, String> {
            let wname = wide(name);
            // SAFETY: NUL terminated name; the last error is read right after the call.
            unsafe {
                let handle = CreateMutexW(None, false, PCWSTR(wname.as_ptr())).map_err(|e| format!("Could not create the camera lock: {e}"))?;
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(handle);
                    return Err(ALREADY_PUBLISHING.to_owned());
                }
                Ok(ProducerLock(handle))
            }
        }
    }
    impl Drop for ProducerLock {
        fn drop(&mut self) {
            // SAFETY: the handle came from `CreateMutexW` and is closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    struct View {
        handle: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
    }
    // The view is plain shared memory; the handle is only closed on drop.
    unsafe impl Send for View {}
    unsafe impl Sync for View {}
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

    /// Field order is the drop order: camera first, then the lock, Media Foundation last.
    struct Windows {
        camera: Option<IMFVirtualCamera>,
        lock: Option<ProducerLock>,
        mf: Option<MfRuntime>,
    }

    // The camera object is created and used on the publisher thread only.
    unsafe impl Send for Windows {}

    impl Platform for Windows {
        fn driver_installed(&self) -> bool {
            driver_installed()
        }
        fn start_camera(&mut self) -> Result<(), String> {
            let lock = ProducerLock::acquire(PRODUCER_MUTEX)?;
            if self.mf.is_none() {
                self.mf = Some(MfRuntime::start()?);
            }
            let cam = create_camera()?;
            // SAFETY: valid interface; no callback.
            unsafe { cam.Start(None) }.map_err(|e| format!("Could not start the virtual camera: {e}"))?;
            self.camera = Some(cam);
            self.lock = Some(lock);
            Ok(())
        }
        fn stop_camera(&mut self) {
            if let Some(cam) = self.camera.take() {
                // SAFETY: valid interface; Remove deletes the session camera, then Shutdown releases it.
                unsafe {
                    let _ = cam.Remove();
                    let _ = cam.Shutdown();
                }
            }
            self.lock = None;
        }
        fn open_link(&mut self) -> Option<Link> {
            open_mapping(MAPPING_NAME)
        }
        fn now_ms(&self) -> u64 {
            tick_ms()
        }
        fn clock(&self) -> Clock {
            Arc::new(tick_ms)
        }
    }

    pub fn system_platform() -> Box<dyn Platform> {
        Box::new(Windows { camera: None, lock: None, mf: None })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};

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
            let _ = driver_state();
            let _ = driver_installed();
        }

        #[test]
        fn only_one_process_holds_the_producer_lock() {
            let name = format!("Local\\RawGraphVcamLockTest{}", std::process::id());
            let first = ProducerLock::acquire(&name).expect("first holder");
            assert_eq!(ProducerLock::acquire(&name).err().as_deref(), Some(ALREADY_PUBLISHING), "second holder is refused");
            drop(first);
            assert!(ProducerLock::acquire(&name).is_ok(), "free again after release");
        }

        #[test]
        fn the_system_folders_are_found_and_the_copy_goes_below_program_files() {
            let sys = system32().expect("system folder");
            assert!(Path::new(&sys).join("cmd.exe").is_file() && Path::new(&sys).join("regsvr32.exe").is_file());
            let installed = installed_versioned_path_in(&program_files().expect("program files"), b"dll bytes");
            assert!(installed.parent().unwrap().ends_with(Path::new("RawGraph").join("VirtualCamera")));
            assert!(installed.file_name().unwrap().to_str().unwrap().starts_with("rawgraph_vcam_source-"));
            // The command built from the real folders is well formed.
            let cmd = install_command(&sys, "C:\\Users\\a b\\RawGraph\\x.dll", installed.to_str().unwrap(), &[], false).unwrap();
            assert!(cmd.program.ends_with("\\cmd.exe") && cmd.params.contains("regsvr32.exe\" /s"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYS: &str = "C:\\Windows\\System32";
    const SRC: &str = "C:\\Users\\Ann Lee\\Apps\\RawGraph\\rawgraph_vcam_source.dll";
    const DST: &str = "C:\\Program Files\\RawGraph\\VirtualCamera\\rawgraph_vcam_source-1.2.3-0a1b2c3d.dll";
    const OLD: &str = "C:\\Program Files\\RawGraph\\VirtualCamera\\rawgraph_vcam_source.dll";

    #[test]
    fn the_driver_dll_ships_next_to_the_exe_and_installs_below_program_files() {
        let p = driver_dll_path_in(Path::new("app"));
        assert_eq!(p.file_name().and_then(|n| n.to_str()), Some("rawgraph_vcam_source.dll"));
        assert_eq!(p.parent(), Some(Path::new("app")));
        let i = installed_dll_path_in(Path::new("pf"));
        assert!(i.starts_with("pf") && i.ends_with(Path::new("RawGraph").join("VirtualCamera").join(DRIVER_DLL)));
    }

    #[test]
    fn the_install_step_is_one_cmd_line_with_full_quoted_paths() {
        let older = "C:\\Program Files\\RawGraph\\VirtualCamera\\rawgraph_vcam_source-0.1.0-aaaaaaaa.dll";
        let c = install_command(SYS, SRC, DST, &[OLD.to_owned(), older.to_owned()], false).unwrap();
        assert_eq!(c.program, "C:\\Windows\\System32\\cmd.exe");
        let new = "\"C:\\Program Files\\RawGraph\\VirtualCamera\\rawgraph_vcam_source-1.2.3-0a1b2c3d.dll\"";
        let tmp = "\"C:\\Program Files\\RawGraph\\VirtualCamera\\rawgraph_vcam_source-1.2.3-0a1b2c3d.dll.tmp\"";
        let expected = format!(
            "/d /v:off /e:on /s /c \"md \"C:\\Program Files\\RawGraph\\VirtualCamera\" 2>nul & del /f /q {tmp} 2>nul & copy /y \
             \"C:\\Users\\Ann Lee\\Apps\\RawGraph\\rawgraph_vcam_source.dll\" {tmp} >nul && move /y {tmp} {new} >nul && \
             \"C:\\Windows\\System32\\regsvr32.exe\" /s {new} && (del /f /q \"{OLD}\" 2>nul & del /f /q \"{older}\" 2>nul & exit /b 0) \
             || (del /f /q {new} 2>nul & del /f /q {tmp} 2>nul & exit /b 1)\""
        );
        assert_eq!(c.params, expected);
        // No `%` anywhere: no environment variable can be expanded into the elevated line.
        assert!(!c.params.contains('%'));
        // A complete copy that may be loaded is kept, not copied again.
        let again = install_command(SYS, SRC, DST, &[], true).unwrap();
        assert!(again.params.contains(" & ver >nul && ") && !again.params.contains("copy /y") && !again.params.contains('%'));
        // Every executable is a full path; the registered file is the copy, never the source.
        assert!(!c.params.contains(" regsvr32") && !c.params.contains("/s \"C:\\Users"));
        // A trailing backslash of the system folder does not double up.
        assert_eq!(install_command("C:\\Windows\\System32\\", SRC, DST, &[], false).unwrap().program, c.program);
    }

    #[test]
    fn the_uninstall_step_unregisters_then_removes_the_copy() {
        let c = uninstall_command(SYS, OLD, "{6E0B6B3A-8F3C-4C59-9D7B-52A4C0F3B7E1}").unwrap();
        assert_eq!(c.program, "C:\\Windows\\System32\\cmd.exe");
        assert!(c.params.starts_with(
            "/d /v:off /e:on /s /c \"\"C:\\Windows\\System32\\reg.exe\" delete \"HKLM\\Software\\Classes\\CLSID\\{6E0B6B3A-8F3C-4C59-9D7B-52A4C0F3B7E1}\" /f >nul && ("
        ), "{}", c.params);
        // No DLL is loaded as administrator.
        assert!(!c.params.contains("regsvr32"));
        assert!(c.params.contains("&& (del /f /q \"C:\\Program Files\\RawGraph\\VirtualCamera\\rawgraph_vcam_source*.dll\" 2>nul & del /f /q \"C:\\Program Files\\RawGraph\\VirtualCamera\\rawgraph_vcam_source*.dll.tmp\" 2>nul & rd"));
        assert!(!c.params.contains('%'), "no environment variable can be expanded into the elevated line");
        assert!(c.params.contains("rd \"C:\\Program Files\\RawGraph\\VirtualCamera\" 2>nul & rd \"C:\\Program Files\\RawGraph\" 2>nul & exit /b 0)\""));
    }

    #[test]
    fn paths_that_cannot_be_quoted_are_refused() {
        assert!(install_command(SYS, "C:\\a\"b\\x.dll", DST, &[], false).is_err(), "quote");
        assert!(install_command(SYS, "C:\\%TEMP%\\x.dll", DST, &[], false).is_err(), "variable expansion");
        assert!(install_command(SYS, SRC, "no_folder.dll", &[], false).is_err(), "no folder");
        assert!(install_command(SYS, "C:\\r&d\\x.dll", DST, &[], false).is_ok(), "& is safe inside quotes");
        assert!(install_command(SYS, "", DST, &[], false).is_err());
        assert!(uninstall_command(SYS, OLD, "{100%}").is_err());
        // An old copy whose name cannot be quoted is skipped, not fatal.
        let c = install_command(SYS, SRC, DST, &["C:\\Program Files\\RawGraph\\VirtualCamera\\rawgraph_vcam_source%x%.dll".to_owned()], false).unwrap();
        assert!(!c.params.contains('%'));
    }

    #[test]
    fn the_copy_has_a_versioned_name_that_follows_the_bytes() {
        assert_eq!(versioned_dll_name("1.2.3", "0a1b2c3d"), "rawgraph_vcam_source-1.2.3-0a1b2c3d.dll");
        assert!(is_our_dll("rawgraph_vcam_source.dll") && is_our_dll("RawGraph_Vcam_Source-1.2.3-0a1b2c3d.DLL"));
        assert!(!is_our_dll("rawgraph_vcam_source-1.2.3.dll.tmp") && !is_our_dll("other.dll"));
        let (a, b) = (short_hash(b"first build"), short_hash(b"second build"));
        assert_eq!(a.len(), 8);
        assert_ne!(a, b);
        assert_eq!(a, short_hash(b"first build"));
        let p = installed_versioned_path_in(Path::new("pf"), b"first build");
        assert_eq!(p.file_name().and_then(|n| n.to_str()), Some(versioned_dll_name(env!("CARGO_PKG_VERSION"), &a).as_str()));
        assert!(p.parent().unwrap().ends_with(Path::new("RawGraph").join("VirtualCamera")));
        // The unversioned registration of older builds is outdated, the exact copy is installed.
        let new = p.to_str().unwrap();
        assert_eq!(classify_driver(Some(new), new, true, None), DriverState::Installed);
        assert_eq!(classify_driver(Some(OLD), new, true, None), DriverState::Outdated);
    }

    #[test]
    fn the_registration_is_classified() {
        let shipped = DST;
        assert_eq!(classify_driver(None, DST, false, None), DriverState::Missing);
        // Registered at the expected place (case, slashes and quotes do not matter) and the file exists.
        assert_eq!(classify_driver(Some(shipped), DST, true, Some(true)), DriverState::Installed);
        assert_eq!(classify_driver(Some("\"c:/program files/rawgraph/virtualcamera/RAWGRAPH_VCAM_SOURCE-1.2.3-0A1B2C3D.DLL\""), DST, true, None), DriverState::Installed);
        // Registered, but the file is gone: broken, install again.
        assert_eq!(classify_driver(Some(shipped), DST, false, None), DriverState::Missing);
        // Registered in the old place (next to the exe) or an older build of the copy: update.
        assert_eq!(classify_driver(Some(SRC), DST, true, None), DriverState::Outdated);
        assert_eq!(classify_driver(Some(shipped), DST, true, Some(false)), DriverState::Outdated);
        assert!(DriverState::Outdated.usable() && DriverState::Installed.usable() && !DriverState::Missing.usable());
    }

    #[test]
    fn the_buttons_follow_the_driver_state() {
        assert_eq!(driver_offers(DriverState::Missing, true), (Some("Install camera driver"), false));
        assert_eq!(driver_offers(DriverState::Outdated, true), (Some("Update camera driver"), true));
        assert_eq!(driver_offers(DriverState::Installed, true), (None, true));
        assert_eq!(driver_offers(DriverState::Missing, false), (None, false));
    }

    #[test]
    fn a_failed_step_says_what_failed() {
        assert!(elevated_failure(1, true).contains("could not be installed (code 1)"));
        assert!(elevated_failure(5, false).contains("could not be removed (code 5)"));
    }

    #[test]
    fn the_windows_11_message_names_the_missing_function() {
        assert!(NEEDS_11.contains("MFCreateVirtualCamera") && NEEDS_11.contains("22000"));
        assert!(!NEEDS_11.contains("mfsensorgroup"));
    }
}
