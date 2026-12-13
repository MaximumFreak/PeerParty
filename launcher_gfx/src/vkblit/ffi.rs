//! Raw Vulkan FFI types, loader bindings, format constants, and helper macros.
//!
//! Shared Vulkan constants and compact `usize`-handle `#[repr(C)]` structs live in
//! `peerparty_protocol::vk_ffi` and are re-exported here.

use std::ffi::{CStr, c_char, c_void};

use peerparty_protocol::frame_ring::COLOR_SPACE_HDR10;
use peerparty_protocol::session::PaneRect;
pub use peerparty_protocol::vk_ffi::raw::{AllocInfo, ImageBarrier, SubmitInfo};
pub(super) use peerparty_protocol::vk_ffi::raw::{
    BlendState, BufferInfo, DescPoolInfo, DynamicState, FramebufferInfo, ImageDesc, ImageInfo,
    InputAssembly, MemAlloc, Multisample, PipelineLayoutInfo, Raster, SamplerInfo, SetAllocInfo,
    ShaderInfo, StageInfo, ViewInfo, ViewportState,
};
use peerparty_protocol::vk_ffi::{
    VK_ACCESS_SHADER_READ_BIT, VK_IMAGE_ASPECT_COLOR_BIT, VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
};
pub(super) use peerparty_protocol::vk_ffi::{
    VK_FORMAT_A2B10G10R10_UNORM_PACK32 as A2B10G10R10_UNORM,
    VK_FORMAT_R8G8B8A8_UNORM as R8G8B8A8_UNORM,
    VK_FORMAT_R16G16B16A16_SFLOAT as R16G16B16A16_SFLOAT, VK_FORMAT_R32G32_SFLOAT as R32G32_SFLOAT,
    VK_IMAGE_LAYOUT_GENERAL as GENERAL, VK_QUEUE_FAMILY_EXTERNAL,
    VK_QUEUE_FAMILY_IGNORED as IGNORED,
};
pub use peerparty_protocol::vk_ffi::{
    VK_FORMAT_B8G8R8A8_UNORM as B8G8R8A8_UNORM,
    VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL as COLOR_ATTACHMENT,
    VK_IMAGE_LAYOUT_PRESENT_SRC_KHR as PRESENT_SRC,
    VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL as SHADER_READ,
    VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL as TRANSFER_DST,
    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL as TRANSFER_SRC, VK_IMAGE_LAYOUT_UNDEFINED as UNDEFINED,
};

pub type Pfn = usize;

/// Frames in flight: 2 allows CPU staging + command recording of frame N+1 to overlap
/// GPU upload + shading + presentation of frame N without adding display latency.
pub const FRAMES: usize = 2;
/// Maximum simultaneous sampled-image descriptor sets (panes + DMA-BUF slots + overlay).
pub(super) const MAX_DESC_SETS: u32 = 64;

/// The functions used, looked up through `vkGetInstanceProcAddr` / `vkGetDeviceProcAddr`.
pub struct Vk {
    pub gipa: unsafe extern "system" fn(usize, *const c_char) -> Pfn,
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
            gipa: unsafe {
                std::mem::transmute::<Pfn, unsafe extern "system" fn(usize, *const c_char) -> Pfn>(
                    gipa,
                )
            },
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
pub(super) struct BufferImageCopy {
    pub(super) offset: u64,
    pub(super) row_length: u32,
    pub(super) image_height: u32,
    pub(super) sub: [u32; 4],
    pub(super) offset3: [i32; 3],
    pub(super) extent: [u32; 3],
}

#[repr(C)]
pub(super) struct Binding {
    pub(super) binding: u32,
    pub(super) desc_type: u32,
    pub(super) count: u32,
    pub(super) stages: u32,
    pub(super) samplers: usize,
}

#[repr(C)]
pub(super) struct SetLayoutInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) count: u32,
    pub(super) bindings: *const Binding,
}

#[repr(C)]
pub(super) struct WriteSet {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) set: u64,
    pub(super) binding: u32,
    pub(super) elem: u32,
    pub(super) count: u32,
    pub(super) desc_type: u32,
    pub(super) image: *const ImageDesc,
    pub(super) buffer: usize,
    pub(super) texel: usize,
}

#[repr(C)]
pub(super) struct VertexBinding {
    pub(super) binding: u32,
    pub(super) stride: u32,
    pub(super) input_rate: u32,
}

#[repr(C)]
pub(super) struct VertexAttribute {
    pub(super) location: u32,
    pub(super) binding: u32,
    pub(super) format: u32,
    pub(super) offset: u32,
}

#[repr(C)]
pub(super) struct VertexInput {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) binding_count: u32,
    pub(super) bindings: usize,
    pub(super) attribute_count: u32,
    pub(super) attributes: usize,
}

