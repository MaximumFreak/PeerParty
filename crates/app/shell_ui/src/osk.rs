//! Shared SteamOS on-screen keyboard eligibility and debounced trigger helpers.

use std::time::{Duration, Instant};

/// Returns `true` when Steam's native on-screen keyboard should be offered for a focused
/// text field given `pad_mode` and `on_steamos`.
pub(crate) fn can_open_osk_for(pad_mode: bool, on_steamos: bool) -> bool {
    #[cfg(unix)]
    let in_gamescope = peerparty_rt::linux_display::in_gamescope();
    #[cfg(not(unix))]
    let in_gamescope = false;
    peerparty_rt::steamos::should_open_steam_keyboard(pad_mode, in_gamescope, on_steamos, true)
}

/// Unified SteamOS on-screen keyboard trigger with 600 ms debounce using an explicit
/// `on_steamos` flag (so callers owning `SteamOsState` stay in sync with `can_open_osk_for`).
/// Returns `true` when OSK mode is active so callers suppress `Key::Enter` unfocus.
pub(crate) fn trigger_osk_for_state(
    osk_last_at: &mut Option<Instant>,
    pad_mode: bool,
    on_steamos: bool,
) -> bool {
    #[cfg(unix)]
    let in_gamescope = peerparty_rt::linux_display::in_gamescope();
    #[cfg(not(unix))]
    let in_gamescope = false;
    if !peerparty_rt::steamos::should_open_steam_keyboard(pad_mode, in_gamescope, on_steamos, true)
    {
        return false;
    }
    let now = Instant::now();
    if osk_last_at.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(600)) {
        *osk_last_at = Some(now);
        peerparty_rt::steamos::open_steam_keyboard(in_gamescope);
    }
    true
}
