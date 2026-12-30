//! Per-instance window containment, virtual viewport/display spoofing, focus spoofing,
//! message hooks, and mouse-in-pointer translation for PeerParty's hook.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_input as input;
pub(crate) use peerparty_hook_rt::host::net;
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys};
pub(crate) use peerparty_hook_video as video;

pub(crate) mod saves {
    pub(crate) use peerparty_hook_rt::host::saves::own_slot_from_host;
}

pub(crate) mod screen_prefs {
    pub(crate) use peerparty_hook_rt::host::screen_prefs::attach_kernelbase;
}

mod msghook;
mod pointer;
mod window;

pub use peerparty_hook_rt::host::{HostServices as WindowHost, set_host};
pub use window::{
    attach_user32, compositor_capture, focus_spoofed, forwarded_key, game_window, in_pane,
    init_from_env, log_mouse, modes_for_caller, monitor_device_name, note_game_window,
    notify_devices_changed, pane_monitor, post_forwarded_input, restore_from_compositor,
    screen_for_caller, session_slot, sync_window_size, update_spec, virtual_size, wants_hooks,
};
