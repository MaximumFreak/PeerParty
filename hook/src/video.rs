pub use peerparty_hook_video::*;

/// Wires the host `hook` crate's callbacks into `peerparty_hook_video`.
pub(crate) fn register_host() {
    peerparty_hook_video::set_host(peerparty_hook_video::VideoHost {
        compositor_capture: crate::window::compositor_capture,
        game_window: crate::window::game_window,
        in_pane: crate::window::in_pane,
        log_mouse: crate::window::log_mouse,
        modes_for_caller: crate::window::modes_for_caller,
        monitor_device_name: crate::window::monitor_device_name,
        note_game_window: crate::window::note_game_window,
        pane_monitor: crate::window::pane_monitor,
        screen_for_caller: crate::window::screen_for_caller,
        sync_window_size: crate::window::sync_window_size,
        virtual_size: crate::window::virtual_size,
        wants_hooks: crate::window::wants_hooks,
        ipc_connected: crate::ipc::connected,
        ipc_enabled: crate::ipc::enabled,
        ipc_send: crate::ipc::send,
        net_skip: crate::net::skip,
        input_log_summary: crate::input::log_summary,
        saves_note_frames: crate::saves::screen_learn::note_frames,
    });
}
