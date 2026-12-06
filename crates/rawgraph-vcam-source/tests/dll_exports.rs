//! Loads the built `rawgraph_vcam_source.dll` (as a plain library, NOT registered with COM) and
//! checks the four COM exports and the factory -> activate -> source path through them.
//! `cargo test` does not build the cdylib; run `cargo build -p rawgraph-vcam-source` first. If the
//! DLL is not there the test reports that and passes (so a plain `cargo test` stays green).
#![cfg(windows)]

use windows::core::{w, Interface, GUID, HRESULT};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, S_OK};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, IClassFactory, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type GetClassObject = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut core::ffi::c_void) -> HRESULT;
type Simple = unsafe extern "system" fn() -> HRESULT;

#[test]
fn built_dll_exports_work_when_loaded_directly() {
    let exe = std::env::current_exe().unwrap();
    let Some(dll) = exe.ancestors().map(|a| a.join("rawgraph_vcam_source.dll")).find(|p| p.exists()) else {
        eprintln!("SKIPPED: rawgraph_vcam_source.dll not built (cargo build -p rawgraph-vcam-source)");
        return;
    };
    let wpath: Vec<u16> = dll.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).unwrap();
        let h = LoadLibraryW(windows::core::PCWSTR(wpath.as_ptr())).expect("load dll");
        let get: GetClassObject = std::mem::transmute(GetProcAddress(h, windows::core::s!("DllGetClassObject")).expect("DllGetClassObject"));
        let can: Simple = std::mem::transmute(GetProcAddress(h, windows::core::s!("DllCanUnloadNow")).expect("DllCanUnloadNow"));
        assert!(GetProcAddress(h, windows::core::s!("DllRegisterServer")).is_some());
        assert!(GetProcAddress(h, windows::core::s!("DllUnregisterServer")).is_some());
        let _ = w!("");

        let mut p = std::ptr::null_mut();
        assert_eq!(get(&GUID::from_u128(42), &IClassFactory::IID, &mut p), CLASS_E_CLASSNOTAVAILABLE);
        // CLSID from rawgraph-vcam-proto: {6E0B6B3A-8F3C-4C59-9D7B-52A4C0F3B7E1}
        let clsid = GUID::from_u128(0x6E0B6B3A_8F3C_4C59_9D7B_52A4C0F3B7E1);
        assert_eq!(get(&clsid, &IClassFactory::IID, &mut p), S_OK);
        let factory = IClassFactory::from_raw(p);
        let act: IMFActivate = factory.CreateInstance(None).unwrap();
        let src: IMFMediaSourceEx = act.ActivateObject().unwrap();
        let pd = src.CreatePresentationDescriptor().unwrap();
        assert_eq!(pd.GetStreamDescriptorCount().unwrap(), 1);
        src.Shutdown().unwrap();
        drop((src, act, factory, pd));
        assert_eq!(can(), S_OK, "all objects released -> the DLL may unload");
    }
}
