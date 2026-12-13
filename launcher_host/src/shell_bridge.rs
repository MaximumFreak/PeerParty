//! Win32 persistent-shell window protocol shared between `launcher_host` and `launcher::ui::shell_win`.

use std::sync::OnceLock;
use std::time::Instant;

use peerparty_core::sync::Mutex;
use peerparty_launcher_gfx::gpu::Gpu;
use peerparty_launcher_rt::os::windows::wide;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{HICON, WM_APP};

use crate::compositor::MonitorBounds;
use crate::compositor::win::WindowData;

pub const WM_APP_REPAINT: u32 = WM_APP + 101;
pub const WM_APP_MORPH_TO_SESSION: u32 = WM_APP + 102;
pub const WM_APP_RESTORE_TO_LAUNCHER: u32 = WM_APP + 103;
pub const WM_APP_UPDATE_CURSOR: u32 = WM_APP + 104;

/// Parameters passed synchronously via `SendMessageW(WM_APP_MORPH_TO_SESSION)` from
/// `HostWindow::attach_persistent` on the session thread to `shell_win`'s owning thread.
pub struct MorphParams {
    pub bounds: MonitorBounds,
    pub title: Vec<u16>,
    pub icon_big: HICON,
    pub icon_small: HICON,
    pub wdata: *mut WindowData,
    pub hidden: bool,
    pub out_gpu: Option<Gpu>,
    pub accepted: bool,
}

/// Parameters passed synchronously via `SendMessageW(WM_APP_RESTORE_TO_LAUNCHER)` from
/// `HostWindow::drop` to return the live `Gpu` and restore the persistent window.
pub struct RestoreParams {
    pub gpu: Option<Gpu>,
    pub keep_fullscreen: bool,
    /// When true, `restore_to_launcher` switches back to `MODE_LAUNCHER` and returns `Gpu`
    /// while deferring the style/placement restore until `shell_win::run` has painted the
    /// first Library frame (eliminating black flashes and allowing a smooth ease-out glide).
    pub defer_geometry: bool,
}

static LAUNCH_T0: Mutex<Option<Instant>> = Mutex::new(None);

/// Marks `t+0ms` for split-screen launch transition diagnostics in `peerparty-shell-*.log`.
pub fn mark_launch_start() {
    *LAUNCH_T0.lock() = Some(Instant::now());
}

/// Milliseconds elapsed since the active split-screen launch started (0 if none).
pub fn launch_elapsed_ms() -> u128 {
    LAUNCH_T0.lock().map_or(0, |t| t.elapsed().as_millis())
}

type SetAttrFn = unsafe extern "system" fn(HWND, u32, *const i32, u32) -> i32;

fn dwm_set_window_attribute() -> Option<SetAttrFn> {
    static FN: OnceLock<Option<SetAttrFn>> = OnceLock::new();
    *FN.get_or_init(|| {
        let dll = wide("dwmapi.dll");
        let h = unsafe {
            LoadLibraryExW(
                dll.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if h.is_null() {
            return None;
        }
        unsafe { GetProcAddress(h, c"DwmSetWindowAttribute".as_ptr().cast()) }
            .map(|p| unsafe { std::mem::transmute(p) })
    })
}

/// Enables or disables DWM window transition animations (`DWMWA_TRANSITIONS_FORCEDISABLED`)
/// so restoring desktop chrome does not play a jarring bounce animation.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn set_dwm_transitions_disabled(hwnd: HWND, disabled: bool) {
    if let Some(f) = dwm_set_window_attribute() {
        let val = i32::from(disabled);
        unsafe {
            let _ = f(hwnd, 3, &val, 4);
        }
    }
}

/// Waits for DWM to complete the current composition pass so the newly presented frame is
/// visible before re-enabling DWM transition animations.
pub fn dwm_flush() {
    type FlushFn = unsafe extern "system" fn() -> i32;
    static FN: OnceLock<Option<FlushFn>> = OnceLock::new();
    let f = *FN.get_or_init(|| {
        let dll = wide("dwmapi.dll");
        let h = unsafe {
            LoadLibraryExW(
                dll.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if h.is_null() {
            return None;
        }
        unsafe { GetProcAddress(h, c"DwmFlush".as_ptr().cast()) }
            .map(|p| unsafe { std::mem::transmute(p) })
    });
    if let Some(f) = f {
        unsafe {
            let _ = f();
        }
    }
}

/// Flushes DWM and re-enables DWM transition animations once the first fullscreen
/// `ShellUi` frame has presented after `morph_to_session`.
pub fn finish_session_morph_transition(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    dwm_flush();
    set_dwm_transitions_disabled(hwnd, false);
}
