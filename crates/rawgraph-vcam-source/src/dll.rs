//! DLL exports: COM class factory entry points and self-registration.
//!
//! `DllRegisterServer` / `DllUnregisterServer` write/delete
//! `HKLM\Software\Classes\CLSID\{SOURCE_CLSID}` (`InProcServer32` default = this DLL's path,
//! `ThreadingModel` = `Both`). They run only when someone calls `regsvr32` (as administrator).
//! Every export catches panics and answers with an HRESULT.

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::Ordering;

use rawgraph_vcam_proto::SOURCE_CLSID;
use windows::core::{ComObject, Error, Interface, Result, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, E_FAIL, E_POINTER, ERROR_FILE_NOT_FOUND, HMODULE, MAX_PATH, S_FALSE, S_OK,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

use crate::activate::Factory;
use crate::util::LIVE;

/// CLSID of the media source, equal to `rawgraph_vcam_proto::SOURCE_CLSID` (checked by a test).
pub(crate) const CLSID_SOURCE: GUID = GUID::from_u128(0x6E0B6B3A_8F3C_4C59_9D7B_52A4C0F3B7E1);

/// `Software\Classes\CLSID` below `HKLM` (or a scratch root in tests).
const CLSID_PREFIX: &str = "Software\\Classes\\CLSID";
const DESCRIPTION: &str = "RawGraph Virtual Camera Media Source";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn ffi(f: impl FnOnce() -> HRESULT) -> HRESULT {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(E_FAIL)
}

/// # Safety
/// Called by COM with valid (or null) pointers.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    ffi(|| {
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        *ppv = std::ptr::null_mut();
        if *rclsid != CLSID_SOURCE {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: windows::Win32::System::Com::IClassFactory = ComObject::new(Factory::new()).to_interface();
        factory.query(riid, ppv)
    })
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    ffi(|| if LIVE.load(Ordering::SeqCst) <= 0 { S_OK } else { S_FALSE })
}

#[no_mangle]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    ffi(|| match module_path().and_then(|p| register_in(HKEY_LOCAL_MACHINE, CLSID_PREFIX, &p)) {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    })
}

#[no_mangle]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    ffi(|| match unregister_in(HKEY_LOCAL_MACHINE, CLSID_PREFIX) {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    })
}

/// Full path of the module that contains this code (the DLL; the test exe in unit tests).
pub(crate) fn module_path() -> Result<String> {
    let mut hmod = HMODULE::default();
    // SAFETY: the address of a function in this module identifies it; no refcount change.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(module_path as *const u16),
            &mut hmod,
        )?;
        let mut buf = vec![0u16; MAX_PATH as usize * 4];
        let n = GetModuleFileNameW(Some(hmod), &mut buf) as usize;
        if n == 0 || n >= buf.len() {
            return Err(Error::from_thread());
        }
        Ok(String::from_utf16_lossy(&buf[..n]))
    }
}

fn clsid_key(prefix: &str) -> String {
    format!("{prefix}\\{SOURCE_CLSID}")
}

fn set_string(key: HKEY, name: Option<&str>, value: &str) -> Result<()> {
    let w = wide(value);
    let bytes: Vec<u8> = w.iter().flat_map(|c| c.to_le_bytes()).collect();
    let wname = name.map(wide);
    let pname = wname.as_ref().map(|n| PCWSTR(n.as_ptr())).unwrap_or(PCWSTR::null());
    // SAFETY: valid key and buffers.
    unsafe { RegSetValueExW(key, pname, None, REG_SZ, Some(&bytes)).ok() }
}

