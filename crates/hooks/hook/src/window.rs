#[cfg(test)]
pub(crate) use peerparty_hook_window::forwarded_key;
pub(crate) use peerparty_hook_window::{
    attach_user32, compositor_capture, focus_spoofed, game_window, in_pane, init_from_env,
    log_mouse, modes_for_caller, monitor_device_name, note_game_window, notify_devices_changed,
    pane_monitor, post_forwarded_input, restore_from_compositor, screen_for_caller,
    sync_window_size, update_spec, virtual_size, wants_hooks,
};