#[repr(C)]
pub(super) struct PipelineInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) stage_count: u32,
    pub(super) stages: *const StageInfo,
    pub(super) vertex: *const VertexInput,
    pub(super) assembly: *const InputAssembly,
    pub(super) tess: usize,
    pub(super) viewport: *const ViewportState,
    pub(super) raster: *const Raster,
    pub(super) multi: *const Multisample,
    pub(super) depth: usize,
    pub(super) blend: *const BlendState,
    pub(super) dynamic: *const DynamicState,
    pub(super) layout: u64,
    pub(super) pass: u64,
    pub(super) subpass: u32,
    pub(super) base: u64,
    pub(super) base_index: i32,
}

#[repr(C)]
pub(super) struct Subpass {
    pub(super) flags: u32,
    pub(super) bind_point: u32,
    pub(super) input_count: u32,
    pub(super) inputs: usize,
    pub(super) color_count: u32,
    pub(super) colors: *const [u32; 2],
    pub(super) resolve: usize,
    pub(super) depth: usize,
    pub(super) preserve_count: u32,
    pub(super) preserve: usize,
}

#[repr(C)]
pub(super) struct RenderPassInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) attachment_count: u32,
    pub(super) attachments: *const [u32; 9],
    pub(super) subpass_count: u32,
    pub(super) subpasses: *const Subpass,
    pub(super) dep_count: u32,
    pub(super) deps: usize,
}

#[repr(C)]
pub(super) struct PassBegin {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) pass: u64,
    pub(super) framebuffer: u64,
    pub(super) area: [u32; 4],
    pub(super) clear_count: u32,
    pub(super) clears: *const [f32; 4],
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
    pub(super) create_view:
        unsafe extern "system" fn(usize, *const ViewInfo, usize, *mut u64) -> i32,
    pub(super) destroy_view: unsafe extern "system" fn(usize, u64, usize),
    pub(super) create_sampler:
        unsafe extern "system" fn(usize, *const SamplerInfo, usize, *mut u64) -> i32,
    pub(super) destroy_sampler: unsafe extern "system" fn(usize, u64, usize),
    pub(super) create_set_layout:
        unsafe extern "system" fn(usize, *const SetLayoutInfo, usize, *mut u64) -> i32,
    pub(super) destroy_set_layout: unsafe extern "system" fn(usize, u64, usize),
    pub(super) create_desc_pool:
        unsafe extern "system" fn(usize, *const DescPoolInfo, usize, *mut u64) -> i32,
    pub(super) destroy_desc_pool: unsafe extern "system" fn(usize, u64, usize),
    pub(super) alloc_sets: unsafe extern "system" fn(usize, *const SetAllocInfo, *mut u64) -> i32,
    pub(super) free_sets: unsafe extern "system" fn(usize, u64, u32, *const u64) -> i32,
    pub(super) update_sets: unsafe extern "system" fn(usize, u32, *const WriteSet, u32, usize),
    pub(super) create_pipeline_layout:
        unsafe extern "system" fn(usize, *const PipelineLayoutInfo, usize, *mut u64) -> i32,
    pub(super) destroy_pipeline_layout: unsafe extern "system" fn(usize, u64, usize),
    pub(super) create_shader:
        unsafe extern "system" fn(usize, *const ShaderInfo, usize, *mut u64) -> i32,
    pub(super) destroy_shader: unsafe extern "system" fn(usize, u64, usize),
    pub(super) create_render_pass:
        unsafe extern "system" fn(usize, *const RenderPassInfo, usize, *mut u64) -> i32,
    pub(super) destroy_render_pass: unsafe extern "system" fn(usize, u64, usize),
    pub(super) create_pipelines:
        unsafe extern "system" fn(usize, u64, u32, *const PipelineInfo, usize, *mut u64) -> i32,
    pub(super) destroy_pipeline: unsafe extern "system" fn(usize, u64, usize),
    pub(super) create_framebuffer:
        unsafe extern "system" fn(usize, *const FramebufferInfo, usize, *mut u64) -> i32,
    pub(super) destroy_framebuffer: unsafe extern "system" fn(usize, u64, usize),
    pub(super) begin_pass: unsafe extern "system" fn(usize, *const PassBegin, u32),
    pub(super) end_pass: unsafe extern "system" fn(usize),
    pub(super) bind_pipeline: unsafe extern "system" fn(usize, u32, u64),
    pub(super) bind_sets:
        unsafe extern "system" fn(usize, u32, u64, u32, u32, *const u64, u32, usize),
    pub(super) push: unsafe extern "system" fn(usize, u64, u32, u32, u32, *const Push),
    pub(super) push_raw: unsafe extern "system" fn(usize, u64, u32, u32, u32, *const c_void),
    pub(super) set_viewport: unsafe extern "system" fn(usize, u32, u32, *const [f32; 6]),
    pub(super) set_scissor: unsafe extern "system" fn(usize, u32, u32, *const [u32; 4]),
    pub(super) draw: unsafe extern "system" fn(usize, u32, u32, u32, u32),
    pub(super) bind_vertex_buffers:
        unsafe extern "system" fn(usize, u32, u32, *const u64, *const u64),
    pub(super) bind_index_buffer: unsafe extern "system" fn(usize, u64, u64, u32),
    pub(super) draw_indexed: unsafe extern "system" fn(usize, u32, u32, u32, i32, u32),
}