fn create_key(root: HKEY, path: &str) -> Result<HKEY> {
    let w = wide(path);
    let mut k = HKEY::default();
    // SAFETY: valid NUL-terminated path, out handle.
    unsafe { RegCreateKeyExW(root, PCWSTR(w.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut k, None).ok()? };
    Ok(k)
}

/// Write the COM registration below `root\prefix`.
pub(crate) fn register_in(root: HKEY, prefix: &str, dll_path: &str) -> Result<()> {
    let base = clsid_key(prefix);
    let k = create_key(root, &base)?;
    let r = set_string(k, None, DESCRIPTION);
    // SAFETY: handle from create_key.
    unsafe {
        let _ = RegCloseKey(k);
    }
    r?;
    let k = create_key(root, &format!("{base}\\InProcServer32"))?;
    let r = set_string(k, None, dll_path).and_then(|_| set_string(k, Some("ThreadingModel"), "Both"));
    // SAFETY: handle from create_key.
    unsafe {
        let _ = RegCloseKey(k);
    }
    r
}

/// Remove the registration; a missing key is not an error.
pub(crate) fn unregister_in(root: HKEY, prefix: &str) -> Result<()> {
    let w = wide(&clsid_key(prefix));
    // SAFETY: valid NUL-terminated path.
    let e = unsafe { RegDeleteTreeW(root, PCWSTR(w.as_ptr())) };
    if e == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        e.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE};

    fn read(root: HKEY, path: &str, name: Option<&str>) -> Option<String> {
        let wp = wide(path);
        let wn = name.map(wide);
        let mut k = HKEY::default();
        unsafe {
            if RegOpenKeyExW(root, PCWSTR(wp.as_ptr()), None, KEY_READ, &mut k).is_err() {
                return None;
            }
            let mut buf = vec![0u8; 1024];
            let mut len = buf.len() as u32;
            let mut ty = REG_VALUE_TYPE::default();
            let r = RegQueryValueExW(k, wn.as_ref().map(|n| PCWSTR(n.as_ptr())).unwrap_or(PCWSTR::null()), None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut len));
            let _ = RegCloseKey(k);
            if r.is_err() || ty != REG_SZ {
                return None;
            }
            let u: Vec<u16> = buf[..len as usize].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            Some(String::from_utf16_lossy(&u).trim_end_matches('\0').to_string())
        }
    }

    #[test]
    fn clsid_constant_matches_the_protocol_string() {
        let s = format!("{{{:?}}}", CLSID_SOURCE).to_uppercase();
        assert_eq!(s, SOURCE_CLSID.to_uppercase());
    }

    #[test]
    fn module_path_names_this_binary() {
        let p = module_path().unwrap();
        assert!(p.to_lowercase().ends_with(".exe") || p.to_lowercase().ends_with(".dll"), "{p}");
        assert!(std::path::Path::new(&p).exists());
    }

    /// Registration code against a scratch key in HKCU (NOT the real CLSID location, nothing is
    /// registered with COM): proves paths, values and clean removal.
    #[test]
    fn register_and_unregister_write_the_expected_values() {
        let prefix = format!("Software\\RawGraphVcamSourceTest-{}\\CLSID", std::process::id());
        register_in(HKEY_CURRENT_USER, &prefix, "C:\\x\\rawgraph_vcam_source.dll").unwrap();
        let base = clsid_key(&prefix);
        assert_eq!(read(HKEY_CURRENT_USER, &format!("{base}\\InProcServer32"), None).as_deref(), Some("C:\\x\\rawgraph_vcam_source.dll"));
        assert_eq!(read(HKEY_CURRENT_USER, &format!("{base}\\InProcServer32"), Some("ThreadingModel")).as_deref(), Some("Both"));
        assert_eq!(read(HKEY_CURRENT_USER, &base, None).as_deref(), Some(DESCRIPTION));
        // idempotent
        register_in(HKEY_CURRENT_USER, &prefix, "C:\\y.dll").unwrap();
        assert_eq!(read(HKEY_CURRENT_USER, &format!("{base}\\InProcServer32"), None).as_deref(), Some("C:\\y.dll"));
        unregister_in(HKEY_CURRENT_USER, &prefix).unwrap();
        assert_eq!(read(HKEY_CURRENT_USER, &base, None), None);
        unregister_in(HKEY_CURRENT_USER, &prefix).unwrap(); // already gone: fine
        // clean up the scratch parent
        let parent = prefix.trim_end_matches("\\CLSID").to_string();
        let w = wide(&parent);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
        }
    }

    #[test]
    fn class_factory_rejects_other_classes_and_null() {
        unsafe {
            let mut p = std::ptr::null_mut();
            let other = GUID::from_u128(1);
            let iid = windows::Win32::System::Com::IClassFactory::IID;
            assert_eq!(DllGetClassObject(&other, &iid, &mut p), CLASS_E_CLASSNOTAVAILABLE);
            assert!(p.is_null());
            assert_eq!(DllGetClassObject(std::ptr::null(), &iid, &mut p), E_POINTER);
        }
    }
}
