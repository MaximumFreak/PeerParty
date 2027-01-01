//! OS-specific host backend boundary for `crates/app/host`.
//!
//! Isolates Windows and Unix/Linux platform behavior (IPC pipe transport, shared-memory
//! allocation, cursor/DPI/handoff hooks, input capture, PipeWire audio routing, and
//! compositor toast/HUD/overlay presentation) so session orchestration modules remain
//! platform-neutral.

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub(crate) use win::{
    InstancePlatform, PerfHudPlatformState, StudioPlatformState, apply_input_capture,
    clear_input_capture_state, clear_pane_toast, configure_session_audio, create_frame_shared,
    create_input_block, create_input_block_for_slot, create_ring_block, current_cursor_rel_to,
    dismiss_launch_curtain, exports, finish_launching_handoff, frame_compositor_toasts_pre,
    frame_perf_hud, gpu_wake_raw, is_steam_overlay_active, make_direct_mouse_target,
    mark_shell_dirty_if_needed, needs_software_recomposite, on_pane_overlay_hidden_fallback,
    pane_audio_output_label, prefer_viewport_game_rect, present_composited_panes,
    present_shell_frame, quick_access_button_allowed, register_audio_slot, shell_audio_state,
    shell_dpi_scale, sync_audio_monitors, take_audio_fallback_toast, try_compositor_pane_toast,
    uses_compositor_overlay,
};
#[cfg(windows)]
pub use win::{
    clear_persistent_shell, has_pending_split_switch, is_unified_shell_mode, persistent_shell_hwnd,
    register_persistent_shell,
};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::{
    InstancePlatform, PerfHudPlatformState, StudioPlatformState, apply_input_capture,
    clear_input_capture_state, clear_pane_toast, configure_session_audio, create_frame_shared,
    create_input_block, create_input_block_for_slot, create_ring_block, current_cursor_rel_to,
    cycle_player_audio_sink, dismiss_launch_curtain, exports, finish_launching_handoff,
    frame_compositor_toasts_pre, frame_perf_hud, gpu_wake_raw, is_steam_overlay_active,
    make_direct_mouse_target, mark_shell_dirty_if_needed, needs_software_recomposite,
    on_pane_overlay_hidden_fallback, pane_audio_output_label, prefer_viewport_game_rect,
    present_composited_panes, present_shell_frame, quick_access_button_allowed,
    register_audio_slot, set_audio_per_display, shell_audio_state, shell_dpi_scale,
    sync_audio_monitors, take_audio_fallback_toast, try_compositor_pane_toast,
    uses_compositor_overlay,
};
