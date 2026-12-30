//! Graphics interception layer (DXGI/D3D11/D3D12/D3D9/OpenGL/Vulkan): swapchain and
//! present hooking, inbound overlay blitting, split-screen frame capture, fullscreen
//! containment, and viewport reporting.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub(crate) use peerparty_hook_rt::host::net;
pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

pub(crate) mod window {
    pub(crate) use peerparty_hook_rt::host::window::{
        compositor_capture, game_window, in_pane, log_mouse, modes_for_caller, monitor_device_name,
        note_game_window, pane_monitor, screen_for_caller, sync_window_size, virtual_size,
        wants_hooks,
    };
}

pub(crate) mod ipc {
    pub(crate) use peerparty_hook_rt::host::ipc::{connected, enabled, send};
}

pub(crate) mod input {
    pub(crate) use peerparty_hook_rt::host::input::log_summary;
}

pub(crate) mod saves {
    pub(crate) mod screen_learn {
        pub(crate) use peerparty_hook_rt::host::saves::note_frames;
    }
}

mod video;

pub use peerparty_hook_rt::host::{HostServices as VideoHost, set_host};
pub use video::{
    api, attach, attach_split_screen, ensure_viewport_hooks, is_graphics_module, module_loaded,
    module_unloaded, pane_resized, prefer_ingame, set_capture, window_destroyed,
};

/// Split-screen frame capture controls.
pub mod capture {
    /// Returns whether split-screen frame capture is currently enabled.
    pub fn enabled() -> bool {
        crate::video::capture::enabled()
    }
}

/// Fullscreen containment helpers.
pub mod fullscreen {
    /// Returns the framed window dimensions `(width, height)`, if active.
    pub fn frame_window_size() -> Option<(u32, u32)> {
        crate::video::fullscreen::frame_window_size()
    }
}
