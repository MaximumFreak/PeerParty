pub use peerparty_hook_input::*;

/// Wires the host `hook` crate's callbacks into `peerparty_hook_input`.
pub(crate) fn register_host() {
    peerparty_hook_input::set_host(peerparty_hook_input::InputHost {
        ipc_enabled: crate::ipc::enabled,
        ipc_send: crate::ipc::send,
        net_skip: crate::net::skip,
        overlapped_install: crate::overlapped::install,
        overlay_hid_reports_fresh: crate::overlay::hid_reports_fresh,
        overlay_pads_held_back: crate::overlay::pads_held_back,
        overlay_visible: crate::overlay::visible,
        saves_arm_now: crate::saves::arm_now,
        watch_in_loader: crate::watch::in_loader,
        window_focus_spoofed: crate::window::focus_spoofed,
        window_game_window: crate::window::game_window,
        window_in_pane: crate::window::in_pane,
        window_virtual_size: crate::window::virtual_size,
    });
}
