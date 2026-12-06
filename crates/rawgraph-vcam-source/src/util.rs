//! Small helpers shared by the COM objects: poison-proof locking, panic guards, the live-object
//! counter behind `DllCanUnloadNow`.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard};

use windows::core::{Error, Result};
use windows::Win32::Foundation::E_FAIL;

/// Lock a mutex and ignore poisoning (a panicked holder must not take the Frame Server down).
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Run `f`; a panic becomes `E_FAIL` instead of unwinding across the COM/FFI boundary.
pub(crate) fn guard<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => Err(Error::from(E_FAIL)),
    }
}

/// Objects alive in this DLL plus `LockServer` locks.
pub(crate) static LIVE: AtomicI32 = AtomicI32::new(0);

/// RAII member of every COM object of this DLL.
pub(crate) struct Live;

impl Live {
    pub(crate) fn new() -> Self {
        LIVE.fetch_add(1, Ordering::SeqCst);
        Live
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Monotonic millisecond clock shared with the producer (`GetTickCount64`).
pub(crate) fn tick_ms() -> u64 {
    // SAFETY: plain system call without arguments.
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

/// Debug trace (visible in DebugView); a service must not write files by itself.
pub(crate) fn trace(msg: &str) {
    let w: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: NUL-terminated buffer that outlives the call.
    unsafe { windows::Win32::System::Diagnostics::Debug::OutputDebugStringW(windows::core::PCWSTR(w.as_ptr())) };
}
