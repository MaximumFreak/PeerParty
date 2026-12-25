//! DWM cloaking (`DWMWA_CLOAK`) for the in-process game pane HWND while the Windows GPU
//! compositor is actively presenting this copy's shared textures.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::HWND;

use super::link::compositor_live;
use super::state::wide;
use crate::log;

/// Lock-free DWM-cloaking state for the in-process game pane window.
pub(super) struct CloakState {
    /// HWND currently DWM-cloaked by PeerParty in this process (`0`: none).
    cloaked_hwnd: AtomicUsize,
    logged: AtomicBool,
}

impl CloakState {
    const fn new() -> Self {
        Self {
            cloaked_hwnd: AtomicUsize::new(0),
            logged: AtomicBool::new(false),
        }
    }

    pub(super) fn sync(&self, hwnd: usize) {
        let want = should_cloak_pane(
            crate::sys::wine::is_wine(),
            crate::window::in_pane(),
            compositor_live(),
            hwnd,
        );
        let target = if want { hwnd } else { 0 };
        let cur = self.cloaked_hwnd.load(Ordering::Acquire);
        if cur == target {
            return;
        }
        if cur != 0 && cur != target {
            let _ = apply_dwm_cloak(cur, false);
            self.cloaked_hwnd.store(0, Ordering::Release);
        }
        if target != 0 && apply_dwm_cloak(target, true) {
            self.cloaked_hwnd.store(target, Ordering::Release);
            if !self.logged.swap(true, Ordering::Relaxed) {
                log!(
                    "video: DWM-cloaked game pane window 0x{target:x} while compositor presents shared textures"
                );
            }
        }
    }

    pub(super) fn clear(&self, hwnd: usize) {
        if hwnd != 0 {
            let _ =
                self.cloaked_hwnd
                    .compare_exchange(hwnd, 0, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    #[cfg(test)]
    pub(super) fn reset(&self) {
        let cur = self.cloaked_hwnd.swap(0, Ordering::AcqRel);
        if cur != 0 {
            let _ = apply_dwm_cloak(cur, false);
        }
        self.logged.store(false, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn cloaked_hwnd(&self) -> usize {
        self.cloaked_hwnd.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn set_for_test(&self, hwnd: usize, logged: bool) {
        self.cloaked_hwnd.store(hwnd, Ordering::Release);
        self.logged.store(logged, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn logged(&self) -> bool {
        self.logged.load(Ordering::Acquire)
    }
}

pub(super) static CLOAK: CloakState = CloakState::new();

/// Pure decision helper: whether the in-process game pane HWND should be DWM-cloaked
/// (`DWMWA_CLOAK`) so Windows DWM excludes the occluded game swap chain from composition
/// and MPO plane contention while the session compositor is presenting its shared textures.
pub(crate) fn should_cloak_pane(under_wine: bool, in_pane: bool, live: bool, hwnd: usize) -> bool {
    !under_wine && in_pane && live && hwnd != 0
}

type DwmSetWindowAttributeFn =
    unsafe extern "system" fn(HWND, u32, *const core::ffi::c_void, u32) -> i32;

fn dwm_set_window_attribute() -> Option<DwmSetWindowAttributeFn> {
    static FN: std::sync::OnceLock<Option<DwmSetWindowAttributeFn>> = std::sync::OnceLock::new();
    *FN.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        let dll = wide("dwmapi.dll");
        // SAFETY: `dll` is a NUL-terminated system library name loaded from System32.
        let m = unsafe {
            LoadLibraryExW(
                dll.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        let p = super::super::com::proc(m, c"DwmSetWindowAttribute")?;
        // SAFETY: `DwmSetWindowAttribute` exported by `dwmapi.dll` matches `DwmSetWindowAttributeFn`.
        Some(unsafe { std::mem::transmute::<usize, DwmSetWindowAttributeFn>(p) })
    })
}

fn apply_dwm_cloak(hwnd: usize, cloak: bool) -> bool {
    const DWMWA_CLOAK: u32 = 13;
    if hwnd == 0 {
        return false;
    }
    let Some(f) = dwm_set_window_attribute() else {
        return false;
    };
    let val: i32 = i32::from(cloak);
    // SAFETY: `val` is a live 4-byte `BOOL` stack local matching `DWMWA_CLOAK`.
    let hr = unsafe { f(hwnd as HWND, DWMWA_CLOAK, (&val as *const i32).cast(), 4) };
    hr >= 0
}

/// Keeps `hwnd` DWM-cloaked while the Windows compositor is actively presenting this
/// copy's shared textures (`FLAG_COMPOSITOR_LIVE`) and immediately uncloaks it whenever
/// the compositor pauses, falls back to a DWM thumbnail, or stops. Steady-state cost is
/// two relaxed/acquire atomic loads with zero Win32 calls.
pub(crate) fn sync_cloak(hwnd: usize) {
    CLOAK.sync(hwnd);
}

/// Clears cached DWM-cloak tracking when `hwnd` is destroyed.
pub(crate) fn clear_cloak(hwnd: usize) {
    CLOAK.clear(hwnd);
}
