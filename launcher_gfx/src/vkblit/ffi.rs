//! Raw Vulkan FFI types, loader bindings, format constants, and helper macros.
//!
//! Shared Vulkan constants and compact `usize`-handle `#[repr(C)]` structs live in
//! `peerparty_vk_proto::vk_ffi` and are re-exported here.

use std::ffi::{CStr, c_void};

use peerparty_protocol::frame_ring::COLOR_SPACE_HDR10;
use peerparty_protocol::session::PaneRect;
pub use peerparty_vk_proto::vk_ffi::raw::{AllocInfo, ImageBarrier, Pfn, SubmitInfo};
pub(super) use peerparty_vk_proto::vk_ffi::raw::{
    AppInfo, BlendState, BufferImageCopy, BufferInfo, DescPoolInfo, DeviceInfo, DynamicState,
    FramebufferInfo, ImageDesc, ImageInfo, InputAssembly, InstanceInfo, MemAlloc, Multisample,
    PassBegin, PfnAllocCmdBuffers, PfnAllocDescSets, PfnAllocateMemory, PfnBindMemory,
    PfnCmdBeginRenderPass, PfnCmdBindDescSets, PfnCmdBindIndexBuffer, PfnCmdBindPipeline,
    PfnCmdBindVertexBuffers, PfnCmdCopyBufferToImage, PfnCmdCopyImageToBuffer, PfnCmdDraw,
    PfnCmdDrawIndexed, PfnCmdEndRenderPass, PfnCmdPipelineBarrier, PfnCmdSetScissor,
    PfnCmdSetViewport, PfnCreateBuffer, PfnCreateDescPool, PfnCreateFramebuffer,
    PfnCreateGraphicsPipelines, PfnCreateImage, PfnCreateImageView, PfnCreatePipelineLayout,
    PfnCreateRenderPass, PfnCreateSampler, PfnCreateSetLayout, PfnCreateShaderModule,
    PfnDestroyDevice, PfnDestroyHandle, PfnDeviceWaitIdle, PfnEndCmdBuffer, PfnFreeDescSets,
    PfnGetFenceStatus, PfnGetMemReqs, PfnGetProcAddr, PfnMapMemory, PfnQueueSubmit,
    PfnResetCmdBuffer, PfnResetFences, PfnUpdateDescSets, PfnWaitForFences, PipelineInfo,
    PipelineLayoutInfo, QueueInfo, Raster, RenderPassInfo, SamplerInfo, SetAllocInfo,
    SetLayoutBinding as Binding, SetLayoutInfo, ShaderInfo, StageInfo, Subpass, VertexAttribute,
    VertexBinding, VertexInput, ViewInfo, ViewportState, WriteSet,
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
            let f = unsafe { GetProcAddress(h, c"vkGetInstanceProcAddr".as_ptr().cast()) }?;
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

/// Default CAS sharpening strength when a pane is scaled up and Sharp upscaling is on
/// (matches `gpu/display.rs` on Windows).
pub const CAS_STRENGTH: f32 = 0.6;

/// Returns the CAS sharpening strength (`0.0` or `CAS_STRENGTH`) for a pane with source
/// UV crop `uv`, source texture dimensions `src_size`, destination pixel rect `dest`,
/// `sharpen_on` toggle, and quarter-turn `rotation`. Activates only when enabled AND
/// strictly upscaling (`dest > effective source`).
pub fn cas_strength_for_pane(
    uv: [f32; 4],
    src_size: (u32, u32),
    dest: PaneRect,
    sharpen_on: bool,
    rotation: u8,
) -> f32 {
    if !sharpen_on || src_size.0 == 0 || src_size.1 == 0 {
        return 0.0;
    }
    let rot = rotation & 3;
    let uv_w = (uv[2] - uv[0]).abs();
    let uv_h = (uv[3] - uv[1]).abs();
    let eff_w = (src_size.0 as f32 * uv_w).round() as u32;
    let eff_h = (src_size.1 as f32 * uv_h).round() as u32;
    let (cmp_w, cmp_h) = if rot % 2 == 1 {
        (eff_h, eff_w)
    } else {
        (eff_w, eff_h)
    };
    if dest.width > cmp_w || dest.height > cmp_h {
        CAS_STRENGTH
    } else {
        0.0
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
    match dxgi {
        87 | 91 | 88 | 93 => Some((B8G8R8A8_UNORM, 4, 0)),
        28 | 29 => Some((R8G8B8A8_UNORM, 4, 0)),
        24 => Some((
            A2B10G10R10_UNORM,
            4,
            if color_space == COLOR_SPACE_HDR10 {
                2
            } else {
                0
            },
        )),
        10 => Some((R16G16B16A16_SFLOAT, 8, 1)),
        _ => None,
    }
}

/// Graphics pipeline functions (optional: only required for the full-GPU shader compositor).
pub(super) struct GfxFns {
    pub(super) create_view: PfnCreateImageView,
    pub(super) destroy_view: PfnDestroyHandle,
    pub(super) create_sampler: PfnCreateSampler,
    pub(super) destroy_sampler: PfnDestroyHandle,
    pub(super) create_set_layout: PfnCreateSetLayout,
    pub(super) destroy_set_layout: PfnDestroyHandle,
    pub(super) create_desc_pool: PfnCreateDescPool,
    pub(super) destroy_desc_pool: PfnDestroyHandle,
    pub(super) alloc_sets: PfnAllocDescSets,
    pub(super) free_sets: PfnFreeDescSets,
    pub(super) update_sets: PfnUpdateDescSets,
    pub(super) create_pipeline_layout: PfnCreatePipelineLayout,
    pub(super) destroy_pipeline_layout: PfnDestroyHandle,
    pub(super) create_shader: PfnCreateShaderModule,
    pub(super) destroy_shader: PfnDestroyHandle,
    pub(super) create_render_pass: PfnCreateRenderPass,
    pub(super) destroy_render_pass: PfnDestroyHandle,
    pub(super) create_pipelines: PfnCreateGraphicsPipelines,
    pub(super) destroy_pipeline: PfnDestroyHandle,
    pub(super) create_framebuffer: PfnCreateFramebuffer,
    pub(super) destroy_framebuffer: PfnDestroyHandle,
    pub(super) begin_pass: PfnCmdBeginRenderPass,
    pub(super) end_pass: PfnCmdEndRenderPass,
    pub(super) bind_pipeline: PfnCmdBindPipeline,
    pub(super) bind_sets: PfnCmdBindDescSets,
    pub(super) push: unsafe extern "system" fn(usize, u64, u32, u32, u32, *const Push),
    pub(super) push_raw: unsafe extern "system" fn(usize, u64, u32, u32, u32, *const c_void),
    pub(super) set_viewport: PfnCmdSetViewport,
    pub(super) set_scissor: PfnCmdSetScissor,
    pub(super) draw: PfnCmdDraw,
    pub(super) bind_vertex_buffers: PfnCmdBindVertexBuffers,
    pub(super) bind_index_buffer: PfnCmdBindIndexBuffer,
    pub(super) draw_indexed: PfnCmdDrawIndexed,
}

/// The device-level functions the blits use.
pub struct DeviceFns {
    pub create_pool: unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_pool: PfnDestroyHandle,
    pub alloc_cmd: PfnAllocCmdBuffers,
    pub begin: unsafe extern "system" fn(usize, *const [usize; 4]) -> i32,
    pub end: PfnEndCmdBuffer,
    pub reset_cmd: PfnResetCmdBuffer,
    pub barrier: PfnCmdPipelineBarrier,
    pub(super) copy_to_image: PfnCmdCopyBufferToImage,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) copy_to_buffer: PfnCmdCopyImageToBuffer,
    pub(super) blit:
        unsafe extern "system" fn(usize, u64, u32, u64, u32, u32, *const [i32; 20], u32),
    pub(super) clear:
        unsafe extern "system" fn(usize, u64, u32, *const [f32; 4], u32, *const [u32; 5]),
    pub submit: PfnQueueSubmit,
    pub create_fence: unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_fence: PfnDestroyHandle,
    pub get_fence_status: PfnGetFenceStatus,
    pub wait_fences: PfnWaitForFences,
    pub reset_fences: PfnResetFences,
    pub create_semaphore:
        unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_semaphore: PfnDestroyHandle,
    pub(super) create_image: PfnCreateImage,
    pub(super) destroy_image: PfnDestroyHandle,
    pub(super) image_reqs: PfnGetMemReqs,
    pub(super) bind_image: PfnBindMemory,
    pub(super) create_buffer: PfnCreateBuffer,
    pub(super) destroy_buffer: PfnDestroyHandle,
    pub(super) buffer_reqs: PfnGetMemReqs,
    pub(super) bind_buffer: PfnBindMemory,
    pub(super) alloc_mem: PfnAllocateMemory,
    pub(super) free_mem: PfnDestroyHandle,
    pub(super) map: PfnMapMemory,
    pub device_idle: PfnDeviceWaitIdle,
    pub destroy_device: PfnDestroyDevice,
}
