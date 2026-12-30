//! Windows persistent shell bridge and monitor bounds helpers.

use peerparty_display::desktop;

use crate::compositor::MonitorBounds;
use crate::session_launch::initial_session_monitors;

/// Marks whether `SessionHost` is running inside the unified GPU shell process.
pub fn set_unified_shell_mode(on: bool) {
    peerparty_rt::shell_state::set_unified_shell_mode(on);
}

/// Returns whether `SessionHost` is running inside the unified GPU shell process.
pub fn is_unified_shell_mode() -> bool {
    peerparty_rt::shell_state::is_unified_shell_mode()
}

/// Registers the main thread's persistent shell `HWND` so `CompositorWindow` adopts it
/// for monitor 0 (morphing it in-place to borderless fullscreen and reusing its live
/// `Gpu`) instead of creating a second window. Resets `CLOSE_ASKED` up front so an early
/// Cancel Launch is preserved rather than wiped when `run_session()` starts.
pub fn register_persistent_shell(hwnd: usize) {
    peerparty_rt::shell_state::register_persistent_shell(hwnd);
}

/// Unregisters the persistent shell `HWND` before `shell_win` exits.
pub fn clear_persistent_shell() {
    peerparty_rt::shell_state::clear_persistent_shell();
}

/// Returns the registered persistent shell `HWND` (or `0` for headless / CLI sessions).
pub fn persistent_shell_hwnd() -> usize {
    peerparty_rt::shell_state::persistent_shell_hwnd()
}

/// True when a split-to-split game switch is queued, so dropping the current session's
/// `HostWindow` keeps the persistent window in borderless fullscreen with zero desktop flash.
pub fn has_pending_split_switch() -> bool {
    peerparty_rt::shell_state::has_pending_split_switch()
}

/// Enables per-monitor DPI awareness for the current process.
pub fn desktop_dpi_aware() {
    desktop::dpi_aware();
}

/// Returns the bounds of the primary display monitor.
pub fn primary_monitor_bounds() -> MonitorBounds {
    MonitorBounds::primary()
}

/// Enables DPI awareness and measures the primary monitor a split-screen session opens on
/// (`--monitor`'s number, else the main one) before the copies start.
pub fn initial_session_bounds(monitor: Option<u32>) -> MonitorBounds {
    initial_session_monitors(monitor)
        .into_iter()
        .next()
        .unwrap_or(MonitorBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            dpi: 96,
        })
}