/// The device-level functions the blits use.
pub struct DeviceFns {
    pub create_pool: unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_pool: unsafe extern "system" fn(usize, u64, usize),
    pub alloc_cmd: unsafe extern "system" fn(usize, *const AllocInfo, *mut usize) -> i32,
    pub begin: unsafe extern "system" fn(usize, *const [usize; 4]) -> i32,
    pub end: unsafe extern "system" fn(usize) -> i32,
    pub reset_cmd: unsafe extern "system" fn(usize, u32) -> i32,
    pub barrier: unsafe extern "system" fn(
        usize,
        u32,
        u32,
        u32,
        u32,
        usize,
        u32,
        usize,
        u32,
        *const ImageBarrier,
    ),
    pub(super) copy_to_image:
        unsafe extern "system" fn(usize, u64, u64, u32, u32, *const BufferImageCopy),
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) copy_to_buffer:
        unsafe extern "system" fn(usize, u64, u32, u64, u32, *const BufferImageCopy),
    pub(super) blit:
        unsafe extern "system" fn(usize, u64, u32, u64, u32, u32, *const [i32; 20], u32),
    pub(super) clear:
        unsafe extern "system" fn(usize, u64, u32, *const [f32; 4], u32, *const [u32; 5]),
    pub submit: unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32,
    pub create_fence: unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_fence: unsafe extern "system" fn(usize, u64, usize),
    pub get_fence_status: unsafe extern "system" fn(usize, u64) -> i32,
    pub wait_fences: unsafe extern "system" fn(usize, u32, *const u64, u32, u64) -> i32,
    pub reset_fences: unsafe extern "system" fn(usize, u32, *const u64) -> i32,
    pub create_semaphore:
        unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_semaphore: unsafe extern "system" fn(usize, u64, usize),
    pub(super) create_image:
        unsafe extern "system" fn(usize, *const ImageInfo, usize, *mut u64) -> i32,
    pub(super) destroy_image: unsafe extern "system" fn(usize, u64, usize),
    pub(super) image_reqs: unsafe extern "system" fn(usize, u64, *mut [u64; 3]),
    pub(super) bind_image: unsafe extern "system" fn(usize, u64, u64, u64) -> i32,
    pub(super) create_buffer:
        unsafe extern "system" fn(usize, *const BufferInfo, usize, *mut u64) -> i32,
    pub(super) destroy_buffer: unsafe extern "system" fn(usize, u64, usize),
    pub(super) buffer_reqs: unsafe extern "system" fn(usize, u64, *mut [u64; 3]),
    pub(super) bind_buffer: unsafe extern "system" fn(usize, u64, u64, u64) -> i32,
    pub(super) alloc_mem: unsafe extern "system" fn(usize, *const MemAlloc, usize, *mut u64) -> i32,
    pub(super) free_mem: unsafe extern "system" fn(usize, u64, usize),
    pub(super) map: unsafe extern "system" fn(usize, u64, u64, u64, u32, *mut *mut u8) -> i32,
    pub device_idle: unsafe extern "system" fn(usize) -> i32,
    pub destroy_device: unsafe extern "system" fn(usize, usize),
}

#[repr(C)]
pub(super) struct AppInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) name: *const c_char,
    pub(super) version: u32,
    pub(super) engine: *const c_char,
    pub(super) engine_version: u32,
    pub(super) api: u32,
}

#[repr(C)]
pub(super) struct InstanceInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) app: *const AppInfo,
    pub(super) layer_count: u32,
    pub(super) layers: usize,
    pub(super) ext_count: u32,
    pub(super) exts: *const *const c_char,
}

#[repr(C)]
pub(super) struct QueueInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) family: u32,
    pub(super) count: u32,
    pub(super) priorities: *const f32,
}

#[repr(C)]
pub(super) struct DeviceInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) flags: u32,
    pub(super) queue_count: u32,
    pub(super) queues: *const QueueInfo,
    pub(super) layer_count: u32,
    pub(super) layers: usize,
    pub(super) ext_count: u32,
    pub(super) exts: *const *const c_char,
    pub(super) features: usize,
}
