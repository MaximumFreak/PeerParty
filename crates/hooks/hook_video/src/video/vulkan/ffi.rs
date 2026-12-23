//! Raw Vulkan FFI structs, device function loader, and format/layout constants.
//!
//! Shared Vulkan constants, compact `usize`-handle `#[repr(C)]` structs, and
//! `extern "system"` PFN aliases live in `peerparty_vk_proto::vk_ffi` and are
//! re-exported here.

use super::*;

use std::ops::Deref;

use peerparty_vk_proto::vk_dispatch::{RawDeviceCoreFns, RawGfxPipelineFns, load_raw_proc};
pub(super) use peerparty_vk_proto::vk_ffi::raw::{
    AcquireNextImageInfo, AllocInfo, BeginInfo, BlendState, BufferImageCopy, BufferInfo,
    DescPoolInfo, DynamicState, Flagged, FramebufferInfo, ImageBarrier, ImageDesc,
    ImageFormatListInfo, ImageInfo, InputAssembly, MemAlloc, Multisample, PassBegin,
    PfnGetPhysicalDeviceMemoryProperties, PfnGetSwapchainImages, PipelineInfo, PipelineLayoutInfo,
    PresentInfo, QueueInfo2, Raster, RenderPassInfo, SamplerInfo, SetAllocInfo, SetLayoutBinding,
    SetLayoutInfo, ShaderInfo, StageInfo, SubmitInfo, Subpass as SubpassInfo, SurfaceInfo,
    SwapchainInfo, VertexInput, ViewInfo, ViewportState, WriteSet,
};
pub(super) use peerparty_vk_proto::vk_ffi::{
    VK_ERROR_INITIALIZATION_FAILED, VK_ERROR_OUT_OF_DATE_KHR, VK_FORMAT_B8G8R8A8_SRGB as BGRA_SRGB,
    VK_FORMAT_B8G8R8A8_UNORM as BGRA_UNORM, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR as PRESENT_SRC,
    VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL as SHADER_READ,
    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL as TRANSFER_DST, VK_IMAGE_USAGE_STORAGE_BIT,
    VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
    VK_SUCCESS, VK_TIMEOUT,
};
#[cfg(test)]
pub(super) use peerparty_vk_proto::vk_ffi::{
    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR,
};

/// The device functions drawing uses.
pub(super) struct Funcs {
    pub(super) core: RawDeviceCoreFns,
    pub(super) gfx: RawGfxPipelineFns,
    pub(super) get_images: PfnGetSwapchainImages,
    pub(super) mem_props: PfnGetPhysicalDeviceMemoryProperties,
    pub(super) signal_semaphore: Option<SignalSemaphore>,
}

impl Deref for Funcs {
    type Target = RawDeviceCoreFns;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

pub(super) fn funcs(dev: usize) -> Option<Funcs> {
    let gdpa = HOOKS.detours.get_device_proc.get()?;
    // SAFETY: `gdpa` is the hooked `vkGetDeviceProcAddr` trampoline and `n` is NUL-terminated.
    funcs_with(|n| unsafe { gdpa.call(dev, n.as_ptr()) }, module())
}

pub(super) fn funcs_with(
    get: impl Fn(&CStr) -> Pfn,
    m: windows_sys::Win32::Foundation::HMODULE,
) -> Option<Funcs> {
    // SAFETY: `get` returns Vulkan device entry points matching the raw core signatures.
    let core = unsafe { RawDeviceCoreFns::load(&get)? };
    // SAFETY: `get` returns Vulkan device entry points matching the raw graphics signatures.
    let gfx = unsafe { RawGfxPipelineFns::load(&get)? };
    // SAFETY: `vkGetSwapchainImagesKHR` matches `PfnGetSwapchainImages`.
    let get_images = unsafe { load_raw_proc(&get, c"vkGetSwapchainImagesKHR")? };
    // SAFETY: `vkGetPhysicalDeviceMemoryProperties` matches `PfnGetPhysicalDeviceMemoryProperties`.
    let mem_props: PfnGetPhysicalDeviceMemoryProperties =
        unsafe { std::mem::transmute(com::proc(m, c"vkGetPhysicalDeviceMemoryProperties")?) };
    // SAFETY: `vkSignalSemaphore` / `vkSignalSemaphoreKHR` matches `SignalSemaphore`.
    let signal_semaphore: Option<SignalSemaphore> = unsafe {
        load_raw_proc(&get, c"vkSignalSemaphore")
            .or_else(|| load_raw_proc(&get, c"vkSignalSemaphoreKHR"))
    };
    Some(Funcs {
        core,
        gfx,
        get_images,
        mem_props,
        signal_semaphore,
    })
}

pub(super) const RING: usize = 3;
