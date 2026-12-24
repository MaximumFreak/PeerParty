//! Win32 persistent-shell window protocol shared between `host` and `app::ui::shell_win`.

use std::time::Instant;

use peerparty_core::sync::Mutex;
pub use peerparty_display::win_dwm::{dwm_flush, set_dwm_transitions_disabled};
use peerparty_gfx::gpu::Gpu;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{HICON, WM_APP};

use crate::compositor::MonitorBounds;
use crate::compositor::win::WindowData;

/// Requests a repaint of the persistent shell window.
pub const WM_APP_REPAINT: u32 = WM_APP + 101;
/// Requests morphing the persistent shell window into a borderless fullscreen session window.
pub const WM_APP_MORPH_TO_SESSION: u32 = WM_APP + 102;
/// Requests restoring the persistent shell window back to launcher mode after a session ends.
pub const WM_APP_RESTORE_TO_SHELL: u32 = WM_APP + 103;
/// Requests refreshing the Win32 hardware cursor on the persistent shell window's UI thread.
pub const WM_APP_UPDATE_CURSOR: u32 = WM_APP + 104;

/// Parameters passed synchronously via `SendMessageW(WM_APP_MORPH_TO_SESSION)` from
/// `HostWindow::attach_persistent` on the session thread to `shell_win`'s owning thread.
pub struct MorphParams {
    /// Target monitor bounds for the borderless fullscreen session window.
    pub bounds: MonitorBounds,
    /// NUL-terminated UTF-16 window title for the active game session.
    pub title: Vec<u16>,
    /// Large (32x32) game icon handle transferred to `shell_win`.
    pub icon_big: HICON,
    /// Small (16x16) game icon handle transferred to `shell_win`.
    pub icon_small: HICON,
    /// Raw pointer to the session's `WindowData` borrowed by `shell_win` while active.
    pub wdata: *mut WindowData,
    /// Whether the session window should remain hidden (used by automated tests).
    pub hidden: bool,
    /// Live `Gpu` compositor handed back from `shell_win` to the session window.
    pub out_gpu: Option<Gpu>,
    /// Set to `true` by `shell_win` when it accepts the morph request.
    pub accepted: bool,
}

/// Parameters passed synchronously via `SendMessageW(WM_APP_RESTORE_TO_SHELL)` from
/// `HostWindow::drop` to return the live `Gpu` and restore the persistent window.
pub struct RestoreParams {
    /// Live `Gpu` compositor returned from the session window to `shell_win`.
    pub gpu: Option<Gpu>,
    /// Whether to keep the window in borderless fullscreen (for split-to-split switches).
    pub keep_fullscreen: bool,
    /// When true, `restore_to_shell` switches back to `MODE_LAUNCHER` and returns `Gpu`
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

/// Flushes DWM and re-enables DWM transition animations once the first fullscreen
/// `ShellUi` frame has presented after `morph_to_session`.
pub fn finish_session_morph_transition(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    dwm_flush();
    set_dwm_transitions_disabled(hwnd, false);
}
