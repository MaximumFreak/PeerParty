//! Ref-counted Win32 auto-reset event handle waking the GPU compositor thread.

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::SetEvent;

/// Ref-counted Win32 auto-reset event handle waking the GPU compositor thread.
/// Closes the handle only once the GPU thread, `Gpu`, and any `DirectRouting` targets drop it.
pub struct WakeHandle(pub HANDLE);
// SAFETY: A Win32 event `HANDLE` is kernel-managed and safe to signal/close from any thread.
unsafe impl Send for WakeHandle {}
// SAFETY: Concurrent calls to `SetEvent` on a valid event `HANDLE` are thread-safe.
unsafe impl Sync for WakeHandle {}

impl WakeHandle {
    pub fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    pub fn signal(&self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is non-null and kept alive until `Drop`.
            unsafe { SetEvent(self.0) };
        }
    }

    pub fn raw(&self) -> usize {
        self.0 as usize
    }
}

impl Drop for WakeHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is non-null and owned by this `WakeHandle`, which is dropping once.
            unsafe { CloseHandle(self.0) };
        }
    }
}
