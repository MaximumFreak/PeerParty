//! Unix cursor, DPI scaling, launch handoff, system overlay, and input capture helpers.

use peerparty_input::input_hub::{self, InputBlock};

use super::crate_exports;
use crate::SessionHost;
use crate::compositor::{CompositorWindow, MonitorBounds};

/// Current OS mouse pointer coordinates relative to `mon` (physical pixels), if available.
pub(crate) fn current_cursor_rel_to(mon_idx: usize, mon: MonitorBounds) -> Option<(i32, i32)> {
    let (x, y) = crate_exports::unix::input::last_cursor_pos_on(mon_idx)?;
    let right = mon
        .x
        .saturating_add(i32::try_from(mon.width).unwrap_or(i32::MAX));
    let bottom = mon
        .y
        .saturating_add(i32::try_from(mon.height).unwrap_or(i32::MAX));
    (x >= mon.x && x < right && y >= mon.y && y < bottom).then_some((x - mon.x, y - mon.y))
}

pub(crate) fn shell_dpi_scale(
    compositor: Option<&CompositorWindow>,
    mon_idx: usize,
    mon: MonitorBounds,
) -> f32 {
    let env_scale = std::env::var(peerparty_protocol::env::UI_SCALE).ok();
    let couch = peerparty_rt::shell_state::want_couch_fullscreen();
    let live_scale = compositor.and_then(|c| c.monitor_live_scale(mon_idx));
    let per_output =
        live_scale.is_some() || compositor.is_some_and(|c| c.monitor_has_per_output_dpi(mon_idx));
    let effective_mon = if let Some(s) = live_scale {
        MonitorBounds {
            dpi: peerparty_rt::linux_display::scale_to_dpi(s),
            ..mon
        }
    } else {
        mon
    };
    SessionHost::unix_shell_dpi_scale_ex(effective_mon, per_output, couch, env_scale.as_deref())
}

pub(crate) fn finish_launching_handoff(
    compositor: Option<&CompositorWindow>,
    mon0: MonitorBounds,
    dpi_scale: f32,
    warmup_ms: u128,
    present_ms: u128,
) {
    if compositor.is_some() {
        peerparty_steamos::handoff::signal_curtain_dismiss();
    }
    peerparty_rt::logging::shell_note(&format!(
        "open_shell_launching presented (unix {}x{} dpi_scale={dpi_scale:.2} warmup={warmup_ms}ms present={present_ms}ms)",
        mon0.width, mon0.height,
    ));
}

pub(crate) fn dismiss_launch_curtain() {
    peerparty_steamos::handoff::signal_curtain_dismiss();
}

pub(crate) fn is_steam_overlay_active() -> bool {
    crate_exports::x11::gamescope_steam_overlay_active()
}

pub(crate) fn quick_access_button_allowed() -> bool {
    !peerparty_rt::linux_display::in_gamescope()
}

pub(crate) fn apply_input_capture(
    want_capture: bool,
    _ui_wants_capture: bool,
    _avoid_swallow: bool,
    target_mon: Option<usize>,
    focus_blocked_by_ui: bool,
) {
    if want_capture {
        crate_exports::input::set_capture_monitor(target_mon);
    }
    crate_exports::input::capture(want_capture);
    if want_capture && focus_blocked_by_ui {
        input_hub::linux_raw::release_x11_fallback();
    }
}

pub(crate) fn clear_input_capture_state() {}

pub(crate) fn gpu_wake_raw(_compositor: Option<&CompositorWindow>, _i: usize) -> usize {
    0
}

pub(crate) fn make_direct_mouse_target(
    _compositor: Option<&CompositorWindow>,
    _i: usize,
    block: &InputBlock,
    hwnd: isize,
    size: (u32, u32),
    virtual_cursor: bool,
    active: bool,
) -> input_hub::DirectMouseTarget {
    let (client_w, client_h) = size;
    input_hub::DirectMouseTarget {
        mapping: block.mapping(),
        hwnd,
        client_w,
        client_h,
        virtual_cursor,
        active,
    }
}
