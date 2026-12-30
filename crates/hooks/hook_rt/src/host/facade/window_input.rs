//! Window/pane state and input-layer diagnostic facades.

/// Shared window and split-screen pane state facade.
pub mod window {
    use crate::host::traits::WindowStateHost;

    /// Returns whether compositor capture mode is enabled for the game window.
    pub fn compositor_capture() -> bool {
        crate::host::host().is_some_and(WindowStateHost::compositor_capture)
    }

    /// Returns whether window focus is currently spoofed for the game.
    pub fn focus_spoofed() -> bool {
        crate::host::host().is_some_and(WindowStateHost::focus_spoofed)
    }

    /// Returns the current game window handle (`HWND`), or `0` if none is tracked.
    pub fn game_window() -> usize {
        crate::host::host().map_or(0, WindowStateHost::game_window)
    }

    /// Returns whether the game is currently running inside a split-screen pane.
    pub fn in_pane() -> bool {
        crate::host::host().is_some_and(WindowStateHost::in_pane)
    }

    /// Logs the current mouse and cursor state for diagnostics.
    pub fn log_mouse() {
        if let Some(h) = crate::host::host() {
            WindowStateHost::log_mouse(h);
        }
    }

    /// Returns the spoofed display mode `(width, height)` for the calling thread, if active.
    pub fn modes_for_caller() -> Option<(u32, u32)> {
        crate::host::host().and_then(WindowStateHost::modes_for_caller)
    }

    /// Returns the Win32 device name buffer for the given monitor handle (`HMONITOR`).
    pub fn monitor_device_name(mon: isize) -> Option<[u8; 32]> {
        crate::host::host().and_then(|h| WindowStateHost::monitor_device_name(h, mon))
    }

    /// Records a newly observed game window handle (`HWND`).
    pub fn note_game_window(hwnd: usize) {
        if let Some(h) = crate::host::host() {
            WindowStateHost::note_game_window(h, hwnd);
        }
    }

    /// Returns the monitor handle (`HMONITOR`) assigned to this split-screen pane, if any.
    pub fn pane_monitor() -> Option<isize> {
        crate::host::host().and_then(WindowStateHost::pane_monitor)
    }

    /// Returns the spoofed screen resolution `(width, height)` for the calling thread, if active.
    pub fn screen_for_caller() -> Option<(u32, u32)> {
        crate::host::host().and_then(WindowStateHost::screen_for_caller)
    }

    /// Re-synchronizes the game window size with its assigned pane bounds.
    pub fn sync_window_size() {
        if let Some(h) = crate::host::host() {
            WindowStateHost::sync_window_size(h);
        }
    }

    /// Returns the virtualized viewport size `(width, height)` for split-screen mode, if set.
    pub fn virtual_size() -> Option<(u32, u32)> {
        crate::host::host().and_then(WindowStateHost::virtual_size)
    }

    /// Returns whether window-related graphics hooks should be installed.
    pub fn wants_hooks() -> bool {
        crate::host::host().is_some_and(WindowStateHost::wants_hooks)
    }
}

/// Input-layer diagnostic state facade.
pub mod input {
    use crate::host::traits::InputStateHost;

    /// Logs a summary of the current input-hook state.
    pub fn log_summary() {
        if let Some(h) = crate::host::host() {
            InputStateHost::log_summary(h);
        }
    }
}
