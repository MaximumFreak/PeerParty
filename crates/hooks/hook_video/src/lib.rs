//! Graphics interception layer (DXGI/D3D11/D3D12/D3D9/OpenGL/Vulkan): swapchain and
//! present hooking, inbound overlay blitting, split-screen frame capture, fullscreen
//! containment, and viewport reporting.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) use peerparty_hook_rt::host::net;
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

/// Cross-crate bridge wired by `peerparty_hook` for video callbacks not covered by
/// the shared `peerparty_hook_rt::host` traits.
#[derive(Clone, Copy)]
pub struct VideoBridge {
    pub compositor_capture: fn() -> bool,
    pub game_window: fn() -> usize,
    pub in_pane: fn() -> bool,
    pub log_mouse: fn(),
    pub modes_for_caller: fn() -> Option<(u32, u32)>,
    pub monitor_device_name: fn(isize) -> Option<[u8; 32]>,
    pub note_game_window: fn(usize),
    pub pane_monitor: fn() -> Option<isize>,
    pub screen_for_caller: fn() -> Option<(u32, u32)>,
    pub sync_window_size: fn(),
    pub virtual_size: fn() -> Option<(u32, u32)>,
    pub wants_hooks: fn() -> bool,
    pub ipc_send: fn(peerparty_protocol::ipc::HookMsg),
    pub input_log_summary: fn(),
    pub saves_note_frames: fn(u32, u32),
}

pub(crate) mod window {
    pub(crate) fn compositor_capture() -> bool {
        peerparty_hook_rt::host::bridge::<super::VideoBridge>()
            .is_some_and(|b| (b.compositor_capture)())
    }
    pub(crate) fn game_window() -> usize {
        peerparty_hook_rt::host::bridge::<super::VideoBridge>().map_or(0, |b| (b.game_window)())
    }
    pub(crate) fn in_pane() -> bool {
        peerparty_hook_rt::host::bridge::<super::VideoBridge>().is_some_and(|b| (b.in_pane)())
    }
    pub(crate) fn log_mouse() {
        if let Some(b) = peerparty_hook_rt::host::bridge::<super::VideoBridge>() {
            (b.log_mouse)();
        }
    }
    pub(crate) fn modes_for_caller() -> Option<(u32, u32)> {
        peerparty_hook_rt::host::bridge::<super::VideoBridge>().and_then(|b| (b.modes_for_caller)())
    }
    pub(crate) fn monitor_device_name(mon: isize) -> Option<[u8; 32]> {
        peerparty_hook_rt::host::bridge::<super::VideoBridge>()
            .and_then(|b| (b.monitor_device_name)(mon))
    }
    pub(crate) fn note_game_window(hwnd: usize) {
        if let Some(b) = peerparty_hook_rt::host::bridge::<super::VideoBridge>() {
            (b.note_game_window)(hwnd);
        }
    }
    pub(crate) fn pane_monitor() -> Option<isize> {
        peerparty_hook_rt::host::bridge::<super::VideoBridge>().and_then(|b| (b.pane_monitor)())
    }
    pub(crate) fn screen_for_caller() -> Option<(u32, u32)> {
        peerparty_hook_rt::host::bridge::<super::VideoBridge>()
            .and_then(|b| (b.screen_for_caller)())
    }
    pub(crate) fn sync_window_size() {
        if let Some(b) = peerparty_hook_rt::host::bridge::<super::VideoBridge>() {
            (b.sync_window_size)();
        }
    }
    pub(crate) fn virtual_size() -> Option<(u32, u32)> {
        peerparty_hook_rt::host::bridge::<super::VideoBridge>().and_then(|b| (b.virtual_size)())
    }
    pub(crate) fn wants_hooks() -> bool {
        peerparty_hook_rt::host::bridge::<super::VideoBridge>().is_some_and(|b| (b.wants_hooks)())
    }
}

pub(crate) mod ipc {
    pub(crate) use peerparty_hook_rt::host::ipc::{connected, enabled};
    use peerparty_protocol::ipc::HookMsg;

    pub(crate) fn send(msg: HookMsg) {
        if let Some(b) = peerparty_hook_rt::host::bridge::<super::VideoBridge>() {
            (b.ipc_send)(msg);
        }
    }
}

pub(crate) mod input {
    pub(crate) fn log_summary() {
        if let Some(b) = peerparty_hook_rt::host::bridge::<super::VideoBridge>() {
            (b.input_log_summary)();
        }
    }
}

pub(crate) mod saves {
    pub(crate) mod screen_learn {
        pub(crate) fn note_frames(w: u32, h: u32) {
            if let Some(b) = peerparty_hook_rt::host::bridge::<super::super::VideoBridge>() {
                (b.saves_note_frames)(w, h);
            }
        }
    }
}

mod video;

pub use peerparty_hook_rt::host::{HostServices as VideoHost, set_host};
pub use video::{
    api, attach, attach_split_screen, ensure_viewport_hooks, is_graphics_module, module_loaded,
    pane_resized, prefer_ingame, set_capture, window_destroyed,
};

pub mod capture {
    pub fn enabled() -> bool {
        crate::video::capture::enabled()
    }
}

pub mod fullscreen {
    pub fn frame_window_size() -> Option<(u32, u32)> {
        crate::video::fullscreen::frame_window_size()
    }
}
