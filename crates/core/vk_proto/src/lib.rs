//! Shared Vulkan and Linux DMA-BUF graphics wire types for `vk_layer`, `hook_video`,
//! and `gfx`:
//!
//! - `dmabuf`: binary Unix-socket wire protocol (`SCM_RIGHTS`) for zero-copy Linux
//!   DMA-BUF frame handoff between the native Vulkan layer and the host compositor.
//! - `pace`: platform-independent frame-pacing math, timeouts, and lock-free state
//!   machine shared by `vk_layer` and `hook_video`.
//! - `vk_dispatch`: lock-free inline fast-path handle, dispatch, and per-queue submit
//!   tables with non-poisoning overflow fallback shared by `vk_layer` and `hook_video`.
//! - `vk_ffi`: shared `#[repr(C)]` Vulkan types, constants, PFN aliases, and compact raw
//!   structs used by `vk_layer`, `hook_video`, and `gfx`.
//! - `swapchain_lifecycle`: platform-independent virtual Vulkan swapchain lifecycle
//!   state machine (slot ring, status transitions, extent/image-count clamping, acquire
//!   driver, present barrier/batch orchestration, and teardown bookkeeping).
//! - `vk_swapchain`: platform-independent virtual Vulkan swapchain eligibility, barrier
//!   mask, `pNext` format-list, memory-type, and image-copy helpers.
//! - `vram`: fair-share VRAM budgeting and `VK_EXT_memory_budget` `pNext`-chain clamping
//!   shared by `vk_layer` and `hook_video`.
//!
//! No third-party dependencies and no OS calls: it builds for the x64 and x86 hooks
//! and for Linux alike.

#![deny(
    missing_docs,
    clippy::undocumented_unsafe_blocks,
    clippy::missing_safety_doc
)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub mod dmabuf;
pub mod pace;
pub mod swapchain_lifecycle;
pub mod vk_dispatch;
pub mod vk_ffi;
pub mod vk_swapchain;
pub mod vram;
