//! Windows host backend implementation for `peerparty_host`.

mod audio;
mod input;
mod ipc;
mod overlay;
mod shell;
mod toast_hud;

pub mod exports {
    pub use super::{
        desktop_dpi_aware, initial_session_bounds, primary_monitor_bounds, set_unified_shell_mode,
    };
}

pub(crate) use peerparty_display::window;
pub(crate) use peerparty_gfx::gpu;
pub(crate) use peerparty_input::input as os_input;

pub(crate) use audio::{
    configure_session_audio, pane_audio_output_label, register_audio_slot, shell_audio_state,
    sync_audio_monitors, take_audio_fallback_toast,
};
pub(crate) use input::{
    apply_input_capture, clear_input_capture_state, current_cursor_rel_to, dismiss_launch_curtain,
    finish_launching_handoff, gpu_wake_raw, is_steam_overlay_active, make_direct_mouse_target,
    quick_access_button_allowed, shell_dpi_scale,
};
pub(crate) use ipc::{
    InstancePlatform, create_frame_shared, create_input_block, create_input_block_for_slot,
    create_ring_block, prefer_viewport_game_rect,
};
pub(crate) use overlay::{
    PerfHudPlatformState, StudioPlatformState, clear_pane_toast, mark_shell_dirty_if_needed,
    needs_software_recomposite, on_pane_overlay_hidden_fallback, present_composited_panes,
    present_shell_frame, uses_compositor_overlay,
};
pub use shell::{
    clear_persistent_shell, desktop_dpi_aware, has_pending_split_switch, initial_session_bounds,
    is_unified_shell_mode, persistent_shell_hwnd, primary_monitor_bounds,
    register_persistent_shell, set_unified_shell_mode,
};
pub(crate) use toast_hud::{
    frame_compositor_toasts_pre, frame_perf_hud, try_compositor_pane_toast,
};
