//! Raw Vulkan FFI types, loader bindings, format constants, and helper macros.
//!
//! Shared Vulkan constants and compact `usize`-handle `#[repr(C)]` structs live in
//! `peerparty_vk_proto::vk_ffi` and are re-exported here.

use std::ffi::{CStr, c_void};
use std::ops::Deref;

use peerparty_vk_proto::vk_dispatch::{RawDeviceCoreFns, RawGfxPipelineFns, load_raw_proc};
pub use peerparty_vk_proto::vk_ffi::raw::{AllocInfo, ImageBarrier, Pfn, SubmitInfo};
pub(super) use peerparty_vk_proto::vk_ffi::raw::{
    AppInfo, BlendState, BufferImageCopy, BufferInfo, DescPoolInfo, DeviceInfo, DynamicState,
    FramebufferInfo, ImageDesc, ImageInfo, InputAssembly, InstanceInfo, MemAlloc, Multisample,
    PassBegin, PfnBeginCmdBufferWords, PfnCmdBindIndexBuffer, PfnCmdBlitImage,
    PfnCmdClearColorImage, PfnCmdCopyImageToBuffer, PfnCmdDrawIndexed, PfnCreateFlaggedWords,
    PfnDestroyDevice, PfnDeviceWaitIdle, PfnFreeDescSets, PfnGetDeviceQueue, PfnGetFenceStatus,
    PfnGetProcAddr, PipelineInfo, PipelineLayoutInfo, QueueInfo, Raster, RenderPassInfo,
    SamplerInfo, SetAllocInfo, SetLayoutBinding as Binding, SetLayoutInfo, ShaderInfo, StageInfo,
    Subpass, VertexAttribute, VertexBinding, VertexInput, ViewInfo, ViewportState, WriteSet,
};
use peerparty_vk_proto::vk_ffi::{
    VK_ACCESS_SHADER_READ_BIT, VK_IMAGE_ASPECT_COLOR_BIT, VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
};
pub(super) use peerparty_vk_proto::vk_ffi::{
    VK_FORMAT_A2B10G10R10_UNORM_PACK32 as A2B10G10R10_UNORM,
    VK_FORMAT_R8G8B8A8_UNORM as R8G8B8A8_UNORM,
    VK_FORMAT_R16G16B16A16_SFLOAT as R16G16B16A16_SFLOAT, VK_FORMAT_R32G32_SFLOAT as R32G32_SFLOAT,
    VK_IMAGE_LAYOUT_GENERAL as GENERAL, VK_QUEUE_FAMILY_EXTERNAL,
    VK_QUEUE_FAMILY_IGNORED as IGNORED,
};
pub use peerparty_vk_proto::vk_ffi::{
    VK_FORMAT_B8G8R8A8_UNORM as B8G8R8A8_UNORM,
    VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL as COLOR_ATTACHMENT,
    VK_IMAGE_LAYOUT_PRESENT_SRC_KHR as PRESENT_SRC,
    VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL as SHADER_READ,
    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL as TRANSFER_DST,
    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL as TRANSFER_SRC, VK_IMAGE_LAYOUT_UNDEFINED as UNDEFINED,
};

/// Frames in flight: 2 allows CPU staging + command recording of frame N+1 to overlap
/// GPU upload + shading + presentation of frame N without adding display latency.
pub const FRAMES: usize = 2;
/// Maximum simultaneous sampled-image descriptor sets (panes + DMA-BUF slots + overlay).
pub(super) const MAX_DESC_SETS: u32 = 64;

/// The functions used, looked up through `vkGetInstanceProcAddr` / `vkGetDeviceProcAddr`.
pub struct Vk {
    pub gipa: PfnGetProcAddr,
    pub(super) _lib: Library,
}

/// The Vulkan loader, kept loaded.
pub(super) struct Library(*mut c_void);

unsafe impl Send for Library {}

impl Drop for Library {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            libc::dlclose(self.0);
        }
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::Foundation::FreeLibrary(self.0.cast());
        }
    }
}

