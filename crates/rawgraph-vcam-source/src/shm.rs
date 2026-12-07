//! The named file mapping shared with RawGraph (see `rawgraph_vcam_proto`).
//!
//! The DLL creates the mapping (it runs as a service in session 0, the app in the user's
//! session opens it). Production always uses `Global\RawGraphVirtualCamera1`. Only unit tests
//! may redirect to a private `Local\` name (thread-local test hook below), because creating
//! `Global\` objects needs a privilege an ordinary test process lacks.

use std::ffi::c_void;

use rawgraph_vcam_proto::{Shared, MAPPING_NAME, MAPPING_SIZE};
use windows::core::{Error, Result, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, HANDLE, HLOCAL, INVALID_HANDLE_VALUE};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};

/// SYSTEM, LocalService (Frame Server), NetworkService, Administrators: all; `IU` (the
/// "interactive users" group = EVERY interactively logged-on user of the machine, not only the one
/// running RawGraph) read/write. No AppContainer entry: RawGraph is a desktop app. Protected DACL
/// (no inheritance).
pub(crate) const MAPPING_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;LS)(A;;GA;;;NS)(A;;GA;;;BA)(A;;GRGW;;;IU)";

#[cfg(test)]
thread_local! {
    static TEST_NAME: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Test hook: the current thread's objects use this mapping name instead of the global one.
#[cfg(test)]
pub(crate) fn set_test_mapping_name(name: Option<String>) {
    TEST_NAME.with(|n| *n.borrow_mut() = name);
}

/// Mapping name for objects created now on this thread.
pub(crate) fn mapping_name() -> String {
    #[cfg(test)]
    if let Some(n) = TEST_NAME.with(|n| n.borrow().clone()) {
        return n;
    }
    MAPPING_NAME.to_string()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// An open, mapped view of the shared region. Dropping unmaps and closes it; the object itself
/// lives on while RawGraph still has it open.
pub(crate) struct Mapping {
    handle: HANDLE,
    view: *mut u8,
    shared: Shared,
}

// The view is plain shared memory accessed through atomics (`Shared`); the handle is only
// closed in `Drop`.
unsafe impl Send for Mapping {}

impl Mapping {
    /// Create the mapping (or open it if it exists, e.g. created by the other Frame Server
    /// process or already opened by RawGraph) and make sure the header is initialised.
    pub(crate) fn create_or_open(name: &str) -> Result<Mapping> {
        let wname = wide(name);
        let pname = PCWSTR(wname.as_ptr());
        let wsddl = wide(MAPPING_SDDL);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid NUL-terminated strings; `sd` is freed with LocalFree below.
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(wsddl.as_ptr()), SDDL_REVISION_1, &mut sd, None)? };
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
        // SAFETY: `sa` and the name outlive the call.
        let created = unsafe {
            CreateFileMappingW(INVALID_HANDLE_VALUE, Some(&sa as *const _), PAGE_READWRITE, 0, MAPPING_SIZE as u32, pname)
        };
        let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        // SAFETY: allocated by the conversion function above.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
        let handle = match created {
            Ok(h) => h,
            // An existing object we may not create over: just open it.
            Err(_) => unsafe { OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, pname)? },
        };
        let _ = already;
        // SAFETY: handle is a valid section handle of at least MAPPING_SIZE bytes.
        let view = unsafe { MapViewOfFile(handle, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, MAPPING_SIZE) };
        if view.Value.is_null() {
            let err = Error::from_thread();
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(err);
        }
        let base = view.Value as *mut u8;
        // SAFETY: the view is MAPPING_SIZE bytes, page aligned, and stays mapped until `Drop`.
        let shared = unsafe { Shared::from_raw(base) };
        if !shared.is_valid() {
            shared.init();
        }
        Ok(Mapping { handle, view: base, shared })
    }

    pub(crate) fn shared(&self) -> &Shared {
        &self.shared
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: view/handle were obtained in `create_or_open` and are released exactly once.
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view as *mut c_void });
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawgraph_vcam_proto::Format;

    pub(crate) fn unique_name(tag: &str) -> String {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        format!("Local\\RawGraphVcamTest-{}-{}-{}", std::process::id(), tag, N.fetch_add(1, Ordering::SeqCst))
    }

    #[test]
    fn sddl_is_accepted_and_two_opens_share_memory() {
        let name = unique_name("shm");
        let a = Mapping::create_or_open(&name).unwrap();
        assert!(a.shared().is_valid());
        a.shared().set_request(Some((1280, 720, 30, Format::Nv12)));
        let b = Mapping::create_or_open(&name).unwrap();
        // The second opener must not re-initialise the header or lose the request.
        assert_eq!(b.shared().request().unwrap().width, 1280);
        b.shared().producer_heartbeat(5);
        assert_eq!(a.shared().producer_heartbeat_ms(), 5);
        drop(a);
        assert_eq!(b.shared().request().unwrap().height, 720);
    }

    #[test]
    fn mapping_name_defaults_to_the_global_one_and_honours_the_hook() {
        assert_eq!(mapping_name(), MAPPING_NAME);
        set_test_mapping_name(Some("Local\\X".into()));
        assert_eq!(mapping_name(), "Local\\X");
        set_test_mapping_name(None);
        assert_eq!(mapping_name(), MAPPING_NAME);
    }
}
