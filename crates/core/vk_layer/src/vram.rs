//! Fair-share Vulkan VRAM budget reporting for Linux/SteamOS split-screen copies
//! (`PEERPARTY_VRAM_SHARE`).
//!
//! Thin Linux env-var wrapper around [`peerparty_vk_proto::vram`].

use std::sync::OnceLock;

use peerparty_protocol::env;
use peerparty_vk_proto::vram::{clamp_vulkan_budget_with, parse_vram_share};

use crate::vk;

static VRAM_SHARE: OnceLock<Option<u32>> = OnceLock::new();

/// Fair-share divisor (`2..=16`) when `PEERPARTY_VRAM_SHARE` is enabled, else `None`.
pub(crate) fn vram_share() -> Option<u32> {
    *VRAM_SHARE.get_or_init(|| {
        let raw = std::env::var(env::VRAM_SHARE).ok();
        parse_vram_share(raw.as_deref())
    })
}

/// Walks a `VkPhysicalDeviceMemoryProperties2`'s `pNext` chain and clamps any
/// `VkPhysicalDeviceMemoryBudgetPropertiesEXT` device-local heap budgets to this copy's
/// fair share (`PEERPARTY_VRAM_SHARE`).
pub(crate) fn clamp_vulkan_budget(props: *mut vk::VkPhysicalDeviceMemoryProperties2) {
    let Some(n) = vram_share() else { return };
    // SAFETY: Caller supplies a valid `VkPhysicalDeviceMemoryProperties2` pointer from the Vulkan driver/app.
    let _ = unsafe { clamp_vulkan_budget_with(props, n) };
}
