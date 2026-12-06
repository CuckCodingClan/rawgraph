//! `IMFActivate` that the class factory hands to the Frame Server (VirtualCameraMediaSourceActivate
//! in the Microsoft sample). Attribute calls are forwarded to an inner attribute store;
//! `ActivateObject` creates the media source.

use std::sync::Mutex;

use windows::core::{implement, ComObject, Error, IUnknown, Interface, Ref, Result, BOOL, GUID, PWSTR};
use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_POINTER, E_UNEXPECTED};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};

use crate::source::MediaSource;
use crate::util::{guard, lock, Live, LIVE};

#[implement(IMFActivate)]
pub(crate) struct Activate {
    attrs: IMFAttributes,
    created: Mutex<Option<IMFMediaSourceEx>>,
    mapping_name: String,
    _live: Live,
}

impl Activate {
    pub(crate) fn new() -> Result<Self> {
        let mut a = None;
        // SAFETY: attribute store creation.
        unsafe { MFCreateAttributes(&mut a, 3)? };
        Ok(Activate { attrs: a.ok_or_else(|| Error::from(E_UNEXPECTED))?, created: Mutex::new(None), mapping_name: crate::shm::mapping_name(), _live: Live::new() })
    }
}

impl IMFActivate_Impl for Activate_Impl {
    fn ActivateObject(&self, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        guard(|| {
            if ppv.is_null() || riid.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: non-null out pointer.
            unsafe { *ppv = std::ptr::null_mut() };
            let obj = ComObject::new(MediaSource::new(self.mapping_name.clone()));
            let ex: IMFMediaSourceEx = obj.to_interface();
            let base: IMFMediaSource = ex.cast()?;
            obj.initialize(&base, Some(&self.attrs))?;
            // SAFETY: valid out pointer and IID.
            unsafe { ex.query(riid, ppv).ok()? };
            *lock(&self.created) = Some(ex);
            Ok(())
        })
    }
    fn ShutdownObject(&self) -> Result<()> {
        // Sample: nothing to do.
        Ok(())
    }
    fn DetachObject(&self) -> Result<()> {
        *lock(&self.created) = None;
        Ok(())
    }
}

// IMFAttributes: forwarded to the inner store ---------------------------------------------

