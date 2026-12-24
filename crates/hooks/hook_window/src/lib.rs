//! Per-instance window containment, virtual viewport/display spoofing, focus spoofing,
//! message hooks, and mouse-in-pointer translation for PeerParty's hook.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]

pub(crate) use peerparty_hook_input as input;
pub(crate) use peerparty_hook_rt::host::net;
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys};
pub(crate) use peerparty_hook_video as video;

/// Cross-crate bridge wired by `peerparty_hook` for window callbacks not covered by
/// the shared `peerparty_hook_rt::host` traits.
#[derive(Clone, Copy)]
pub struct WindowBridge {
    /// Notifies the saves layer of the assigned split-screen slot and reason.
    pub saves_own_slot_from_host: fn(u32, &str),
    /// Attaches screen-preference registry hooks for `kernelbase.dll` exports.
    pub screen_prefs_attach_kernelbase: fn(&[peerparty_hook_rt::sys::pe::Export]) -> usize,
}

pub(crate) mod saves {
    pub(crate) fn own_slot_from_host(slot: u32, why: &str) {
        if let Some(b) = peerparty_hook_rt::host::bridge::<super::WindowBridge>() {
            (b.saves_own_slot_from_host)(slot, why);
        }
    }
}

pub(crate) mod screen_prefs {
    use peerparty_hook_rt::sys::pe::Export;

    pub(crate) fn attach_kernelbase(exports: &[Export]) -> usize {
        peerparty_hook_rt::host::bridge::<super::WindowBridge>()
            .map_or(0, |b| (b.screen_prefs_attach_kernelbase)(exports))
    }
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
