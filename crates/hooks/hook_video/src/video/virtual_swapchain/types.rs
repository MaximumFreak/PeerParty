//! Shared virtual swapchain descriptor, constants, and fence helpers.
//!
//! Extracted to a leaf module so `virtual_swapchain`, `policy`, `d3d11_ring`,
//! and `d3d12_ring` form an acyclic dependency graph.

use peerparty_base::com::ComPtr;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::com::{FenceExt, FenceInterface};

pub(super) const DXGI_SWAP_EFFECT_DISCARD: u32 = 0;
pub(in crate::video) const DXGI_SWAP_EFFECT_SEQUENTIAL: u32 = 1;
pub(super) const DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL: u32 = 3;
pub(super) const DXGI_SWAP_EFFECT_FLIP_DISCARD: u32 = 4;
pub(super) const DXGI_USAGE_SHADER_INPUT: u32 = 0x10;
pub(super) const DXGI_USAGE_UNORDERED_ACCESS: u32 = 0x400;
pub(super) const D3D11_MAX_MULTISAMPLE_SAMPLE_COUNT: u32 = 32;

/// Minimum swapchain dimension eligible for zero-copy virtualization.
/// Smaller helper/probe swapchains (such as 1x1 dummy windows created on
/// background threads) fall through to DXGI so they neither trigger
/// `CreateSharedHandle` on unsuited devices nor displace the main ring.
pub(super) const MIN_DIMENSION: u32 = 16;
pub(in crate::video) const MAX_DIMENSION: u32 = 16_384;
pub(super) const GENERIC_ALL: u32 = 0x1000_0000;
pub(super) const STATE_COMMON: u32 = 0;
pub(super) const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
pub(super) const D3D11_BIND_RENDER_TARGET: u32 = 0x20;
pub(super) const D3D11_BIND_UNORDERED_ACCESS: u32 = 0x80;
/// `D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE`.
pub(super) const D3D11_RESOURCE_MISC_SHARED_NT: u32 = 0x2 | 0x800;
/// `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE`.
pub(super) const DXGI_SHARED_RESOURCE_READ_WRITE: u32 = 0x8000_0000 | 1;
pub(super) const D3D11_FENCE_FLAG_SHARED: u32 = 0x2;

/// `DXGI_SWAP_CHAIN_DESC1`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::video) struct SwapChainDesc1 {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub stereo: i32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub buffer_usage: u32,
    pub buffer_count: u32,
    pub scaling: u32,
    pub swap_effect: u32,
    pub alpha_mode: u32,
    pub flags: u32,
}

const _: () = assert!(std::mem::size_of::<SwapChainDesc1>() == 48);

/// `GetCompletedValue` is vtable slot 8 on both `ID3D11Fence` and `ID3D12Fence`.
pub(super) fn fence_completed<T: FenceInterface>(fence: Option<&ComPtr<T>>) -> u64 {
    fence.map_or(0, FenceExt::completed_value_common)
}

/// Waits up to 1 s for `fence` to reach `target` (`SetEventOnCompletion` is slot 9 on both
/// `ID3D11Fence` and `ID3D12Fence`).
pub(super) fn wait_fence_idle<T: FenceInterface>(fence: Option<&ComPtr<T>>, target: u64) -> bool {
    let Some(fence) = fence else {
        return true;
    };
    if target == 0 || fence.completed_value_common() >= target {
        return true;
    }
    // SAFETY: Null parameters create an unnamed auto-reset event.
    let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if !ev.is_null() {
        if fence.set_event_on_completion(target, ev) >= 0 {
            // SAFETY: `ev` is a valid event handle owned by this function.
            unsafe { WaitForSingleObject(ev, 1000) };
        }
        // SAFETY: `ev` is no longer used after waiting.
        unsafe { CloseHandle(ev) };
    }
    fence.completed_value_common() >= target
}
