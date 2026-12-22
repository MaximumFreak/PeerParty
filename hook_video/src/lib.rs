//! Graphics interception layer (DXGI/D3D11/D3D12/D3D9/OpenGL/Vulkan): swapchain and
//! present hooking, inbound overlay blitting, split-screen frame capture, fullscreen
//! containment, and viewport reporting.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) use peerparty_hook_rt::{config, log, log_throttled, sys, util};

mod host;
pub(crate) use host::{input, ipc, net, saves, window};

mod video;

pub use host::{VideoHost, set_host};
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
