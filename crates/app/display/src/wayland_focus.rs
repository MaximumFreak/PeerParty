//! Pure Wayland keyboard-focus bitmask and effective-focus policy helpers.
//!
//! Extracted from `wayland` so `x11::focus` can reuse the same decision logic
//! without creating an import cycle between `x11` and `wayland`.

/// Pure update helper for the per-monitor Wayland keyboard focus bitmask.
pub fn wayland_focus_mask_update(mask: u64, monitor: usize, entered: bool) -> u64 {
    let bit = 1u64 << monitor.min(63);
    if entered { mask | bit } else { mask & !bit }
}

/// Pure decision predicate for whether PeerParty remains logically foreground when all
/// native Wayland surfaces report `wl_keyboard::Leave` (`focus_mask == 0`).
pub fn wayland_effective_focus(
    focus_mask: u64,
    xwayland_session_focused: bool,
    couch_fullscreen: bool,
) -> bool {
    focus_mask != 0 || xwayland_session_focused || couch_fullscreen
}
