//! Windows cursor, DPI scaling, launch handoff, input capture, and audio no-op hooks.

use peerparty_input::input_hub::{self, InputBlock};

use super::crate_exports;
use crate::compositor::{CompositorWindow, MonitorBounds};
use crate::{AudioState, SessionHost};

/// Current OS mouse pointer coordinates relative to `mon` (physical pixels), if available.
pub(crate) fn current_cursor_rel_to(_mon_idx: usize, mon: MonitorBounds) -> Option<(i32, i32)> {
    let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    // SAFETY: `&mut p` is a valid writable `POINT` for the duration of `GetCursorPos`.
    if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) } != 0 {
        return Some((p.x - mon.x, p.y - mon.y));
    }
    None
}

/// Computes monitor DPI scale for `mon_idx` matching `shell_win.rs` (`dpi / 96.0`) so
/// launching, retargeting across monitors, and closing a session have zero UI scale jump.
pub(crate) fn shell_dpi_scale(
    compositor: Option<&CompositorWindow>,
    mon_idx: usize,
    mon: MonitorBounds,
) -> f32 {
    let hwnd = compositor.map_or(0usize, |c| c.hwnd_for_monitor(mon_idx) as usize);
    let dpi = if hwnd != 0 {
        // SAFETY: `hwnd` is a non-zero compositor window handle returned by `CompositorWindow`.
        let d = unsafe {
            windows_sys::Win32::UI::HiDpi::GetDpiForWindow(
                hwnd as windows_sys::Win32::Foundation::HWND,
            )
        };
        if d >= 96 { d } else { mon.dpi }
    } else {
        mon.dpi
    };
    (dpi.max(96) as f32) / 96.0
}

pub(crate) fn finish_launching_handoff(
    compositor: Option<&CompositorWindow>,
    _mon0: MonitorBounds,
    _dpi_scale: f32,
    warmup_ms: u128,
    present_ms: u128,
) {
    if let Some(c) = compositor {
        crate::shell_bridge::finish_session_morph_transition(
            c.hwnd() as windows_sys::Win32::Foundation::HWND
        );
    }
    peerparty_rt::logging::shell_note(&format!(
        "open_shell_launching handoff presented: t+{}ms (warmup={warmup_ms}ms present={present_ms}ms)",
        crate::shell_bridge::launch_elapsed_ms(),
    ));
}

pub(crate) fn dismiss_launch_curtain() {}

pub(crate) fn is_steam_overlay_active() -> bool {
    false
}

pub(crate) fn quick_access_button_allowed() -> bool {
    false
}

pub(crate) fn apply_input_capture(
    want_capture: bool,
    ui_wants_capture: bool,
    avoid_swallow: bool,
    target_mon: Option<usize>,
    _focus_blocked_by_ui: bool,
) {
    crate_exports::input::set_local_fallback_monitor(if ui_wants_capture && avoid_swallow {
        target_mon
    } else {
        None
    });
    crate_exports::input::capture(want_capture);
}

pub(crate) fn clear_input_capture_state() {
    crate_exports::input::set_local_fallback_monitor(None);
}

pub(crate) fn gpu_wake_raw(compositor: Option<&CompositorWindow>, i: usize) -> usize {
    compositor
        .and_then(|c| c.gpu_wake_handle_for(i))
        .map_or(0usize, |w| w.raw())
}

pub(crate) fn make_direct_mouse_target(
    compositor: Option<&CompositorWindow>,
    i: usize,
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
        wake_event: compositor.and_then(|c| c.gpu_wake_handle_for(i)),
        active,
    }
}

// Audio routing (Unix PipeWire per-display hooks are no-ops on Windows)

pub(crate) fn configure_session_audio(
    _host: &mut SessionHost,
    _audio_per_display: bool,
    _audio_outputs: &[String],
    _total: usize,
) {
}

pub(crate) fn register_audio_slot(
    _audio: &mut AudioState,
    _compositor: Option<&CompositorWindow>,
    _seat_idx: usize,
    _launch_pid: u32,
) {
}

pub(crate) fn take_audio_fallback_toast(
    _audio: &mut peerparty_sys::audio::AudioMixer,
) -> Option<String> {
    None
}

pub(crate) fn sync_audio_monitors(
    _audio: &mut AudioState,
    _compositor: Option<&CompositorWindow>,
    _total: usize,
) {
}

pub(crate) fn shell_audio_state(
    _audio: &AudioState,
    _total_players: usize,
) -> (
    bool,
    Vec<peerparty_sys::audio::AudioSinkOption>,
    Vec<String>,
) {
    (false, Vec::new(), Vec::new())
}

pub(crate) fn pane_audio_output_label(
    _audio: &AudioState,
    _compositor: Option<&CompositorWindow>,
    _i: usize,
) -> Option<String> {
    None
}
