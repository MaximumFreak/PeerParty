//! Ref-counted Win32 auto-reset event handle waking the GPU compositor thread.

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::SetEvent;

/// Ref-counted Win32 auto-reset event handle waking the GPU compositor thread.
/// Closes the handle only once the GPU thread, `Gpu`, and any `DirectRouting` targets drop it.
pub struct WakeHandle(pub HANDLE);
unsafe impl Send for WakeHandle {}
unsafe impl Sync for WakeHandle {}

impl WakeHandle {
    pub fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    pub fn signal(&self) {
        if !self.0.is_null() {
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
            unsafe { CloseHandle(self.0) };
        }
    }
}
