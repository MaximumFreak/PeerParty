//! Shared Vulkan and Linux DMA-BUF graphics wire types for `vk_layer`, `hook_video`,
//! and `launcher_gfx`:
//!
//! - `dmabuf`: binary Unix-socket wire protocol (`SCM_RIGHTS`) for zero-copy Linux
//!   DMA-BUF frame handoff between the native Vulkan layer and the host compositor.
//! - `vk_dispatch`: lock-free inline fast-path handle, dispatch, and per-queue submit
//!   tables with non-poisoning overflow fallback shared by `vk_layer` and `hook_video`.
//! - `vk_ffi`: shared `#[repr(C)]` Vulkan types, constants, PFN aliases, and compact raw
//!   structs used by `vk_layer`, `hook_video`, and `launcher_gfx`.
//! - `vk_swapchain`: platform-independent virtual Vulkan swapchain eligibility, barrier
//!   mask, `pNext` format-list, memory-type, image-copy, and round-robin slot-ring helpers.
//!
//! No third-party dependencies and no OS calls: it builds for the x64 and x86 hooks
//! and for Linux alike.

pub mod dmabuf;
pub mod vk_dispatch;
pub mod vk_ffi;
pub mod vk_swapchain;