impl Library {
    fn open() -> Option<(Library, Pfn)> {
        #[cfg(unix)]
        {
            for name in [c"libvulkan.so.1", c"libvulkan.so"] {
                let h = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                if !h.is_null() {
                    let f = unsafe { libc::dlsym(h, c"vkGetInstanceProcAddr".as_ptr()) };
                    if !f.is_null() {
                        return Some((Library(h), f as Pfn));
                    }
                    unsafe { libc::dlclose(h) };
                }
            }
            None
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::LibraryLoader::{
                GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            };
            let name: Vec<u16> = "vulkan-1.dll".encode_utf16().chain(Some(0)).collect();
            let h = unsafe {
                LoadLibraryExW(
                    name.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if h.is_null() {
                return None;
            }
            let Some(f) = (unsafe { GetProcAddress(h, c"vkGetInstanceProcAddr".as_ptr().cast()) })
            else {
                unsafe { windows_sys::Win32::Foundation::FreeLibrary(h) };
                return None;
            };
            Some((Library(h.cast()), f as Pfn))
        }
    }
}

impl Vk {
    pub fn load() -> Option<Vk> {
        let (lib, gipa) = Library::open()?;
        Some(Vk {
            gipa: unsafe { std::mem::transmute::<Pfn, PfnGetProcAddr>(gipa) },
            _lib: lib,
        })
    }

    pub fn instance_fn(&self, instance: usize, name: &CStr) -> Pfn {
        unsafe { (self.gipa)(instance, name.as_ptr()) }
    }
}

/// Casts a looked-up function to its type (None when it isn't there).
#[macro_export]
macro_rules! vkfn {
    ($p:expr, $t:ty) => {{
        let p: $crate::vkblit::Pfn = $p;
        if p == 0 {
            None
        } else {
            Some(unsafe { ::std::mem::transmute::<$crate::vkblit::Pfn, $t>(p) })
        }
    }};
}

#[repr(C)]
pub(super) struct Push {
    pub(super) dest_ndc: [f32; 4],
    pub(super) uv_rect: [f32; 4],
    pub(super) src_inv: [f32; 2],
    pub(super) sharpen: f32,
    pub(super) mode: u32,
    pub(super) rotation: u32,
}

const _: () = assert!(std::mem::size_of::<Push>() == 52);

#[cfg(test)]
pub use crate::frame_plan::CAS_STRENGTH;
pub use crate::frame_plan::cas_strength_for_pane;

/// Builds a standard color-aspect `VkImageMemoryBarrier` with `VK_QUEUE_FAMILY_IGNORED`.
pub(super) fn image_barrier(
    image: u64,
    old: u32,
    new: u32,
    src_acc: u32,
    dst_acc: u32,
) -> ImageBarrier {
    ImageBarrier {
        s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        next: 0,
        src_access: src_acc,
        dst_access: dst_acc,
        old_layout: old,
        new_layout: new,
        src_family: IGNORED,
        dst_family: IGNORED,
        image,
        aspect: VK_IMAGE_ASPECT_COLOR_BIT,
        base_mip: 0,
        mips: 1,
        base_layer: 0,
        layers: 1,
    }
}

/// Builds the Vulkan image memory barrier that acquires a DMA-BUF slot image exported
/// in `VK_IMAGE_LAYOUT_GENERAL` (`VK_QUEUE_FAMILY_EXTERNAL`) into `dst_family` for
/// fragment-shader sampling (`VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL`).
pub(super) fn dmabuf_acquire_barrier(image: u64, dst_family: u32) -> ImageBarrier {
    ImageBarrier {
        s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        next: 0,
        src_access: 0,
        dst_access: VK_ACCESS_SHADER_READ_BIT,
        old_layout: GENERAL,
        new_layout: SHADER_READ,
        src_family: VK_QUEUE_FAMILY_EXTERNAL,
        dst_family,
        image,
        aspect: VK_IMAGE_ASPECT_COLOR_BIT,
        base_mip: 0,
        mips: 1,
        base_layer: 0,
        layers: 1,
    }
}

/// Maps a DXGI pixel format + color space to its native Vulkan sampled-image format,
/// bytes per pixel, and compositor fragment-shader mode (0 = SDR, 1 = scRGB, 2 = HDR10 PQ).
pub(super) fn raw_vk_format(dxgi: u32, color_space: u32) -> Option<(u32, usize, u32)> {
    let mode = crate::frame_plan::input_encoding(dxgi, color_space, false);
    match dxgi {
        87 | 91 | 88 | 93 => Some((B8G8R8A8_UNORM, 4, 0)),
        28 | 29 => Some((R8G8B8A8_UNORM, 4, 0)),
        24 => Some((A2B10G10R10_UNORM, 4, mode)),
        10 => Some((R16G16B16A16_SFLOAT, 8, mode)),
        _ => None,
    }
}

/// Graphics pipeline functions (optional: only required for the full-GPU shader compositor).
pub(super) struct GfxFns {
    pub(super) core: RawGfxPipelineFns,
    pub(super) free_sets: PfnFreeDescSets,
    pub(super) push: unsafe extern "system" fn(usize, u64, u32, u32, u32, *const Push),
    pub(super) bind_index_buffer: PfnCmdBindIndexBuffer,
    pub(super) draw_indexed: PfnCmdDrawIndexed,
}

impl Deref for GfxFns {
    type Target = RawGfxPipelineFns;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl GfxFns {
    pub(super) fn load(d: &impl Fn(&CStr) -> Pfn) -> Option<Self> {
        Some(Self {
            core: unsafe { RawGfxPipelineFns::load(d)? },
            free_sets: unsafe { load_raw_proc(d, c"vkFreeDescriptorSets")? },
            push: unsafe { load_raw_proc(d, c"vkCmdPushConstants")? },
            bind_index_buffer: unsafe { load_raw_proc(d, c"vkCmdBindIndexBuffer")? },
            draw_indexed: unsafe { load_raw_proc(d, c"vkCmdDrawIndexed")? },
        })
    }
}

/// The device-level functions the blits use.
pub struct DeviceFns {
    pub core: RawDeviceCoreFns,
    pub create_pool: PfnCreateFlaggedWords,
    pub begin: PfnBeginCmdBufferWords,
    #[cfg_attr(not(test), allow(dead_code, reason = "used only by unit tests"))]
    pub(super) copy_to_buffer: PfnCmdCopyImageToBuffer,
    pub(super) blit: PfnCmdBlitImage,
    pub(super) clear: PfnCmdClearColorImage,
    pub create_fence: PfnCreateFlaggedWords,
    pub get_fence_status: PfnGetFenceStatus,
    pub create_semaphore: PfnCreateFlaggedWords,
    pub device_idle: PfnDeviceWaitIdle,
    pub destroy_device: PfnDestroyDevice,
}

impl Deref for DeviceFns {
    type Target = RawDeviceCoreFns;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl DeviceFns {
    pub(super) fn load(d: &impl Fn(&CStr) -> Pfn) -> Option<Self> {
        let core = unsafe { RawDeviceCoreFns::load(d)? };
        Some(Self {
            create_pool: unsafe { load_raw_proc(d, c"vkCreateCommandPool")? },
            begin: unsafe { load_raw_proc(d, c"vkBeginCommandBuffer")? },
            copy_to_buffer: unsafe { load_raw_proc(d, c"vkCmdCopyImageToBuffer")? },
            blit: unsafe { load_raw_proc(d, c"vkCmdBlitImage")? },
            clear: unsafe { load_raw_proc(d, c"vkCmdClearColorImage")? },
            create_fence: unsafe { load_raw_proc(d, c"vkCreateFence")? },
            get_fence_status: unsafe { load_raw_proc(d, c"vkGetFenceStatus")? },
            create_semaphore: unsafe { load_raw_proc(d, c"vkCreateSemaphore")? },
            device_idle: core.device_wait_idle,
            destroy_device: unsafe { load_raw_proc(d, c"vkDestroyDevice")? },
            core,
        })
    }
}
