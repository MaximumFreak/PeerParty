//! Windows persistent shell bridge and monitor bounds helpers.

use crate::compositor::MonitorBounds;
use crate::session_launch::initial_session_monitors;

pub use peerparty_display::desktop::dpi_aware as desktop_dpi_aware;
pub use peerparty_rt::shell_state::{
    clear_persistent_shell, has_pending_split_switch, is_unified_shell_mode, persistent_shell_hwnd,
    register_persistent_shell, set_unified_shell_mode,
};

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