impl IMFAttributes_Impl for Activate_Impl {
    fn GetItem(&self, k: *const GUID, v: *mut PROPVARIANT) -> Result<()> {
        guard(|| unsafe { self.attrs.GetItem(k, Some(v)) })
    }
    fn GetItemType(&self, k: *const GUID) -> Result<MF_ATTRIBUTE_TYPE> {
        guard(|| unsafe { self.attrs.GetItemType(k) })
    }
    fn CompareItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<BOOL> {
        guard(|| unsafe { self.attrs.CompareItem(k, v) })
    }
    fn Compare(&self, theirs: Ref<IMFAttributes>, t: MF_ATTRIBUTES_MATCH_TYPE) -> Result<BOOL> {
        guard(|| unsafe { self.attrs.Compare(theirs.as_ref(), t) })
    }
    fn GetUINT32(&self, k: *const GUID) -> Result<u32> {
        guard(|| unsafe { self.attrs.GetUINT32(k) })
    }
    fn GetUINT64(&self, k: *const GUID) -> Result<u64> {
        guard(|| unsafe { self.attrs.GetUINT64(k) })
    }
    fn GetDouble(&self, k: *const GUID) -> Result<f64> {
        guard(|| unsafe { self.attrs.GetDouble(k) })
    }
    fn GetGUID(&self, k: *const GUID) -> Result<GUID> {
        guard(|| unsafe { self.attrs.GetGUID(k) })
    }
    fn GetStringLength(&self, k: *const GUID) -> Result<u32> {
        guard(|| unsafe { self.attrs.GetStringLength(k) })
    }
    fn GetString(&self, k: *const GUID, buf: PWSTR, cch: u32, len: *mut u32) -> Result<()> {
        guard(|| unsafe {
            if buf.is_null() {
                return Err(Error::from(E_POINTER));
            }
            let slice = std::slice::from_raw_parts_mut(buf.0, cch as usize);
            self.attrs.GetString(k, slice, if len.is_null() { None } else { Some(len) })
        })
    }
    fn GetAllocatedString(&self, k: *const GUID, out: *mut PWSTR, len: *mut u32) -> Result<()> {
        guard(|| unsafe { self.attrs.GetAllocatedString(k, out, len) })
    }
    fn GetBlobSize(&self, k: *const GUID) -> Result<u32> {
        guard(|| unsafe { self.attrs.GetBlobSize(k) })
    }
    fn GetBlob(&self, k: *const GUID, buf: *mut u8, cb: u32, len: *mut u32) -> Result<()> {
        guard(|| unsafe {
            if buf.is_null() {
                return Err(Error::from(E_POINTER));
            }
            let slice = std::slice::from_raw_parts_mut(buf, cb as usize);
            self.attrs.GetBlob(k, slice, if len.is_null() { None } else { Some(len) })
        })
    }
    fn GetAllocatedBlob(&self, k: *const GUID, out: *mut *mut u8, len: *mut u32) -> Result<()> {
        guard(|| unsafe { self.attrs.GetAllocatedBlob(k, out, len) })
    }
    fn GetUnknown(&self, k: *const GUID, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        guard(|| unsafe {
            let u: IUnknown = self.attrs.GetUnknown(k)?;
            u.query(riid, ppv).ok()
        })
    }
    fn SetItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<()> {
        guard(|| unsafe { self.attrs.SetItem(k, v) })
    }
    fn DeleteItem(&self, k: *const GUID) -> Result<()> {
        guard(|| unsafe { self.attrs.DeleteItem(k) })
    }
    fn DeleteAllItems(&self) -> Result<()> {
        guard(|| unsafe { self.attrs.DeleteAllItems() })
    }
    fn SetUINT32(&self, k: *const GUID, v: u32) -> Result<()> {
        guard(|| unsafe { self.attrs.SetUINT32(k, v) })
    }
    fn SetUINT64(&self, k: *const GUID, v: u64) -> Result<()> {
        guard(|| unsafe { self.attrs.SetUINT64(k, v) })
    }
    fn SetDouble(&self, k: *const GUID, v: f64) -> Result<()> {
        guard(|| unsafe { self.attrs.SetDouble(k, v) })
    }
    fn SetGUID(&self, k: *const GUID, v: *const GUID) -> Result<()> {
        guard(|| unsafe { self.attrs.SetGUID(k, v) })
    }
    fn SetString(&self, k: *const GUID, v: &windows::core::PCWSTR) -> Result<()> {
        guard(|| unsafe { self.attrs.SetString(k, *v) })
    }
    fn SetBlob(&self, k: *const GUID, buf: *const u8, cb: u32) -> Result<()> {
        guard(|| unsafe {
            if buf.is_null() {
                return Err(Error::from(E_POINTER));
            }
            self.attrs.SetBlob(k, std::slice::from_raw_parts(buf, cb as usize))
        })
    }
    fn SetUnknown(&self, k: *const GUID, u: Ref<IUnknown>) -> Result<()> {
        guard(|| unsafe { self.attrs.SetUnknown(k, u.as_ref()) })
    }
    fn LockStore(&self) -> Result<()> {
        guard(|| unsafe { self.attrs.LockStore() })
    }
    fn UnlockStore(&self) -> Result<()> {
        guard(|| unsafe { self.attrs.UnlockStore() })
    }
    fn GetCount(&self) -> Result<u32> {
        guard(|| unsafe { self.attrs.GetCount() })
    }
    fn GetItemByIndex(&self, i: u32, k: *mut GUID, v: *mut PROPVARIANT) -> Result<()> {
        guard(|| unsafe { self.attrs.GetItemByIndex(i, k, if v.is_null() { None } else { Some(v) }) })
    }
    fn CopyAllItems(&self, dest: Ref<IMFAttributes>) -> Result<()> {
        guard(|| unsafe { self.attrs.CopyAllItems(dest.as_ref()) })
    }
}

// Class factory ------------------------------------------------------------------------------

#[implement(IClassFactory)]
pub(crate) struct Factory {
    _live: Live,
}

impl Factory {
    pub(crate) fn new() -> Self {
        Factory { _live: Live::new() }
    }
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        guard(|| {
            if ppv.is_null() || riid.is_null() {
                return Err(Error::from(E_POINTER));
            }
            // SAFETY: non-null out pointer.
            unsafe { *ppv = std::ptr::null_mut() };
            if outer.as_ref().is_some() {
                return Err(Error::from(CLASS_E_NOAGGREGATION));
            }
            let act: IMFActivate = ComObject::new(Activate::new()?).to_interface();
            // SAFETY: valid out pointer and IID.
            unsafe { act.query(riid, ppv).ok() }
        })
    }
    fn LockServer(&self, lock: BOOL) -> Result<()> {
        // Server locks count like live objects for DllCanUnloadNow.
        if lock.as_bool() {
            LIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        } else {
            LIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(())
    }
}
