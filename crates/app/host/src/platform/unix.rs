//! Unix / Linux / SteamOS host backend implementation for `crates/app/host`.

mod audio;
mod input;
mod ipc;
mod overlay;
mod toast_hud;

pub mod exports {
    pub use peerparty_display::desktop::notify_ended;
}

pub mod crate_exports {
    pub use peerparty_display::unix;
    pub use peerparty_display::unix::{gamebar, input, window};
    pub use peerparty_display::x11;
    pub use peerparty_display::x11::set_gamescope_app_focus;
    pub use peerparty_gfx::dmabuf;
    pub use peerparty_gfx::vkblit;
}

pub(crate) use audio::{
    configure_session_audio, cycle_player_audio_sink, pane_audio_output_label, register_audio_slot,
    set_audio_per_display, shell_audio_state, sync_audio_monitors, take_audio_fallback_toast,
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
pub(crate) use toast_hud::{
    frame_compositor_toasts_pre, frame_perf_hud, try_compositor_pane_toast,
};
