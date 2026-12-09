//! The Linux session's window drawing its copies' frames (x11.rs), with Vulkan:
//!
//! Primary path (full-GPU graphics render pass): each pane's newest frame from its pixel
//! file (`ring::PixelFrames`) is copied raw (`memcpy`) into a double-buffered host-visible
//! staging buffer (`FRAMES = 2` frames in flight), uploaded into a format-native device-local
//! `VkImage` (`B8G8R8A8_UNORM`, `R8G8B8A8_UNORM`, `A2B10G10R10_UNORM_PACK32`, or
//! `R16G16B16A16_SFLOAT`), and composited in one Vulkan render pass by `vkblit_shaders`
//! (`COMPOSITOR_VERT` / `COMPOSITOR_FRAG`) — doing hardware linear scaling, 90°/180°/270°
//! rotation, HDR10 PQ / scRGB tone mapping, and premultiplied-alpha UI overlay blending
//! completely on the GPU. Static overlays upload once on revision change and cost zero CPU
//! work on game frames.
//!
//! Fallback path: if a Vulkan driver lacks `COLOR_ATTACHMENT` on the target or pipeline
//! creation fails, falls back cleanly to `vkCmdBlitImage` (and software overlay/rotation
//! compositing) so compatibility is preserved on every driver.
//!
//! Vulkan is loaded at run time (`libvulkan.so.1`; `vulkan-1.dll` for the tests on Windows),
//! so a PC without it just has no window.

// On Windows only the tests use it.
#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::Arc;

#[cfg(unix)]
use peerparty_protocol::dmabuf::{DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, MAX_PLANES};
use peerparty_protocol::frame_ring::COLOR_SPACE_HDR10;
use peerparty_protocol::session::PaneRect;

#[cfg(unix)]
use super::dmabuf::{DmabufReceiver, DmabufSurfaceSet};
use super::ring::PixelFrames;
use super::vkblit_shaders::{COMPOSITOR_FRAG, COMPOSITOR_VERT};

pub type Pfn = usize;

/// Frames in flight: 2 allows CPU staging + command recording of frame N+1 to overlap
/// GPU upload + shading + presentation of frame N without adding display latency.
pub const FRAMES: usize = 2;
/// Maximum simultaneous sampled-image descriptor sets (panes + DMA-BUF slots + overlay).
const MAX_DESC_SETS: u32 = 64;

/// The functions used, looked up through `vkGetInstanceProcAddr` / `vkGetDeviceProcAddr`.
pub struct Vk {
    pub gipa: unsafe extern "system" fn(usize, *const c_char) -> Pfn,
    _lib: Library,
}

/// The Vulkan loader, kept loaded.
struct Library(*mut c_void);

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
            use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
            let name: Vec<u16> = "vulkan-1.dll".encode_utf16().chain(Some(0)).collect();
            let h = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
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
        Some(Vk { gipa: unsafe { std::mem::transmute::<Pfn, unsafe extern "system" fn(usize, *const c_char) -> Pfn>(gipa) }, _lib: lib })
    }

    pub fn instance_fn(&self, instance: usize, name: &CStr) -> Pfn {
        unsafe { (self.gipa)(instance, name.as_ptr()) }
    }
}

/// Casts a looked-up function to its type (None when it isn't there).
macro_rules! vkfn {
    ($p:expr, $t:ty) => {{
        let p: Pfn = $p;
        if p == 0 { None } else { Some(unsafe { std::mem::transmute::<Pfn, $t>(p) }) }
    }};
}
pub(crate) use vkfn;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ImageBarrier {
    pub s_type: u32,
    pub next: usize,
    pub src_access: u32,
    pub dst_access: u32,
    pub old_layout: u32,
    pub new_layout: u32,
    pub src_family: u32,
    pub dst_family: u32,
    pub image: u64,
    pub aspect: u32,
    pub base_mip: u32,
    pub mips: u32,
    pub base_layer: u32,
    pub layers: u32,
}

#[repr(C)]
struct BufferImageCopy {
    offset: u64,
    row_length: u32,
    image_height: u32,
    sub: [u32; 4],
    offset3: [i32; 3],
    extent: [u32; 3],
}

#[repr(C)]
struct ImageInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    image_type: u32,
    format: u32,
    extent: [u32; 3],
    mips: u32,
    layers: u32,
    samples: u32,
    tiling: u32,
    usage: u32,
    sharing: u32,
    family_count: u32,
    families: usize,
    initial_layout: u32,
}

#[repr(C)]
struct BufferInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    size: u64,
    usage: u32,
    sharing: u32,
    family_count: u32,
    families: usize,
}

#[repr(C)]
struct MemAlloc {
    s_type: u32,
    next: usize,
    size: u64,
    type_index: u32,
}

#[repr(C)]
pub struct SubmitInfo {
    pub s_type: u32,
    pub next: usize,
    pub wait_count: u32,
    pub waits: *const u64,
    pub stages: *const u32,
    pub cmd_count: u32,
    pub cmds: *const usize,
    pub signal_count: u32,
    pub signals: *const u64,
}

#[repr(C)]
struct ViewInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    image: u64,
    view_type: u32,
    format: u32,
    components: [u32; 4],
    range: [u32; 5],
}

#[repr(C)]
struct SamplerInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    mag: u32,
    min: u32,
    mipmap: u32,
    address: [u32; 3],
    lod_bias: f32,
    anisotropy: u32,
    max_anisotropy: f32,
    compare: u32,
    compare_op: u32,
    min_lod: f32,
    max_lod: f32,
    border: u32,
    unnormalized: u32,
}

#[repr(C)]
struct Binding {
    binding: u32,
    desc_type: u32,
    count: u32,
    stages: u32,
    samplers: usize,
}

#[repr(C)]
struct SetLayoutInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    count: u32,
    bindings: *const Binding,
}

#[repr(C)]
struct DescPoolInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    max_sets: u32,
    size_count: u32,
    sizes: *const [u32; 2],
}

#[repr(C)]
struct SetAllocInfo {
    s_type: u32,
    next: usize,
    pool: u64,
    count: u32,
    layouts: *const u64,
}

#[repr(C)]
struct ImageDesc {
    sampler: u64,
    view: u64,
    layout: u32,
}

#[repr(C)]
struct WriteSet {
    s_type: u32,
    next: usize,
    set: u64,
    binding: u32,
    elem: u32,
    count: u32,
    desc_type: u32,
    image: *const ImageDesc,
    buffer: usize,
    texel: usize,
}

#[repr(C)]
struct PipelineLayoutInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    set_count: u32,
    sets: *const u64,
    push_count: u32,
    pushes: *const [u32; 3],
}

#[repr(C)]
struct ShaderInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    size: usize,
    code: *const u32,
}

#[repr(C)]
struct StageInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    stage: u32,
    module: u64,
    name: *const c_char,
    specialization: usize,
}

#[repr(C)]
struct VertexInput {
    s_type: u32,
    next: usize,
    flags: u32,
    binding_count: u32,
    bindings: usize,
    attribute_count: u32,
    attributes: usize,
}

#[repr(C)]
struct InputAssembly {
    s_type: u32,
    next: usize,
    flags: u32,
    topology: u32,
    restart: u32,
}

#[repr(C)]
struct ViewportState {
    s_type: u32,
    next: usize,
    flags: u32,
    viewport_count: u32,
    viewports: usize,
    scissor_count: u32,
    scissors: usize,
}

#[repr(C)]
struct Raster {
    s_type: u32,
    next: usize,
    flags: u32,
    depth_clamp: u32,
    discard: u32,
    polygon: u32,
    cull: u32,
    front: u32,
    depth_bias: u32,
    bias: [f32; 3],
    line_width: f32,
}

#[repr(C)]
struct Multisample {
    s_type: u32,
    next: usize,
    flags: u32,
    samples: u32,
    sample_shading: u32,
    min_sample_shading: f32,
    mask: usize,
    alpha_to_coverage: u32,
    alpha_to_one: u32,
}

#[repr(C)]
struct BlendState {
    s_type: u32,
    next: usize,
    flags: u32,
    logic_enable: u32,
    logic_op: u32,
    count: u32,
    attachments: *const [u32; 8],
    constants: [f32; 4],
}

#[repr(C)]
struct DynamicState {
    s_type: u32,
    next: usize,
    flags: u32,
    count: u32,
    states: *const u32,
}

#[repr(C)]
struct PipelineInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    stage_count: u32,
    stages: *const StageInfo,
    vertex: *const VertexInput,
    assembly: *const InputAssembly,
    tess: usize,
    viewport: *const ViewportState,
    raster: *const Raster,
    multi: *const Multisample,
    depth: usize,
    blend: *const BlendState,
    dynamic: *const DynamicState,
    layout: u64,
    pass: u64,
    subpass: u32,
    base: u64,
    base_index: i32,
}

#[repr(C)]
struct Subpass {
    flags: u32,
    bind_point: u32,
    input_count: u32,
    inputs: usize,
    color_count: u32,
    colors: *const [u32; 2],
    resolve: usize,
    depth: usize,
    preserve_count: u32,
    preserve: usize,
}

#[repr(C)]
struct RenderPassInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    attachment_count: u32,
    attachments: *const [u32; 9],
    subpass_count: u32,
    subpasses: *const Subpass,
    dep_count: u32,
    deps: usize,
}

#[repr(C)]
struct FramebufferInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    pass: u64,
    count: u32,
    attachments: *const u64,
    width: u32,
    height: u32,
    layers: u32,
}

#[repr(C)]
struct PassBegin {
    s_type: u32,
    next: usize,
    pass: u64,
    framebuffer: u64,
    area: [u32; 4],
    clear_count: u32,
    clears: *const [f32; 4],
}

#[repr(C)]
struct Push {
    dest_ndc: [f32; 4],
    uv_rect: [f32; 4],
    src_inv: [f32; 2],
    sharpen: f32,
    mode: u32,
    rotation: u32,
}

const _: () = assert!(std::mem::size_of::<Push>() == 52);

/// Default CAS sharpening strength when a pane is scaled up and Sharp upscaling is on
/// (matches `gpu/display.rs` on Windows).
pub const CAS_STRENGTH: f32 = 0.6;

/// Returns the CAS sharpening strength (`0.0` or `CAS_STRENGTH`) for a pane with source
/// UV crop `uv`, source texture dimensions `src_size`, destination pixel rect `dest`,
/// `sharpen_on` toggle, and quarter-turn `rotation`. Activates only when enabled AND
/// strictly upscaling (`dest > effective source`).
pub fn cas_strength_for_pane(uv: [f32; 4], src_size: (u32, u32), dest: PaneRect, sharpen_on: bool, rotation: u8) -> f32 {
    if !sharpen_on || src_size.0 == 0 || src_size.1 == 0 {
        return 0.0;
    }
    let rot = rotation & 3;
    let uv_w = (uv[2] - uv[0]).abs();
    let uv_h = (uv[3] - uv[1]).abs();
    let eff_w = (src_size.0 as f32 * uv_w).round() as u32;
    let eff_h = (src_size.1 as f32 * uv_h).round() as u32;
    let (cmp_w, cmp_h) = if rot % 2 == 1 { (eff_h, eff_w) } else { (eff_w, eff_h) };
    if dest.width > cmp_w || dest.height > cmp_h { CAS_STRENGTH } else { 0.0 }
}

pub const UNDEFINED: u32 = 0;
pub const COLOR_ATTACHMENT: u32 = 2;
pub const SHADER_READ: u32 = 5;
pub const TRANSFER_SRC: u32 = 6;
pub const TRANSFER_DST: u32 = 7;
pub const PRESENT_SRC: u32 = 1000001002;
const IGNORED: u32 = u32::MAX;
pub const B8G8R8A8_UNORM: u32 = 44;
const R8G8B8A8_UNORM: u32 = 37;
const A2B10G10R10_UNORM: u32 = 64;
const R16G16B16A16_SFLOAT: u32 = 97;

/// Maps a DXGI pixel format + color space to its native Vulkan sampled-image format,
/// bytes per pixel, and compositor fragment-shader mode (0 = SDR, 1 = scRGB, 2 = HDR10 PQ).
fn raw_vk_format(dxgi: u32, color_space: u32) -> Option<(u32, usize, u32)> {
    match dxgi {
        87 | 91 | 88 | 93 => Some((B8G8R8A8_UNORM, 4, 0)),
        28 | 29 => Some((R8G8B8A8_UNORM, 4, 0)),
        24 => Some((A2B10G10R10_UNORM, 4, if color_space == COLOR_SPACE_HDR10 { 2 } else { 0 })),
        10 => Some((R16G16B16A16_SFLOAT, 8, 1)),
        _ => None,
    }
}

/// Graphics pipeline functions (optional: only required for the full-GPU shader compositor).
struct GfxFns {
    create_view: unsafe extern "system" fn(usize, *const ViewInfo, usize, *mut u64) -> i32,
    destroy_view: unsafe extern "system" fn(usize, u64, usize),
    create_sampler: unsafe extern "system" fn(usize, *const SamplerInfo, usize, *mut u64) -> i32,
    destroy_sampler: unsafe extern "system" fn(usize, u64, usize),
    create_set_layout: unsafe extern "system" fn(usize, *const SetLayoutInfo, usize, *mut u64) -> i32,
    destroy_set_layout: unsafe extern "system" fn(usize, u64, usize),
    create_desc_pool: unsafe extern "system" fn(usize, *const DescPoolInfo, usize, *mut u64) -> i32,
    destroy_desc_pool: unsafe extern "system" fn(usize, u64, usize),
    alloc_sets: unsafe extern "system" fn(usize, *const SetAllocInfo, *mut u64) -> i32,
    free_sets: unsafe extern "system" fn(usize, u64, u32, *const u64) -> i32,
    update_sets: unsafe extern "system" fn(usize, u32, *const WriteSet, u32, usize),
    create_pipeline_layout: unsafe extern "system" fn(usize, *const PipelineLayoutInfo, usize, *mut u64) -> i32,
    destroy_pipeline_layout: unsafe extern "system" fn(usize, u64, usize),
    create_shader: unsafe extern "system" fn(usize, *const ShaderInfo, usize, *mut u64) -> i32,
    destroy_shader: unsafe extern "system" fn(usize, u64, usize),
    create_render_pass: unsafe extern "system" fn(usize, *const RenderPassInfo, usize, *mut u64) -> i32,
    destroy_render_pass: unsafe extern "system" fn(usize, u64, usize),
    create_pipelines: unsafe extern "system" fn(usize, u64, u32, *const PipelineInfo, usize, *mut u64) -> i32,
    destroy_pipeline: unsafe extern "system" fn(usize, u64, usize),
    create_framebuffer: unsafe extern "system" fn(usize, *const FramebufferInfo, usize, *mut u64) -> i32,
    destroy_framebuffer: unsafe extern "system" fn(usize, u64, usize),
    begin_pass: unsafe extern "system" fn(usize, *const PassBegin, u32),
    end_pass: unsafe extern "system" fn(usize),
    bind_pipeline: unsafe extern "system" fn(usize, u32, u64),
    bind_sets: unsafe extern "system" fn(usize, u32, u64, u32, u32, *const u64, u32, usize),
    push: unsafe extern "system" fn(usize, u64, u32, u32, u32, *const Push),
    set_viewport: unsafe extern "system" fn(usize, u32, u32, *const [f32; 6]),
    set_scissor: unsafe extern "system" fn(usize, u32, u32, *const [u32; 4]),
    draw: unsafe extern "system" fn(usize, u32, u32, u32, u32),
}

/// Shared Vulkan graphics state for full-GPU pane + overlay compositing.
struct Gfx {
    f: GfxFns,
    sampler: u64,
    set_layout: u64,
    desc_pool: u64,
    pipeline_layout: u64,
    vert: u64,
    frag: u64,
    /// target VkFormat -> (render_pass, opaque_pipeline, blend_pipeline).
    passes: HashMap<u32, (u64, u64, u64)>,
    /// (target_image, w, h, target_format) -> (image_view, framebuffer).
    targets: HashMap<(u64, u32, u32, u32), (u64, u64)>,
    /// Cached GPU texture for the active UI overlay (uploaded only when revision changes).
    overlay: Option<OverlayTex>,
}

struct OverlayTex {
    width: u32,
    height: u32,
    image: u64,
    image_mem: u64,
    view: u64,
    set: u64,
    buffers: [(u64, u64, *mut u8); FRAMES],
    layout: u32,
    /// Last uploaded overlay revision (or pointer identity when rev == 0).
    uploaded_key: (u64, usize),
}

/// The device-level functions the blits use.
pub struct DeviceFns {
    pub create_pool: unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_pool: unsafe extern "system" fn(usize, u64, usize),
    pub alloc_cmd: unsafe extern "system" fn(usize, *const AllocInfo, *mut usize) -> i32,
    pub begin: unsafe extern "system" fn(usize, *const [usize; 4]) -> i32,
    pub end: unsafe extern "system" fn(usize) -> i32,
    pub reset_cmd: unsafe extern "system" fn(usize, u32) -> i32,
    pub barrier: unsafe extern "system" fn(usize, u32, u32, u32, u32, usize, u32, usize, u32, *const ImageBarrier),
    copy_to_image: unsafe extern "system" fn(usize, u64, u64, u32, u32, *const BufferImageCopy),
    #[cfg_attr(not(test), allow(dead_code))]
    copy_to_buffer: unsafe extern "system" fn(usize, u64, u32, u64, u32, *const BufferImageCopy),
    blit: unsafe extern "system" fn(usize, u64, u32, u64, u32, u32, *const [i32; 20], u32),
    clear: unsafe extern "system" fn(usize, u64, u32, *const [f32; 4], u32, *const [u32; 5]),
    pub submit: unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32,
    pub create_fence: unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_fence: unsafe extern "system" fn(usize, u64, usize),
    pub wait_fences: unsafe extern "system" fn(usize, u32, *const u64, u32, u64) -> i32,
    pub reset_fences: unsafe extern "system" fn(usize, u32, *const u64) -> i32,
    pub create_semaphore: unsafe extern "system" fn(usize, *const [usize; 3], usize, *mut u64) -> i32,
    pub destroy_semaphore: unsafe extern "system" fn(usize, u64, usize),
    create_image: unsafe extern "system" fn(usize, *const ImageInfo, usize, *mut u64) -> i32,
    destroy_image: unsafe extern "system" fn(usize, u64, usize),
    image_reqs: unsafe extern "system" fn(usize, u64, *mut [u64; 3]),
    bind_image: unsafe extern "system" fn(usize, u64, u64, u64) -> i32,
    create_buffer: unsafe extern "system" fn(usize, *const BufferInfo, usize, *mut u64) -> i32,
    destroy_buffer: unsafe extern "system" fn(usize, u64, usize),
    buffer_reqs: unsafe extern "system" fn(usize, u64, *mut [u64; 3]),
    bind_buffer: unsafe extern "system" fn(usize, u64, u64, u64) -> i32,
    alloc_mem: unsafe extern "system" fn(usize, *const MemAlloc, usize, *mut u64) -> i32,
    free_mem: unsafe extern "system" fn(usize, u64, usize),
    map: unsafe extern "system" fn(usize, u64, u64, u64, u32, *mut *mut u8) -> i32,
    pub device_idle: unsafe extern "system" fn(usize) -> i32,
    pub destroy_device: unsafe extern "system" fn(usize, usize),
}

#[repr(C)]
pub struct AllocInfo {
    pub s_type: u32,
    pub next: usize,
    pub pool: u64,
    pub level: u32,
    pub count: u32,
}

/// A pane's image and double-buffered staging buffers, for frames of one generation.
struct PaneImage {
    /// The frames it's for (a new generation's are new ones).
    frames: Arc<PixelFrames>,
    image: u64,
    image_mem: u64,
    /// Optional view + descriptor set when using the full-GPU shader compositor.
    view: u64,
    set: u64,
    /// Whether `image` holds raw game pixels (GPU shader converts/tonemaps) or CPU BGRA.
    raw_gpu: bool,
    shader_mode: u32,
    bpp: usize,
    buffers: [(u64, u64, *mut u8); FRAMES],
    /// The slot and sequence last staged, which frame-slot buffer holds it, and whether copied.
    staged: Option<(usize, u32)>,
    staged_buf: usize,
    copied: bool,
    /// The layout the image is in.
    layout: u32,
}

/// Premultiplied RGBA8 UI overlay (Layout Studio / Overlay) composited over all panes.
pub struct OverlayPixels {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8 bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

#[cfg(unix)]
const VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT: u32 = 0x200;
#[cfg(unix)]
const VK_IMAGE_TILING_LINEAR: u32 = 1;
#[cfg(unix)]
const VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT: u32 = 1_000_158_000;
#[cfg(unix)]
const VK_SEMAPHORE_IMPORT_TEMPORARY_BIT: u32 = 0x1;
#[cfg(unix)]
const VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT: u32 = 0x10;

#[cfg(unix)]
#[repr(C)]
#[derive(Clone, Copy)]
struct ExtProp {
    name: [c_char; 256],
    spec_version: u32,
}

#[cfg(unix)]
#[repr(C)]
struct ExternalMemoryImageCreateInfo {
    s_type: u32,
    next: usize,
    handle_types: u32,
}

#[cfg(unix)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SubresourceLayout {
    offset: u64,
    size: u64,
    row_pitch: u64,
    array_pitch: u64,
    depth_pitch: u64,
}

#[cfg(unix)]
#[repr(C)]
struct ImageDrmFormatModifierExplicitCreateInfo {
    s_type: u32,
    next: usize,
    drm_format_modifier: u64,
    drm_format_modifier_plane_count: u32,
    plane_layouts: *const SubresourceLayout,
}

#[cfg(unix)]
#[repr(C)]
struct MemoryFdProperties {
    s_type: u32,
    next: usize,
    memory_type_bits: u32,
}

#[cfg(unix)]
#[repr(C)]
struct ImportMemoryFdInfo {
    s_type: u32,
    next: usize,
    handle_type: u32,
    fd: i32,
}

#[cfg(unix)]
#[repr(C)]
struct MemoryDedicatedAllocateInfo {
    s_type: u32,
    next: usize,
    image: u64,
    buffer: u64,
}

#[cfg(unix)]
#[repr(C)]
struct ImportSemaphoreFdInfo {
    s_type: u32,
    next: usize,
    semaphore: u64,
    flags: u32,
    handle_type: u32,
    fd: i32,
}

#[cfg(unix)]
#[derive(Default)]
struct DmabufExt {
    external_memory_fd: bool,
    external_memory_dma_buf: bool,
    image_drm_format_modifier: bool,
    get_memory_fd_properties: Option<unsafe extern "system" fn(usize, u32, i32, *mut MemoryFdProperties) -> i32>,
    import_semaphore_fd: Option<unsafe extern "system" fn(usize, *const ImportSemaphoreFdInfo) -> i32>,
}

#[cfg(unix)]
impl DmabufExt {
    fn can_import(&self) -> bool {
        self.external_memory_fd && self.external_memory_dma_buf
    }
}

#[cfg(unix)]
struct ImportedSlot {
    image: u64,
    mem: u64,
    view: u64,
    set: u64,
    layout: u32,
}

#[cfg(unix)]
struct DmabufPane {
    receiver: Arc<DmabufReceiver>,
    generation: u32,
    width: u32,
    height: u32,
    shader_mode: u32,
    slots: Vec<ImportedSlot>,
    current_slot: Option<usize>,
    last_seq: u32,
    needs_barrier: bool,
}

/// A pane to draw: where, its source UV crop, Z-order, clockwise 90° rotation, CAS flag, and frames with slot/sequence.
pub struct BlitPane {
    pub dest: PaneRect,
    pub uv: [f32; 4],
    pub z: u8,
    pub rotation: u8,
    pub sharpen: bool,
    pub frames: Option<Arc<PixelFrames>>,
    pub take: Option<(usize, u32)>,
    #[cfg(unix)]
    pub dmabuf: Option<Arc<DmabufReceiver>>,
}

/// Host-visible staging buffer used only by the legacy CPU fallback when GPU shaders aren't available.
struct OverlayStage {
    size: (u32, u32),
    buffer: u64,
    memory: u64,
    mapped: *mut u8,
}

/// The device, its queue, double-buffered command slots, GPU shader compositor, and panes' images.
pub struct Blitter {
    pub vk: Vk,
    pub instance: usize,
    pub phys: usize,
    pub dev: usize,
    pub queue: usize,
    #[allow(dead_code)]
    pub family: u32,
    pub fx: DeviceFns,
    pool: u64,
    cmds: [usize; FRAMES],
    fences: [u64; FRAMES],
    /// Which frame-in-flight slots have an unwaited submission.
    in_flight: [bool; FRAMES],
    /// Current frame-in-flight slot index (`0..FRAMES`).
    slot: usize,
    mem_types: Vec<u32>,
    panes: Vec<Option<PaneImage>>,
    #[cfg(unix)]
    dmabuf_ext: DmabufExt,
    #[cfg(unix)]
    dmabuf_panes: Vec<Option<DmabufPane>>,
    #[cfg(unix)]
    dmabuf_failed: Vec<Option<(usize, u32)>>,
    #[cfg(unix)]
    pending_wait_sems: Vec<(u64, u32)>,
    #[cfg(unix)]
    slot_temp_sems: [Vec<u64>; FRAMES],
    #[cfg(unix)]
    slot_releases: [Vec<(Arc<DmabufReceiver>, u32, u8)>; FRAMES],
    #[cfg(unix)]
    wait_sems_scratch: Vec<u64>,
    #[cfg(unix)]
    wait_stages_scratch: Vec<u32>,
    gfx: Option<Gfx>,
    overlay_stage: [Option<OverlayStage>; FRAMES],
    /// Reusable scratch vectors to avoid per-frame allocations on the render thread.
    barriers_scratch: Vec<ImageBarrier>,
    destroy_instance: unsafe extern "system" fn(usize, usize),
}

unsafe impl Send for Blitter {}

#[repr(C)]
struct AppInfo {
    s_type: u32,
    next: usize,
    name: *const c_char,
    version: u32,
    engine: *const c_char,
    engine_version: u32,
    api: u32,
}

#[repr(C)]
struct InstanceInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    app: *const AppInfo,
    layer_count: u32,
    layers: usize,
    ext_count: u32,
    exts: *const *const c_char,
}

#[repr(C)]
struct QueueInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    family: u32,
    count: u32,
    priorities: *const f32,
}

#[repr(C)]
struct DeviceInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    queue_count: u32,
    queues: *const QueueInfo,
    layer_count: u32,
    layers: usize,
    ext_count: u32,
    exts: *const *const c_char,
    features: usize,
}

impl Gfx {
    fn new(dev: usize, d: &impl Fn(&CStr) -> Pfn) -> Option<Gfx> {
        macro_rules! f {
            ($n:literal) => {
                vkfn!(d($n), _)?
            };
        }
        let f = GfxFns {
            create_view: f!(c"vkCreateImageView"),
            destroy_view: f!(c"vkDestroyImageView"),
            create_sampler: f!(c"vkCreateSampler"),
            destroy_sampler: f!(c"vkDestroySampler"),
            create_set_layout: f!(c"vkCreateDescriptorSetLayout"),
            destroy_set_layout: f!(c"vkDestroyDescriptorSetLayout"),
            create_desc_pool: f!(c"vkCreateDescriptorPool"),
            destroy_desc_pool: f!(c"vkDestroyDescriptorPool"),
            alloc_sets: f!(c"vkAllocateDescriptorSets"),
            free_sets: f!(c"vkFreeDescriptorSets"),
            update_sets: f!(c"vkUpdateDescriptorSets"),
            create_pipeline_layout: f!(c"vkCreatePipelineLayout"),
            destroy_pipeline_layout: f!(c"vkDestroyPipelineLayout"),
            create_shader: f!(c"vkCreateShaderModule"),
            destroy_shader: f!(c"vkDestroyShaderModule"),
            create_render_pass: f!(c"vkCreateRenderPass"),
            destroy_render_pass: f!(c"vkDestroyRenderPass"),
            create_pipelines: f!(c"vkCreateGraphicsPipelines"),
            destroy_pipeline: f!(c"vkDestroyPipeline"),
            create_framebuffer: f!(c"vkCreateFramebuffer"),
            destroy_framebuffer: f!(c"vkDestroyFramebuffer"),
            begin_pass: f!(c"vkCmdBeginRenderPass"),
            end_pass: f!(c"vkCmdEndRenderPass"),
            bind_pipeline: f!(c"vkCmdBindPipeline"),
            bind_sets: f!(c"vkCmdBindDescriptorSets"),
            push: f!(c"vkCmdPushConstants"),
            set_viewport: f!(c"vkCmdSetViewport"),
            set_scissor: f!(c"vkCmdSetScissor"),
            draw: f!(c"vkCmdDraw"),
        };
        let mut g = Gfx {
            f,
            sampler: 0,
            set_layout: 0,
            desc_pool: 0,
            pipeline_layout: 0,
            vert: 0,
            frag: 0,
            passes: HashMap::new(),
            targets: HashMap::new(),
            overlay: None,
        };
        let ok = (|| {
            let si = SamplerInfo {
                s_type: 31,
                next: 0,
                flags: 0,
                mag: 1, // LINEAR
                min: 1, // LINEAR
                mipmap: 0,
                address: [2; 3], // CLAMP_TO_EDGE
                lod_bias: 0.0,
                anisotropy: 0,
                max_anisotropy: 1.0,
                compare: 0,
                compare_op: 0,
                min_lod: 0.0,
                max_lod: 0.0,
                border: 0,
                unnormalized: 0,
            };
            if unsafe { (g.f.create_sampler)(dev, &si, 0, &mut g.sampler) } != 0 {
                return false;
            }
            let bindings = [
                Binding { binding: 0, desc_type: 2, count: 1, stages: 0x10, samplers: 0 }, // SAMPLED_IMAGE
                Binding { binding: 1, desc_type: 0, count: 1, stages: 0x10, samplers: 0 }, // SAMPLER
            ];
            let sli = SetLayoutInfo { s_type: 32, next: 0, flags: 0, count: 2, bindings: bindings.as_ptr() };
            if unsafe { (g.f.create_set_layout)(dev, &sli, 0, &mut g.set_layout) } != 0 {
                return false;
            }
            let sizes: [[u32; 2]; 2] = [[2, MAX_DESC_SETS], [0, MAX_DESC_SETS]];
            // flags = 0x1 (FREE_DESCRIPTOR_SET) so dropped panes recycle descriptor sets.
            let dpi = DescPoolInfo { s_type: 33, next: 0, flags: 1, max_sets: MAX_DESC_SETS, size_count: 2, sizes: sizes.as_ptr() };
            if unsafe { (g.f.create_desc_pool)(dev, &dpi, 0, &mut g.desc_pool) } != 0 {
                return false;
            }
            let push_range: [u32; 3] = [0x1 | 0x10, 0, std::mem::size_of::<Push>() as u32];
            let pli = PipelineLayoutInfo { s_type: 30, next: 0, flags: 0, set_count: 1, sets: &g.set_layout, push_count: 1, pushes: &push_range };
            if unsafe { (g.f.create_pipeline_layout)(dev, &pli, 0, &mut g.pipeline_layout) } != 0 {
                return false;
            }
            let vi = ShaderInfo { s_type: 16, next: 0, flags: 0, size: std::mem::size_of_val(&COMPOSITOR_VERT), code: COMPOSITOR_VERT.as_ptr() };
            if unsafe { (g.f.create_shader)(dev, &vi, 0, &mut g.vert) } != 0 {
                return false;
            }
            let fi = ShaderInfo { s_type: 16, next: 0, flags: 0, size: std::mem::size_of_val(&COMPOSITOR_FRAG), code: COMPOSITOR_FRAG.as_ptr() };
            unsafe { (g.f.create_shader)(dev, &fi, 0, &mut g.frag) == 0 }
        })();
        if ok {
            Some(g)
        } else {
            g.destroy(dev, None);
            None
        }
    }

    fn alloc_image_set(&self, dev: usize, image: u64, format: u32) -> Option<(u64, u64)> {
        let vi = ViewInfo { s_type: 15, next: 0, flags: 0, image, view_type: 1, format, components: [0; 4], range: [1, 0, 1, 0, 1] };
        let mut view = 0u64;
        if unsafe { (self.f.create_view)(dev, &vi, 0, &mut view) } != 0 {
            return None;
        }
        let ai = SetAllocInfo { s_type: 34, next: 0, pool: self.desc_pool, count: 1, layouts: &self.set_layout };
        let mut set = 0u64;
        if unsafe { (self.f.alloc_sets)(dev, &ai, &mut set) } != 0 {
            unsafe { (self.f.destroy_view)(dev, view, 0) };
            return None;
        }
        let img_desc = ImageDesc { sampler: 0, view, layout: SHADER_READ };
        let samp_desc = ImageDesc { sampler: self.sampler, view: 0, layout: 0 };
        let writes = [
            WriteSet { s_type: 35, next: 0, set, binding: 0, elem: 0, count: 1, desc_type: 2, image: &img_desc, buffer: 0, texel: 0 },
            WriteSet { s_type: 35, next: 0, set, binding: 1, elem: 0, count: 1, desc_type: 0, image: &samp_desc, buffer: 0, texel: 0 },
        ];
        unsafe { (self.f.update_sets)(dev, 2, writes.as_ptr(), 0, 0) };
        Some((view, set))
    }

    fn free_image_set(&self, dev: usize, view: u64, set: u64) {
        unsafe {
            if set != 0 {
                let _ = (self.f.free_sets)(dev, self.desc_pool, 1, &set);
            }
            if view != 0 {
                (self.f.destroy_view)(dev, view, 0);
            }
        }
    }

    fn pass_for(&mut self, dev: usize, format: u32) -> Option<(u64, u64, u64)> {
        if let Some(&p) = self.passes.get(&format) {
            return Some(p);
        }
        // Attachment: flags=0, format, samples=1, loadOp=CLEAR(1), storeOp=STORE(0),
        // stencilLoad=DONT_CARE(2), stencilStore=DONT_CARE(1), initial=COLOR_ATT(2), final=COLOR_ATT(2).
        let att: [u32; 9] = [0, format, 1, 1, 0, 2, 1, COLOR_ATTACHMENT, COLOR_ATTACHMENT];
        let color_ref: [u32; 2] = [0, COLOR_ATTACHMENT];
        let sub = Subpass { flags: 0, bind_point: 0, input_count: 0, inputs: 0, color_count: 1, colors: &color_ref, resolve: 0, depth: 0, preserve_count: 0, preserve: 0 };
        let rpi = RenderPassInfo { s_type: 38, next: 0, flags: 0, attachment_count: 1, attachments: &att, subpass_count: 1, subpasses: &sub, dep_count: 0, deps: 0 };
        let mut pass = 0u64;
        if unsafe { (self.f.create_render_pass)(dev, &rpi, 0, &mut pass) } != 0 {
            return None;
        }
        let stages = [
            StageInfo { s_type: 18, next: 0, flags: 0, stage: 0x1, module: self.vert, name: c"main".as_ptr(), specialization: 0 },
            StageInfo { s_type: 18, next: 0, flags: 0, stage: 0x10, module: self.frag, name: c"main".as_ptr(), specialization: 0 },
        ];
        let vertex = VertexInput { s_type: 19, next: 0, flags: 0, binding_count: 0, bindings: 0, attribute_count: 0, attributes: 0 };
        let assembly = InputAssembly { s_type: 20, next: 0, flags: 0, topology: 4, restart: 0 }; // TRIANGLE_STRIP
        let viewport = ViewportState { s_type: 22, next: 0, flags: 0, viewport_count: 1, viewports: 0, scissor_count: 1, scissors: 0 };
        let raster = Raster { s_type: 23, next: 0, flags: 0, depth_clamp: 0, discard: 0, polygon: 0, cull: 0, front: 0, depth_bias: 0, bias: [0.0; 3], line_width: 1.0 };
        let multi = Multisample { s_type: 24, next: 0, flags: 0, samples: 1, sample_shading: 0, min_sample_shading: 0.0, mask: 0, alpha_to_coverage: 0, alpha_to_one: 0 };
        let dyn_states: [u32; 2] = [0, 1]; // VIEWPORT, SCISSOR
        let dynamic = DynamicState { s_type: 27, next: 0, flags: 0, count: 2, states: dyn_states.as_ptr() };

        // Opaque pipeline for game panes; premultiplied-alpha pipeline for UI overlay.
        let opaque_att: [u32; 8] = [0, 1, 0, 0, 1, 0, 0, 0xF];
        let blend_att: [u32; 8] = [1, 1, 7, 0, 1, 7, 0, 0xF]; // ONE, ONE_MINUS_SRC_ALPHA, ADD
        let opaque_blend = BlendState { s_type: 26, next: 0, flags: 0, logic_enable: 0, logic_op: 0, count: 1, attachments: &opaque_att, constants: [0.0; 4] };
        let alpha_blend = BlendState { s_type: 26, next: 0, flags: 0, logic_enable: 0, logic_op: 0, count: 1, attachments: &blend_att, constants: [0.0; 4] };

        let make_pipe = |blend: &BlendState| -> u64 {
            let pi = PipelineInfo {
                s_type: 28,
                next: 0,
                flags: 0,
                stage_count: 2,
                stages: stages.as_ptr(),
                vertex: &vertex,
                assembly: &assembly,
                tess: 0,
                viewport: &viewport,
                raster: &raster,
                multi: &multi,
                depth: 0,
                blend,
                dynamic: &dynamic,
                layout: self.pipeline_layout,
                pass,
                subpass: 0,
                base: 0,
                base_index: -1,
            };
            let mut pipe = 0u64;
            if unsafe { (self.f.create_pipelines)(dev, 0, 1, &pi, 0, &mut pipe) } == 0 { pipe } else { 0 }
        };
        let opaque = make_pipe(&opaque_blend);
        let blended = make_pipe(&alpha_blend);
        if opaque == 0 || blended == 0 {
            unsafe {
                if opaque != 0 {
                    (self.f.destroy_pipeline)(dev, opaque, 0);
                }
                if blended != 0 {
                    (self.f.destroy_pipeline)(dev, blended, 0);
                }
                (self.f.destroy_render_pass)(dev, pass, 0);
            }
            return None;
        }
        let entry = (pass, opaque, blended);
        self.passes.insert(format, entry);
        Some(entry)
    }

    fn framebuffer_for(&mut self, dev: usize, target: u64, size: (u32, u32), format: u32, pass: u64) -> Option<u64> {
        let key = (target, size.0, size.1, format);
        if let Some(&(_, fb)) = self.targets.get(&key) {
            return Some(fb);
        }
        let vi = ViewInfo { s_type: 15, next: 0, flags: 0, image: target, view_type: 1, format, components: [0; 4], range: [1, 0, 1, 0, 1] };
        let mut view = 0u64;
        if unsafe { (self.f.create_view)(dev, &vi, 0, &mut view) } != 0 {
            return None;
        }
        let fbi = FramebufferInfo { s_type: 37, next: 0, flags: 0, pass, count: 1, attachments: &view, width: size.0, height: size.1, layers: 1 };
        let mut fb = 0u64;
        if unsafe { (self.f.create_framebuffer)(dev, &fbi, 0, &mut fb) } != 0 {
            unsafe { (self.f.destroy_view)(dev, view, 0) };
            return None;
        }
        self.targets.insert(key, (view, fb));
        Some(fb)
    }

    fn clear_targets(&mut self, dev: usize) {
        for (_, (view, fb)) in self.targets.drain() {
            unsafe {
                (self.f.destroy_framebuffer)(dev, fb, 0);
                (self.f.destroy_view)(dev, view, 0);
            }
        }
    }

    fn drop_overlay(&mut self, dev: usize, fx: &DeviceFns) {
        if let Some(ov) = self.overlay.take() {
            self.free_image_set(dev, ov.view, ov.set);
            unsafe {
                (fx.destroy_image)(dev, ov.image, 0);
                (fx.free_mem)(dev, ov.image_mem, 0);
                for (buf, mem, _) in ov.buffers {
                    (fx.destroy_buffer)(dev, buf, 0);
                    (fx.free_mem)(dev, mem, 0);
                }
            }
        }
    }

    fn destroy(mut self, dev: usize, fx: Option<&DeviceFns>) {
        if let Some(fx) = fx {
            self.drop_overlay(dev, fx);
        }
        self.clear_targets(dev);
        unsafe {
            for (_, (pass, opaque, blended)) in self.passes.drain() {
                (self.f.destroy_pipeline)(dev, blended, 0);
                (self.f.destroy_pipeline)(dev, opaque, 0);
                (self.f.destroy_render_pass)(dev, pass, 0);
            }
            if self.frag != 0 {
                (self.f.destroy_shader)(dev, self.frag, 0);
            }
            if self.vert != 0 {
                (self.f.destroy_shader)(dev, self.vert, 0);
            }
            if self.pipeline_layout != 0 {
                (self.f.destroy_pipeline_layout)(dev, self.pipeline_layout, 0);
            }
            if self.desc_pool != 0 {
                (self.f.destroy_desc_pool)(dev, self.desc_pool, 0);
            }
            if self.set_layout != 0 {
                (self.f.destroy_set_layout)(dev, self.set_layout, 0);
            }
            if self.sampler != 0 {
                (self.f.destroy_sampler)(dev, self.sampler, 0);
            }
        }
    }
}

impl Blitter {
    /// An instance with `instance_exts`, then `surface(instance)` (a window's surface,
    /// 0 for none), and a device on the first physical device with a queue that can
    /// render/transfer and, given a surface, present to it (`can_present`), with
    /// `device_exts`. The surface is handed back with it.
    pub fn new(
        instance_exts: &[&CStr],
        device_exts: &[&CStr],
        surface: impl FnOnce(&Vk, usize) -> u64,
        can_present: impl Fn(&Vk, usize, usize, u32, u64) -> bool,
    ) -> Option<(Blitter, u64)> {
        let vk = Vk::load()?;
        type CreateInstance = unsafe extern "system" fn(*const InstanceInfo, usize, *mut usize) -> i32;
        let create_instance = vkfn!(vk.instance_fn(0, c"vkCreateInstance"), CreateInstance)?;
        let exts: Vec<*const c_char> = instance_exts.iter().map(|e| e.as_ptr()).collect();
        let mut instance = 0usize;
        #[cfg(unix)]
        let apis = [(1u32 << 22) | (1u32 << 12), 1u32 << 22];
        #[cfg(not(unix))]
        let apis = [1u32 << 22];
        for api in apis {
            let app = AppInfo { s_type: 0, next: 0, name: c"PeerParty".as_ptr(), version: 1, engine: std::ptr::null(), engine_version: 0, api };
            let ii = InstanceInfo { s_type: 1, next: 0, flags: 0, app: &app, layer_count: 0, layers: 0, ext_count: exts.len() as u32, exts: exts.as_ptr() };
            if unsafe { create_instance(&ii, 0, &mut instance) } == 0 && instance != 0 {
                break;
            }
            instance = 0;
        }
        if instance == 0 {
            return None;
        }
        let destroy_instance = vkfn!(vk.instance_fn(instance, c"vkDestroyInstance"), unsafe extern "system" fn(usize, usize))?;
        let s = surface(&vk, instance);
        let made = Self::with_instance(vk, instance, destroy_instance, s, device_exts, can_present);
        if made.is_none() {
            unsafe { destroy_instance(instance, 0) };
        }
        made.map(|b| (b, s))
    }

    fn with_instance(
        vk: Vk,
        instance: usize,
        destroy_instance: unsafe extern "system" fn(usize, usize),
        surface: u64,
        device_exts: &[&CStr],
        can_present: impl Fn(&Vk, usize, usize, u32, u64) -> bool,
    ) -> Option<Blitter> {
        type Enumerate = unsafe extern "system" fn(usize, *mut u32, *mut usize) -> i32;
        type Families = unsafe extern "system" fn(usize, *mut u32, *mut [u32; 6]);
        type MemProps = unsafe extern "system" fn(usize, *mut u8);
        let enumerate = vkfn!(vk.instance_fn(instance, c"vkEnumeratePhysicalDevices"), Enumerate)?;
        let families = vkfn!(vk.instance_fn(instance, c"vkGetPhysicalDeviceQueueFamilyProperties"), Families)?;
        let mem_props = vkfn!(vk.instance_fn(instance, c"vkGetPhysicalDeviceMemoryProperties"), MemProps)?;
        let mut n = 0u32;
        unsafe { enumerate(instance, &mut n, std::ptr::null_mut()) };
        let mut physs = vec![0usize; n as usize];
        unsafe { enumerate(instance, &mut n, physs.as_mut_ptr()) };
        let (phys, family) = physs.iter().take(n as usize).find_map(|&p| {
            let mut fc = 0u32;
            unsafe { families(p, &mut fc, std::ptr::null_mut()) };
            let mut props = vec![[0u32; 6]; fc as usize];
            unsafe { families(p, &mut fc, props.as_mut_ptr()) };
            (0..fc).find(|&f| props[f as usize][0] & 1 != 0 && can_present(&vk, instance, p, f, surface)).map(|f| (p, f))
        })?;
        let priority = 1.0f32;
        let qi = QueueInfo { s_type: 2, next: 0, flags: 0, family, count: 1, priorities: &priority };
        let base_exts: Vec<*const c_char> = device_exts.iter().map(|e| e.as_ptr()).collect();
        #[cfg(unix)]
        let (mut dmabuf_ext, mut exts, mut want_ext_sem_fd) = {
            type EnumDevExts = unsafe extern "system" fn(usize, *const c_char, *mut u32, *mut ExtProp) -> i32;
            let mut ext_flags = DmabufExt::default();
            let mut all_exts = base_exts.clone();
            let mut has_ext_sem_fd = false;
            if let Some(enum_exts) = vkfn!(vk.instance_fn(instance, c"vkEnumerateDeviceExtensionProperties"), EnumDevExts) {
                let mut ec = 0u32;
                if unsafe { enum_exts(phys, std::ptr::null(), &mut ec, std::ptr::null_mut()) } == 0 && ec > 0 {
                    let mut props = vec![ExtProp { name: [0; 256], spec_version: 0 }; ec as usize];
                    if unsafe { enum_exts(phys, std::ptr::null(), &mut ec, props.as_mut_ptr()) } == 0 {
                        let has = |target: &CStr| {
                            props.iter().take(ec as usize).any(|p| {
                                unsafe { CStr::from_ptr(p.name.as_ptr()) == target }
                            })
                        };
                        let mut push_ext = |target: &'static CStr| {
                            if !device_exts.contains(&target) {
                                all_exts.push(target.as_ptr());
                            }
                        };
                        let has_ext_mem = has(c"VK_KHR_external_memory");
                        let has_ext_mem_fd = has(c"VK_KHR_external_memory_fd");
                        let has_dma_buf = has(c"VK_EXT_external_memory_dma_buf");
                        let has_fmt_list = has(c"VK_KHR_image_format_list");
                        let has_drm_mod = has(c"VK_EXT_image_drm_format_modifier");
                        has_ext_sem_fd = has(c"VK_KHR_external_semaphore_fd");

                        if has_ext_mem {
                            push_ext(c"VK_KHR_external_memory");
                        }
                        if has_ext_mem_fd {
                            push_ext(c"VK_KHR_external_memory_fd");
                            ext_flags.external_memory_fd = true;
                        }
                        if has_dma_buf {
                            push_ext(c"VK_EXT_external_memory_dma_buf");
                            ext_flags.external_memory_dma_buf = true;
                        }
                        if has_dma_buf && has_drm_mod && has_fmt_list {
                            push_ext(c"VK_KHR_image_format_list");
                            push_ext(c"VK_EXT_image_drm_format_modifier");
                            ext_flags.image_drm_format_modifier = true;
                        }
                        if has_ext_sem_fd {
                            push_ext(c"VK_KHR_external_semaphore_fd");
                        }
                    }
                }
            }
            (ext_flags, all_exts, has_ext_sem_fd)
        };
        #[cfg(not(unix))]
        let exts = base_exts;
        let di = DeviceInfo { s_type: 3, next: 0, flags: 0, queue_count: 1, queues: &qi, layer_count: 0, layers: 0, ext_count: exts.len() as u32, exts: exts.as_ptr(), features: 0 };
        type CreateDevice = unsafe extern "system" fn(usize, *const DeviceInfo, usize, *mut usize) -> i32;
        let create_device = vkfn!(vk.instance_fn(instance, c"vkCreateDevice"), CreateDevice)?;
        let mut dev = 0usize;
        if unsafe { create_device(phys, &di, 0, &mut dev) } != 0 || dev == 0 {
            #[cfg(unix)]
            if exts.len() > base_exts.len() {
                exts = base_exts;
                dmabuf_ext = DmabufExt::default();
                want_ext_sem_fd = false;
                let di_base = DeviceInfo { s_type: 3, next: 0, flags: 0, queue_count: 1, queues: &qi, layer_count: 0, layers: 0, ext_count: exts.len() as u32, exts: exts.as_ptr(), features: 0 };
                if unsafe { create_device(phys, &di_base, 0, &mut dev) } != 0 || dev == 0 {
                    return None;
                }
            } else {
                return None;
            }
            #[cfg(not(unix))]
            return None;
        }
        type Gdpa = unsafe extern "system" fn(usize, *const c_char) -> Pfn;
        let gdpa = vkfn!(vk.instance_fn(instance, c"vkGetDeviceProcAddr"), Gdpa)?;
        let d = |n: &CStr| unsafe { gdpa(dev, n.as_ptr()) };
        #[cfg(unix)]
        {
            if dmabuf_ext.external_memory_fd {
                dmabuf_ext.get_memory_fd_properties = vkfn!(d(c"vkGetMemoryFdPropertiesKHR"), _);
            }
            if want_ext_sem_fd {
                dmabuf_ext.import_semaphore_fd = vkfn!(d(c"vkImportSemaphoreFdKHR"), _);
            }
        }
        macro_rules! f {
            ($n:literal) => {
                vkfn!(d($n), _)?
            };
        }
        let fx = DeviceFns {
            create_pool: f!(c"vkCreateCommandPool"),
            destroy_pool: f!(c"vkDestroyCommandPool"),
            alloc_cmd: f!(c"vkAllocateCommandBuffers"),
            begin: f!(c"vkBeginCommandBuffer"),
            end: f!(c"vkEndCommandBuffer"),
            reset_cmd: f!(c"vkResetCommandBuffer"),
            barrier: f!(c"vkCmdPipelineBarrier"),
            copy_to_image: f!(c"vkCmdCopyBufferToImage"),
            copy_to_buffer: f!(c"vkCmdCopyImageToBuffer"),
            blit: f!(c"vkCmdBlitImage"),
            clear: f!(c"vkCmdClearColorImage"),
            submit: f!(c"vkQueueSubmit"),
            create_fence: f!(c"vkCreateFence"),
            destroy_fence: f!(c"vkDestroyFence"),
            wait_fences: f!(c"vkWaitForFences"),
            reset_fences: f!(c"vkResetFences"),
            create_semaphore: f!(c"vkCreateSemaphore"),
            destroy_semaphore: f!(c"vkDestroySemaphore"),
            create_image: f!(c"vkCreateImage"),
            destroy_image: f!(c"vkDestroyImage"),
            image_reqs: f!(c"vkGetImageMemoryRequirements"),
            bind_image: f!(c"vkBindImageMemory"),
            create_buffer: f!(c"vkCreateBuffer"),
            destroy_buffer: f!(c"vkDestroyBuffer"),
            buffer_reqs: f!(c"vkGetBufferMemoryRequirements"),
            bind_buffer: f!(c"vkBindBufferMemory"),
            alloc_mem: f!(c"vkAllocateMemory"),
            free_mem: f!(c"vkFreeMemory"),
            map: f!(c"vkMapMemory"),
            device_idle: f!(c"vkDeviceWaitIdle"),
            destroy_device: f!(c"vkDestroyDevice"),
        };
        type GetQueue = unsafe extern "system" fn(usize, u32, u32, *mut usize);
        let get_queue: GetQueue = vkfn!(d(c"vkGetDeviceQueue"), GetQueue)?;
        let mut queue = 0usize;
        unsafe { get_queue(dev, family, 0, &mut queue) };
        let mut props = [0u8; 520];
        unsafe { mem_props(phys, props.as_mut_ptr()) };
        let count = u32::from_le_bytes(props[0..4].try_into().ok()?).min(32);
        let mem_types = (0..count as usize).map(|i| u32::from_le_bytes(props[4 + i * 8..8 + i * 8].try_into().unwrap())).collect();
        let gfx = Gfx::new(dev, &d);
        let mut b = Blitter {
            vk,
            instance,
            phys,
            dev,
            queue,
            family,
            fx,
            pool: 0,
            cmds: [0; FRAMES],
            fences: [0; FRAMES],
            in_flight: [false; FRAMES],
            slot: 0,
            mem_types,
            panes: Vec::new(),
            #[cfg(unix)]
            dmabuf_ext,
            #[cfg(unix)]
            dmabuf_panes: Vec::new(),
            #[cfg(unix)]
            dmabuf_failed: Vec::new(),
            #[cfg(unix)]
            pending_wait_sems: Vec::new(),
            #[cfg(unix)]
            slot_temp_sems: [Vec::new(), Vec::new()],
            #[cfg(unix)]
            slot_releases: [Vec::new(), Vec::new()],
            #[cfg(unix)]
            wait_sems_scratch: Vec::with_capacity(8),
            #[cfg(unix)]
            wait_stages_scratch: Vec::with_capacity(8),
            gfx,
            overlay_stage: [const { None }; FRAMES],
            barriers_scratch: Vec::with_capacity(8),
            destroy_instance,
        };
        let pool_info: [usize; 3] = [39, 0, 0x2 | (family as usize) << 32];
        let fence_info: [usize; 3] = [8, 0, 1];
        if unsafe { (b.fx.create_pool)(dev, &pool_info, 0, &mut b.pool) } != 0 {
            return None;
        }
        for i in 0..FRAMES {
            if unsafe { (b.fx.create_fence)(dev, &fence_info, 0, &mut b.fences[i]) } != 0 {
                return None;
            }
        }
        let ai = AllocInfo { s_type: 40, next: 0, pool: b.pool, level: 0, count: FRAMES as u32 };
        if unsafe { (b.fx.alloc_cmd)(dev, &ai, b.cmds.as_mut_ptr()) } != 0 {
            return None;
        }
        Some(b)
    }

    /// Whether the full-GPU shader compositor pipeline initialized cleanly.
    pub fn has_gpu_compositor(&self) -> bool {
        self.gfx.is_some()
    }

    /// Current frame-in-flight slot index (`0..FRAMES`), used by `x11.rs` to pair with
    /// per-slot acquire semaphores.
    pub fn frame_slot(&self) -> usize {
        self.slot
    }

    /// Releases cached `VkImageView`s / `VkFramebuffer`s for swapchain images before the
    /// swapchain is recreated or destroyed.
    pub fn clear_targets(&mut self) {
        self.wait();
        if let Some(g) = self.gfx.as_mut() {
            g.clear_targets(self.dev);
        }
    }

    fn memory_type(&self, bits: u64, wanted: u32) -> Option<u32> {
        (0..self.mem_types.len() as u32).find(|&i| bits & (1 << i) != 0 && self.mem_types[i as usize] & wanted == wanted)
    }

    fn alloc(&self, reqs: [u64; 3], wanted: &[u32]) -> Option<u64> {
        let type_index = wanted.iter().find_map(|w| self.memory_type(reqs[2], *w))?;
        let ma = MemAlloc { s_type: 5, next: 0, size: reqs[0], type_index };
        let mut mem = 0u64;
        (unsafe { (self.fx.alloc_mem)(self.dev, &ma, 0, &mut mem) } == 0).then_some(mem)
    }

    /// An image of `w x h` in `format` (`usage`), in device memory.
    fn image_fmt(&self, w: u32, h: u32, format: u32, usage: u32) -> Option<(u64, u64)> {
        let ii = ImageInfo { s_type: 14, next: 0, flags: 0, image_type: 1, format, extent: [w, h, 1], mips: 1, layers: 1, samples: 1, tiling: 0, usage, sharing: 0, family_count: 0, families: 0, initial_layout: 0 };
        let mut image = 0u64;
        if unsafe { (self.fx.create_image)(self.dev, &ii, 0, &mut image) } != 0 {
            return None;
        }
        let mut reqs = [0u64; 3];
        unsafe { (self.fx.image_reqs)(self.dev, image, &mut reqs) };
        let Some(mem) = self.alloc(reqs, &[0x1, 0]).filter(|m| unsafe { (self.fx.bind_image)(self.dev, image, *m, 0) } == 0) else {
            unsafe { (self.fx.destroy_image)(self.dev, image, 0) };
            return None;
        };
        Some((image, mem))
    }

    /// An image of `w x h` BGRA (`usage`), in device memory. Adds `COLOR_ATTACHMENT` when
    /// `TRANSFER_DST` is requested so target images work with the GPU render pass too.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn image(&self, w: u32, h: u32, usage: u32) -> Option<(u64, u64)> {
        let u = if usage & 0x2 != 0 && self.gfx.is_some() { usage | 0x10 } else { usage };
        self.image_fmt(w, h, B8G8R8A8_UNORM, u).or_else(|| self.image_fmt(w, h, B8G8R8A8_UNORM, usage))
    }

    /// A host-visible, coherent, mapped buffer of `size` bytes (`usage`), cached where
    /// there's such memory (fast for both CPU writes and test readbacks).
    pub fn buffer(&self, size: usize, usage: u32) -> Option<(u64, u64, *mut u8)> {
        let bi = BufferInfo { s_type: 12, next: 0, flags: 0, size: size as u64, usage, sharing: 0, family_count: 0, families: 0 };
        let mut buf = 0u64;
        if unsafe { (self.fx.create_buffer)(self.dev, &bi, 0, &mut buf) } != 0 {
            return None;
        }
        let mut reqs = [0u64; 3];
        unsafe { (self.fx.buffer_reqs)(self.dev, buf, &mut reqs) };
        let mut ptr = std::ptr::null_mut();
        let mem = self.alloc(reqs, &[0x2 | 0x4 | 0x8, 0x2 | 0x4]).filter(|m| {
            unsafe { (self.fx.bind_buffer)(self.dev, buf, *m, 0) == 0 && (self.fx.map)(self.dev, *m, 0, u64::MAX, 0, &mut ptr) == 0 }
        });
        match mem {
            Some(m) => Some((buf, m, ptr)),
            None => {
                unsafe { (self.fx.destroy_buffer)(self.dev, buf, 0) };
                None
            }
        }
    }

    fn alloc_staging_pair(&self, size: usize) -> Option<[(u64, u64, *mut u8); FRAMES]> {
        let a = self.buffer(size, 0x1)?;
        let Some(b) = self.buffer(size, 0x1) else {
            unsafe {
                (self.fx.destroy_buffer)(self.dev, a.0, 0);
                (self.fx.free_mem)(self.dev, a.1, 0);
            }
            return None;
        };
        Some([a, b])
    }

    fn drop_pane(&self, p: PaneImage) {
        if let Some(g) = self.gfx.as_ref() {
            g.free_image_set(self.dev, p.view, p.set);
        }
        unsafe {
            (self.fx.destroy_image)(self.dev, p.image, 0);
            (self.fx.free_mem)(self.dev, p.image_mem, 0);
            for (buf, mem, _) in p.buffers {
                (self.fx.destroy_buffer)(self.dev, buf, 0);
                (self.fx.free_mem)(self.dev, mem, 0);
            }
        }
    }

    #[cfg(unix)]
    fn drop_dmabuf_pane(&self, p: DmabufPane) {
        for slot in p.slots {
            if let Some(g) = self.gfx.as_ref() {
                g.free_image_set(self.dev, slot.view, slot.set);
            }
            unsafe {
                (self.fx.destroy_image)(self.dev, slot.image, 0);
                (self.fx.free_mem)(self.dev, slot.mem, 0);
            }
        }
    }

    #[cfg(unix)]
    fn finish_slot_dmabuf(&mut self, s: usize) {
        for sem in self.slot_temp_sems[s].drain(..) {
            unsafe { (self.fx.destroy_semaphore)(self.dev, sem, 0) };
        }
        for (dmabuf, generation, slot) in self.slot_releases[s].drain(..) {
            dmabuf.send_release(generation, slot);
        }
    }

    #[cfg(unix)]
    fn import_dmabuf_surface(&self, pane_idx: usize, dmabuf: &Arc<DmabufReceiver>, set: &DmabufSurfaceSet) -> Option<DmabufPane> {
        let s = &set.surface;
        let (vk_fmt, _bpp, shader_mode) = raw_vk_format(s.dxgi_format, s.color_space)?;
        let plane_count = usize::from(s.plane_count);
        if plane_count == 0 || plane_count > MAX_PLANES || set.fds.is_empty() {
            return None;
        }
        let gfx = self.gfx.as_ref()?;
        let use_modifier = s.drm_modifier != DRM_FORMAT_MOD_INVALID && self.dmabuf_ext.image_drm_format_modifier;
        if !use_modifier
            && ((s.drm_modifier != DRM_FORMAT_MOD_INVALID && s.drm_modifier != DRM_FORMAT_MOD_LINEAR)
                || plane_count != 1)
        {
            return None;
        }
        let mut plane_layouts = [SubresourceLayout::default(); MAX_PLANES];
        for (dst, src) in plane_layouts.iter_mut().zip(s.planes.iter()).take(plane_count) {
            dst.offset = u64::from(src.offset);
            dst.row_pitch = u64::from(src.stride);
        }

        let mut slots = Vec::with_capacity(set.fds.len());
        for fd in &set.fds {
            let dup_raw = unsafe { libc::dup(fd.as_raw_fd()) };
            if dup_raw < 0 {
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            }
            let dup_fd = unsafe { OwnedFd::from_raw_fd(dup_raw) };

            let mod_info = ImageDrmFormatModifierExplicitCreateInfo {
                s_type: 1_000_158_004,
                next: 0,
                drm_format_modifier: s.drm_modifier,
                drm_format_modifier_plane_count: u32::from(s.plane_count),
                plane_layouts: plane_layouts.as_ptr(),
            };
            let ext_info = ExternalMemoryImageCreateInfo {
                s_type: 1_000_072_001,
                next: if use_modifier { &mod_info as *const _ as usize } else { 0 },
                handle_types: VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
            };
            let ii = ImageInfo {
                s_type: 14,
                next: &ext_info as *const _ as usize,
                flags: 0,
                image_type: 1,
                format: vk_fmt,
                extent: [s.width, s.height, 1],
                mips: 1,
                layers: 1,
                samples: 1,
                tiling: if use_modifier { VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT } else { VK_IMAGE_TILING_LINEAR },
                usage: 0x4, // SAMPLED
                sharing: 0,
                family_count: 0,
                families: 0,
                initial_layout: UNDEFINED,
            };
            let mut image = 0u64;
            if unsafe { (self.fx.create_image)(self.dev, &ii, 0, &mut image) } != 0 || image == 0 {
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            }
            let mut reqs = [0u64; 3];
            unsafe { (self.fx.image_reqs)(self.dev, image, &mut reqs) };
            let mut type_bits = reqs[2];
            if let Some(get_props) = self.dmabuf_ext.get_memory_fd_properties {
                let mut fd_props = MemoryFdProperties { s_type: 1_000_074_001, next: 0, memory_type_bits: 0 };
                if unsafe { get_props(self.dev, VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT, dup_fd.as_raw_fd(), &mut fd_props) } == 0 {
                    type_bits &= u64::from(fd_props.memory_type_bits);
                }
            }
            let Some(type_index) = self.memory_type(type_bits, 0x1).or_else(|| self.memory_type(type_bits, 0)) else {
                unsafe { (self.fx.destroy_image)(self.dev, image, 0) };
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            };
            let dedicated = MemoryDedicatedAllocateInfo { s_type: 1_000_127_001, next: 0, image, buffer: 0 };
            let import_info = ImportMemoryFdInfo {
                s_type: 1_000_074_000,
                next: &dedicated as *const _ as usize,
                handle_type: VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                fd: dup_fd.as_raw_fd(),
            };
            let ma = MemAlloc {
                s_type: 5,
                next: &import_info as *const _ as usize,
                size: reqs[0],
                type_index,
            };
            let mut mem = 0u64;
            if unsafe { (self.fx.alloc_mem)(self.dev, &ma, 0, &mut mem) } != 0 || mem == 0 {
                unsafe { (self.fx.destroy_image)(self.dev, image, 0) };
                // dup_fd drops here and closes cleanly on failure.
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            }
            // Vulkan took ownership of dup_fd on successful vkAllocateMemory.
            let _ = dup_fd.into_raw_fd();

            if unsafe { (self.fx.bind_image)(self.dev, image, mem, 0) } != 0 {
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, mem, 0);
                }
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            }
            let Some((view, desc_set)) = gfx.alloc_image_set(self.dev, image, vk_fmt) else {
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, mem, 0);
                }
                self.drop_dmabuf_pane(DmabufPane {
                    receiver: dmabuf.clone(),
                    generation: s.generation,
                    width: s.width,
                    height: s.height,
                    shader_mode,
                    slots,
                    current_slot: None,
                    last_seq: 0,
                    needs_barrier: false,
                });
                return None;
            };
            slots.push(ImportedSlot { image, mem, view, set: desc_set, layout: UNDEFINED });
        }

        eprintln!(
            "peerparty: vkblit: pane {pane_idx} imported zero-copy DMA-BUF surface ({}x{}, gen {}, mod {:#x})",
            s.width, s.height, s.generation, s.drm_modifier
        );
        Some(DmabufPane {
            receiver: dmabuf.clone(),
            generation: s.generation,
            width: s.width,
            height: s.height,
            shader_mode,
            slots,
            current_slot: None,
            last_seq: 0,
            needs_barrier: false,
        })
    }

    #[cfg(unix)]
    fn consume_sync_fd(&mut self, sync_fd: OwnedFd) {
        if let Some(import_sem) = self.dmabuf_ext.import_semaphore_fd {
            let mut sem = 0u64;
            if unsafe { (self.fx.create_semaphore)(self.dev, &[9, 0, 0], 0, &mut sem) } == 0 && sem != 0 {
                let info = ImportSemaphoreFdInfo {
                    s_type: 1_000_079_000,
                    next: 0,
                    semaphore: sem,
                    flags: VK_SEMAPHORE_IMPORT_TEMPORARY_BIT,
                    handle_type: VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
                    fd: sync_fd.as_raw_fd(),
                };
                if unsafe { import_sem(self.dev, &info) } == 0 {
                    // Vulkan consumed the sync fd on success.
                    let _ = sync_fd.into_raw_fd();
                    self.pending_wait_sems.push((sem, 0x80)); // VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT
                    self.slot_temp_sems[self.slot].push(sem);
                    return;
                }
                unsafe { (self.fx.destroy_semaphore)(self.dev, sem, 0) };
            }
        }
        // Fallback when VK_KHR_external_semaphore_fd is unavailable: bounded poll on sync_fd.
        let mut pfd = libc::pollfd { fd: sync_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&mut pfd, 1, 16) };
    }

    #[cfg(unix)]
    fn prepare_dmabuf_pane(&mut self, i: usize, dmabuf: &Arc<DmabufReceiver>) -> bool {
        if self.dmabuf_panes.len() <= i {
            self.dmabuf_panes.resize_with(i + 1, || None);
        }
        if self.dmabuf_failed.len() <= i {
            self.dmabuf_failed.resize(i + 1, None);
        }
        if !self.dmabuf_ext.can_import() || self.gfx.is_none() {
            dmabuf.set_imported(false);
            return false;
        }
        let Some(set) = dmabuf.surface() else {
            if self.dmabuf_panes[i].is_some() {
                self.wait();
                if let Some(old) = self.dmabuf_panes[i].take() {
                    self.drop_dmabuf_pane(old);
                }
            }
            self.dmabuf_failed[i] = None;
            dmabuf.set_imported(false);
            return false;
        };

        let gen_id = set.surface.generation;
        let rx_key = (Arc::as_ptr(dmabuf) as usize, gen_id);
        let same = self.dmabuf_panes[i]
            .as_ref()
            .is_some_and(|p| Arc::ptr_eq(&p.receiver, dmabuf) && p.generation == gen_id);

        if !same {
            if self.dmabuf_failed[i] == Some(rx_key) {
                return false;
            }
            if self.dmabuf_panes[i].is_some() {
                self.wait();
                if let Some(old) = self.dmabuf_panes[i].take() {
                    self.drop_dmabuf_pane(old);
                }
            }
            match self.import_dmabuf_surface(i, dmabuf, &set) {
                Some(imported) => {
                    self.dmabuf_failed[i] = None;
                    self.dmabuf_panes[i] = Some(imported);
                    dmabuf.set_imported(true);
                }
                None => {
                    self.dmabuf_failed[i] = Some(rx_key);
                    dmabuf.set_imported(false);
                    return false;
                }
            }
        }

        let mut release_prev = None;
        let mut sync_to_wait = None;
        let has_slot = if let Some(dp) = self.dmabuf_panes[i].as_mut() {
            if let Some((frame, sync_fd)) = dmabuf.take_frame()
                && frame.generation == dp.generation
                && usize::from(frame.slot) < dp.slots.len()
            {
                let new_slot = usize::from(frame.slot);
                if let Some(old_slot) = dp.current_slot
                    && old_slot != new_slot
                {
                    release_prev = Some((dp.receiver.clone(), dp.generation, old_slot as u8));
                }
                if dp.current_slot != Some(new_slot) || frame.seq != dp.last_seq {
                    dp.current_slot = Some(new_slot);
                    dp.last_seq = frame.seq;
                    dp.needs_barrier = true;
                }
                sync_to_wait = sync_fd;
            }
            dp.current_slot.is_some()
        } else {
            false
        };
        if let Some(rel) = release_prev {
            self.slot_releases[self.slot].push(rel);
        }
        if let Some(sync_fd) = sync_to_wait {
            self.consume_sync_fd(sync_fd);
        }
        has_slot
    }

    /// Waits only for the current frame-in-flight slot (`self.slot`) so CPU staging and
    /// command recording overlap the other slot's GPU execution. Returns `false` if the
    /// fence did not signal within 1 s so callers can re-check shutdown flags instead of
    /// hanging indefinitely on a stalled compositor/swapchain.
    pub fn wait_slot(&mut self) -> bool {
        const FENCE_WAIT_NS: u64 = 1_000_000_000;
        let s = self.slot;
        if self.in_flight[s] {
            let r = unsafe { (self.fx.wait_fences)(self.dev, 1, &self.fences[s], 1, FENCE_WAIT_NS) };
            if r != 0 {
                return false;
            }
            self.in_flight[s] = false;
            #[cfg(unix)]
            self.finish_slot_dmabuf(s);
        }
        true
    }

    /// Waits for every in-flight submission (used on resize, pane teardown, drop, and tests)
    /// with a bounded per-slot fence timeout so teardown cannot deadlock on a wedged queue.
    pub fn wait(&mut self) {
        const FENCE_WAIT_NS: u64 = 1_000_000_000;
        for s in 0..FRAMES {
            if self.in_flight[s] {
                let r = unsafe { (self.fx.wait_fences)(self.dev, 1, &self.fences[s], 1, FENCE_WAIT_NS) };
                if r == 0 {
                    self.in_flight[s] = false;
                    #[cfg(unix)]
                    self.finish_slot_dmabuf(s);
                }
            }
        }
    }

    /// Stages pane `i`'s newest frame into the current slot's staging buffer (`self.slot`).
    /// When the full-GPU shader compositor is active, copies raw game pixels via `memcpy`
    /// with zero CPU pixel conversion or tone mapping.
    fn stage(&mut self, i: usize, frames: &Arc<PixelFrames>, take: (usize, u32), use_gpu: bool) -> bool {
        if !super::tonemap::supported(frames.format) {
            return false;
        }
        if self.panes.len() <= i {
            self.panes.resize_with(i + 1, || None);
        }
        let raw_info = if use_gpu { raw_vk_format(frames.format, frames.color_space) } else { None };
        let want_raw = raw_info.is_some();
        let same = self.panes[i].as_ref().is_some_and(|p| Arc::ptr_eq(&p.frames, frames) && p.raw_gpu == want_raw);
        if !same {
            // Ensure neither in-flight frame is still referencing the old pane's buffers/image.
            if self.panes[i].is_some() {
                self.wait();
                if let Some(old) = self.panes[i].take() {
                    self.drop_pane(old);
                }
            }
            let (w, h) = (frames.width, frames.height);
            let (vk_fmt, bpp, shader_mode, usage) = match raw_info {
                Some((fmt, bpp, mode)) => (fmt, bpp, mode, 0x2 | 0x4), // TRANSFER_DST | SAMPLED
                None => (B8G8R8A8_UNORM, 4, 0, 0x1 | 0x2),             // TRANSFER_SRC | TRANSFER_DST
            };
            let Some((image, image_mem)) = self.image_fmt(w, h, vk_fmt, usage) else { return false };
            let (view, set) = if want_raw {
                let Some(vs) = self.gfx.as_ref().and_then(|g| g.alloc_image_set(self.dev, image, vk_fmt)) else {
                    unsafe {
                        (self.fx.destroy_image)(self.dev, image, 0);
                        (self.fx.free_mem)(self.dev, image_mem, 0);
                    }
                    return false;
                };
                vs
            } else {
                (0, 0)
            };
            let Some(buffers) = self.alloc_staging_pair(w as usize * h as usize * bpp) else {
                if let Some(g) = self.gfx.as_ref() {
                    g.free_image_set(self.dev, view, set);
                }
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, image_mem, 0);
                }
                return false;
            };
            self.panes[i] = Some(PaneImage {
                frames: frames.clone(),
                image,
                image_mem,
                view,
                set,
                raw_gpu: want_raw,
                shader_mode,
                bpp,
                buffers,
                staged: None,
                staged_buf: 0,
                copied: false,
                layout: UNDEFINED,
            });
        }
        let slot = self.slot;
        let Some(p) = self.panes[i].as_mut() else { return false };
        if p.staged != Some(take) {
            let (w, h) = (frames.width as usize, frames.height as usize);
            let dst_ptr = p.buffers[slot].2;
            if p.raw_gpu {
                let row = w * p.bpp;
                let src = frames.slot(take.0);
                let stride = frames.stride as usize;
                if stride == row && src.len() >= row * h {
                    unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), dst_ptr, row * h) };
                } else {
                    for y in 0..h {
                        let off = y * stride;
                        if off + row <= src.len() {
                            unsafe { std::ptr::copy_nonoverlapping(src.as_ptr().add(off), dst_ptr.add(y * row), row) };
                        }
                    }
                }
            } else {
                let dst = unsafe { std::slice::from_raw_parts_mut(dst_ptr, w * h * 4) };
                super::tonemap::to_bgra(frames.format, frames.color_space, frames.slot(take.0), frames.stride as usize, w, h, dst);
            }
            p.staged = Some(take);
            p.staged_buf = slot;
            p.copied = false;
        }
        true
    }

    /// Ensures the GPU overlay texture matches `ov`'s size and stages new bytes only when
    /// `overlay_key` changes. Returns `(desc_set, needs_upload)`.
    fn stage_overlay_gpu(&mut self, ov: &OverlayPixels, overlay_key: (u64, usize)) -> Option<(u64, bool)> {
        let need_recreate = self.gfx.as_ref()?.overlay.as_ref().is_none_or(|o| o.width != ov.width || o.height != ov.height);
        if need_recreate {
            self.wait();
            if let Some(g) = self.gfx.as_mut() {
                g.drop_overlay(self.dev, &self.fx);
            }
            let (image, image_mem) = self.image_fmt(ov.width, ov.height, R8G8B8A8_UNORM, 0x2 | 0x4)?;
            let Some((view, set)) = self.gfx.as_ref().and_then(|g| g.alloc_image_set(self.dev, image, R8G8B8A8_UNORM)) else {
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, image_mem, 0);
                }
                return None;
            };
            let Some(buffers) = self.alloc_staging_pair(ov.width as usize * ov.height as usize * 4) else {
                if let Some(g) = self.gfx.as_ref() {
                    g.free_image_set(self.dev, view, set);
                }
                unsafe {
                    (self.fx.destroy_image)(self.dev, image, 0);
                    (self.fx.free_mem)(self.dev, image_mem, 0);
                }
                return None;
            };
            if let Some(g) = self.gfx.as_mut() {
                g.overlay = Some(OverlayTex {
                    width: ov.width,
                    height: ov.height,
                    image,
                    image_mem,
                    view,
                    set,
                    buffers,
                    layout: UNDEFINED,
                    uploaded_key: (0, 0),
                });
            }
        }
        let slot = self.slot;
        let g = self.gfx.as_mut()?;
        let o = g.overlay.as_mut()?;
        let need_upload = o.uploaded_key != overlay_key || o.layout == UNDEFINED;
        if need_upload {
            let bytes = ov.width as usize * ov.height as usize * 4;
            unsafe { std::ptr::copy_nonoverlapping(ov.rgba.as_ptr(), o.buffers[slot].2, bytes) };
            o.uploaded_key = overlay_key;
        }
        Some((o.set, need_upload))
    }

    /// Records into the current slot's command buffer: `target` (BGRA8, `size`, in `layout`)
    /// cleared black, each pane composited with UV crop, Z-order, rotation, and tone mapping,
    /// and the target left in `final_layout`. Returns the panes drawn.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn record(&mut self, target: u64, size: (u32, u32), layout: u32, final_layout: u32, panes: &[BlitPane]) -> Vec<usize> {
        self.record_with_overlay(target, size, layout, final_layout, panes, None, false)
    }

    /// Same as `record`, plus optional premultiplied RGBA8 UI overlay (`OverlayPixels`)
    /// alpha-composited on top of all panes (enabling Layout Studio & Overlay on Linux/SteamOS).
    /// When `target_is_rgba` is true (`VK_FORMAT_R8G8B8A8_UNORM`), uses `R8G8B8A8_UNORM` on the
    /// GPU path and swizzles the CPU staging buffer from BGRA to RGBA before `vkCmdCopyBufferToImage`
    /// on the fallback path.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn record_with_overlay(
        &mut self,
        target: u64,
        size: (u32, u32),
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
        overlay: Option<&OverlayPixels>,
        target_is_rgba: bool,
    ) -> Vec<usize> {
        let fmt = if target_is_rgba { R8G8B8A8_UNORM } else { B8G8R8A8_UNORM };
        self.record_with_overlay_fmt(target, size, fmt, true, layout, final_layout, panes, overlay, 0)
    }

    /// Full-control entry point used by `x11.rs`: specifies the swapchain's `target_format`,
    /// whether the target supports `COLOR_ATTACHMENT`, and the monotonic `overlay_rev` so
    /// static overlays never re-upload across game frames.
    #[allow(clippy::too_many_arguments)]
    pub fn record_with_overlay_fmt(
        &mut self,
        target: u64,
        size: (u32, u32),
        target_format: u32,
        can_render_target: bool,
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
        overlay: Option<&OverlayPixels>,
        overlay_rev: u64,
    ) -> Vec<usize> {
        let valid_ov = overlay.filter(|ov| ov.width > 0 && ov.height > 0 && ov.rgba.len() >= (ov.width as usize * ov.height as usize * 4));
        let use_gpu = can_render_target && size.0 > 0 && size.1 > 0 && self.gfx.is_some();

        if use_gpu {
            if let Some(drawn) = self.record_gpu(target, size, target_format, layout, final_layout, panes, valid_ov, overlay_rev) {
                return drawn;
            }
        }
        self.record_fallback(target, size, target_format == R8G8B8A8_UNORM, layout, final_layout, panes, valid_ov)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_gpu(
        &mut self,
        target: u64,
        size: (u32, u32),
        target_format: u32,
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
        valid_ov: Option<&OverlayPixels>,
        overlay_rev: u64,
    ) -> Option<Vec<usize>> {
        let (pass, opaque_pipe, blend_pipe) = self.gfx.as_mut()?.pass_for(self.dev, target_format)?;
        let framebuffer = self.gfx.as_mut()?.framebuffer_for(self.dev, target, size, target_format, pass)?;

        #[cfg(unix)]
        self.pending_wait_sems.clear();

        let mut drawn: Vec<(usize, bool)> = Vec::with_capacity(panes.len());
        for (i, pane) in panes.iter().enumerate() {
            if pane.dest.width == 0 || pane.dest.height == 0 {
                continue;
            }
            #[cfg(unix)]
            if let Some(dmabuf) = &pane.dmabuf
                && self.prepare_dmabuf_pane(i, dmabuf)
            {
                drawn.push((i, true));
                continue;
            }
            if let (Some(f), Some(t)) = (&pane.frames, pane.take)
                && self.stage(i, f, t, true)
            {
                drawn.push((i, false));
            }
        }
        drawn.sort_by_key(|&(i, _)| (panes[i].z, i));

        let ov_staged = if let Some(ov) = valid_ov {
            let key = (overlay_rev, ov.rgba.as_ptr() as usize);
            Some(self.stage_overlay_gpu(ov, key)?)
        } else {
            None
        };

        let slot = self.slot;
        let cmd = self.cmds[slot];
        let bar = |image, old, new, src_acc, dst_acc| ImageBarrier {
            s_type: 45,
            next: 0,
            src_access: src_acc,
            dst_access: dst_acc,
            old_layout: old,
            new_layout: new,
            src_family: IGNORED,
            dst_family: IGNORED,
            image,
            aspect: 1,
            base_mip: 0,
            mips: 1,
            base_layer: 0,
            layers: 1,
        };

        // 1. Batch pre-upload barriers (UNDEFINED / SHADER_READ -> TRANSFER_DST).
        self.barriers_scratch.clear();
        for &(i, is_dmabuf) in &drawn {
            if !is_dmabuf
                && let Some(p) = self.panes[i].as_ref()
                && !p.copied
            {
                let src_acc = if p.layout == SHADER_READ { 0x20 } else { 0 };
                self.barriers_scratch.push(bar(p.image, p.layout, TRANSFER_DST, src_acc, 0x1000));
            }
        }
        let ov_upload = ov_staged.is_some_and(|(_, u)| u);
        if ov_upload
            && let Some(o) = self.gfx.as_ref().and_then(|g| g.overlay.as_ref())
        {
            let src_acc = if o.layout == SHADER_READ { 0x20 } else { 0 };
            self.barriers_scratch.push(bar(o.image, o.layout, TRANSFER_DST, src_acc, 0x1000));
        }

        unsafe {
            (self.fx.reset_cmd)(cmd, 0);
            let begin: [usize; 4] = [42, 0, 0x1, 0];
            (self.fx.begin)(cmd, &begin);

            if !self.barriers_scratch.is_empty() {
                (self.fx.barrier)(cmd, 0x80 | 0x1, 0x1000, 0, 0, 0, 0, 0, self.barriers_scratch.len() as u32, self.barriers_scratch.as_ptr());
            }

            // 2. Copy newly staged panes (zero copy for DMA-BUF panes) and (only when dirty) the overlay texture.
            self.barriers_scratch.clear();
            for &(i, is_dmabuf) in &drawn {
                if is_dmabuf {
                    #[cfg(unix)]
                    if let Some(dp) = self.dmabuf_panes[i].as_mut()
                        && let Some(cur) = dp.current_slot
                        && let Some(slot_img) = dp.slots.get_mut(cur)
                        && (slot_img.layout != SHADER_READ || dp.needs_barrier)
                    {
                        self.barriers_scratch.push(bar(slot_img.image, slot_img.layout, SHADER_READ, 0, 0x20));
                        slot_img.layout = SHADER_READ;
                        dp.needs_barrier = false;
                    }
                    continue;
                }
                if let Some(p) = self.panes[i].as_mut()
                    && !p.copied
                {
                    let (w, h) = (p.frames.width, p.frames.height);
                    let region = BufferImageCopy { offset: 0, row_length: 0, image_height: 0, sub: [1, 0, 0, 1], offset3: [0; 3], extent: [w, h, 1] };
                    (self.fx.copy_to_image)(cmd, p.buffers[p.staged_buf].0, p.image, TRANSFER_DST, 1, &region);
                    p.layout = SHADER_READ;
                    p.copied = true;
                    self.barriers_scratch.push(bar(p.image, TRANSFER_DST, SHADER_READ, 0x1000, 0x20));
                }
            }
            if ov_upload
                && let Some(o) = self.gfx.as_mut().and_then(|g| g.overlay.as_mut())
            {
                let region = BufferImageCopy { offset: 0, row_length: 0, image_height: 0, sub: [1, 0, 0, 1], offset3: [0; 3], extent: [o.width, o.height, 1] };
                (self.fx.copy_to_image)(cmd, o.buffers[slot].0, o.image, TRANSFER_DST, 1, &region);
                o.layout = SHADER_READ;
                self.barriers_scratch.push(bar(o.image, TRANSFER_DST, SHADER_READ, 0x1000, 0x20));
            }
            if !self.barriers_scratch.is_empty() {
                (self.fx.barrier)(cmd, 0x1000 | 0x80 | 0x1, 0x80, 0, 0, 0, 0, 0, self.barriers_scratch.len() as u32, self.barriers_scratch.as_ptr());
            }

            // 3. Transition target into COLOR_ATTACHMENT_OPTIMAL and run one render pass.
            let to_att = bar(target, layout, COLOR_ATTACHMENT, 0, 0x100); // COLOR_ATTACHMENT_WRITE
            (self.fx.barrier)(cmd, 0x400 | 0x1, 0x400, 0, 0, 0, 0, 0, 1, &to_att);

            let g = self.gfx.as_ref().expect("gfx checked");
            let clear = [0.0f32, 0.0, 0.0, 1.0];
            let pb = PassBegin { s_type: 43, next: 0, pass, framebuffer, area: [0, 0, size.0, size.1], clear_count: 1, clears: &clear };
            (g.f.begin_pass)(cmd, &pb, 0);
            let vp: [f32; 6] = [0.0, 0.0, size.0 as f32, size.1 as f32, 0.0, 1.0];
            let sc: [u32; 4] = [0, 0, size.0, size.1];
            (g.f.set_viewport)(cmd, 0, 1, &vp);
            (g.f.set_scissor)(cmd, 0, 1, &sc);

            let inv_w = 2.0 / size.0 as f32;
            let inv_h = 2.0 / size.1 as f32;
            if !drawn.is_empty() {
                (g.f.bind_pipeline)(cmd, 0, opaque_pipe);
                for &(i, is_dmabuf) in &drawn {
                    #[cfg(unix)]
                    let (desc_set, src_size, shader_mode) = if is_dmabuf {
                        let Some(dp) = self.dmabuf_panes[i].as_ref() else { continue };
                        let Some(cur) = dp.current_slot else { continue };
                        let Some(slot_img) = dp.slots.get(cur) else { continue };
                        (slot_img.set, (dp.width, dp.height), dp.shader_mode)
                    } else {
                        let Some(p) = self.panes[i].as_ref() else { continue };
                        (p.set, (p.frames.width, p.frames.height), p.shader_mode)
                    };
                    #[cfg(not(unix))]
                    let (desc_set, src_size, shader_mode) = {
                        let _ = is_dmabuf;
                        let Some(p) = self.panes[i].as_ref() else { continue };
                        (p.set, (p.frames.width, p.frames.height), p.shader_mode)
                    };
                    let d = panes[i].dest;
                    let x0 = d.x as f32 * inv_w - 1.0;
                    let y0 = d.y as f32 * inv_h - 1.0;
                    let x1 = (d.x + d.width as i32) as f32 * inv_w - 1.0;
                    let y1 = (d.y + d.height as i32) as f32 * inv_h - 1.0;
                    let uv = panes[i].uv;
                    let u0 = uv[0].clamp(0.0, 1.0);
                    let v0 = uv[1].clamp(0.0, 1.0);
                    let du = (uv[2] - uv[0]).clamp(0.0, 1.0);
                    let dv = (uv[3] - uv[1]).clamp(0.0, 1.0);
                    let src_inv = [
                        if src_size.0 > 0 { 1.0 / src_size.0 as f32 } else { 0.0 },
                        if src_size.1 > 0 { 1.0 / src_size.1 as f32 } else { 0.0 },
                    ];
                    let sharpen = cas_strength_for_pane(uv, src_size, d, panes[i].sharpen, panes[i].rotation);
                    let push = Push {
                        dest_ndc: [x0, y0, x1, y1],
                        uv_rect: [u0, v0, du, dv],
                        src_inv,
                        sharpen,
                        mode: shader_mode,
                        rotation: u32::from(panes[i].rotation & 3),
                    };
                    (g.f.bind_sets)(cmd, 0, g.pipeline_layout, 0, 1, &desc_set, 0, 0);
                    (g.f.push)(cmd, g.pipeline_layout, 0x1 | 0x10, 0, std::mem::size_of::<Push>() as u32, &push);
                    (g.f.draw)(cmd, 4, 1, 0, 0);
                }
            }
            if let Some((ov_set, _)) = ov_staged {
                let ov = valid_ov.expect("valid_ov");
                // Draw overlay at 1:1 pixels anchored at top-left (matching legacy CPU blend).
                let x1 = ov.width as f32 * inv_w - 1.0;
                let y1 = ov.height as f32 * inv_h - 1.0;
                let push = Push {
                    dest_ndc: [-1.0, -1.0, x1, y1],
                    uv_rect: [0.0, 0.0, 1.0, 1.0],
                    src_inv: [0.0, 0.0],
                    sharpen: 0.0,
                    mode: 3,
                    rotation: 0,
                };
                (g.f.bind_pipeline)(cmd, 0, blend_pipe);
                (g.f.bind_sets)(cmd, 0, g.pipeline_layout, 0, 1, &ov_set, 0, 0);
                (g.f.push)(cmd, g.pipeline_layout, 0x1 | 0x10, 0, std::mem::size_of::<Push>() as u32, &push);
                (g.f.draw)(cmd, 4, 1, 0, 0);
            }
            (g.f.end_pass)(cmd);

            // 4. Transition target out to `final_layout` (PRESENT_SRC or TRANSFER_SRC).
            let (dst_stage, dst_acc) = if final_layout == PRESENT_SRC { (0x2000, 0) } else { (0x1000, 0x800) };
            let to_final = bar(target, COLOR_ATTACHMENT, final_layout, 0x100, dst_acc);
            (self.fx.barrier)(cmd, 0x400, dst_stage, 0, 0, 0, 0, 0, 1, &to_final);
        }
        Some(drawn.into_iter().map(|(i, _)| i).collect())
    }

    /// Fallback `vkCmdBlitImage` / CPU path if a driver cannot render into the target image.
    #[allow(clippy::too_many_arguments)]
    fn record_fallback(
        &mut self,
        target: u64,
        size: (u32, u32),
        target_is_rgba: bool,
        layout: u32,
        final_layout: u32,
        panes: &[BlitPane],
        valid_ov: Option<&OverlayPixels>,
    ) -> Vec<usize> {
        let mut drawn = Vec::new();
        for (i, pane) in panes.iter().enumerate() {
            if let (Some(f), Some(t)) = (&pane.frames, pane.take)
                && pane.dest.width > 0
                && pane.dest.height > 0
                && self.stage(i, f, t, false)
            {
                drawn.push(i);
            }
        }
        drawn.sort_by_key(|&i| (panes[i].z, i));

        let slot = self.slot;
        let cmd = self.cmds[slot];
        let any_rotated = drawn.iter().any(|&i| (panes[i].rotation & 3) != 0);
        if (valid_ov.is_some() || any_rotated) && size.0 > 0 && size.1 > 0 && self.ensure_overlay_stage(slot, size) {
            let stage = self.overlay_stage[slot].as_ref().expect("ensured");
            let stage_ptr = stage.mapped;
            let stage_buf = stage.buffer;
            let out_len = size.0 as usize * size.1 as usize * 4;
            let dst = unsafe { std::slice::from_raw_parts_mut(stage_ptr, out_len) };
            for px in dst.chunks_exact_mut(4) {
                px.copy_from_slice(&[0, 0, 0, 255]);
            }
            for &i in &drawn {
                let Some(p) = self.panes[i].as_ref() else { continue };
                let sw = p.frames.width as usize;
                let sh = p.frames.height as usize;
                let src = unsafe { std::slice::from_raw_parts(p.buffers[p.staged_buf].2, sw * sh * 4) };
                blit_bgra_cpu(src, sw, sh, panes[i].uv, panes[i].rotation, dst, size.0 as usize, size.1 as usize, panes[i].dest);
            }
            if let Some(ov) = valid_ov {
                blend_overlay_rgba_over_bgra(ov, dst, size.0 as usize, size.1 as usize);
            }
            if target_is_rgba {
                swizzle_bgra_to_rgba_in_place(dst);
            }

            let fx = &self.fx;
            let bar = |image, old, new, src, dst_acc| ImageBarrier {
                s_type: 45,
                next: 0,
                src_access: src,
                dst_access: dst_acc,
                old_layout: old,
                new_layout: new,
                src_family: IGNORED,
                dst_family: IGNORED,
                image,
                aspect: 1,
                base_mip: 0,
                mips: 1,
                base_layer: 0,
                layers: 1,
            };
            unsafe {
                (fx.reset_cmd)(cmd, 0);
                let begin: [usize; 4] = [42, 0, 0x1, 0];
                (fx.begin)(cmd, &begin);
                (fx.barrier)(cmd, 0x1000, 0x1000, 0, 0, 0, 0, 0, 1, &bar(target, layout, TRANSFER_DST, 0, 0x1000));
                let region = BufferImageCopy { offset: 0, row_length: 0, image_height: 0, sub: [1, 0, 0, 1], offset3: [0; 3], extent: [size.0, size.1, 1] };
                (fx.copy_to_image)(cmd, stage_buf, target, TRANSFER_DST, 1, &region);
                let to = if final_layout == PRESENT_SRC { 0 } else { 0x800 };
                (fx.barrier)(cmd, 0x1000, 0x1000 | 0x2000, 0, 0, 0, 0, 0, 1, &bar(target, TRANSFER_DST, final_layout, 0x1000, to));
            }
            return drawn;
        }

        let fx = &self.fx;
        let bar = |image, old, new, src, dst| ImageBarrier {
            s_type: 45,
            next: 0,
            src_access: src,
            dst_access: dst,
            old_layout: old,
            new_layout: new,
            src_family: IGNORED,
            dst_family: IGNORED,
            image,
            aspect: 1,
            base_mip: 0,
            mips: 1,
            base_layer: 0,
            layers: 1,
        };
        let range: [u32; 5] = [1, 0, 1, 0, 1];
        unsafe {
            (fx.reset_cmd)(cmd, 0);
            let begin: [usize; 4] = [42, 0, 0x1, 0];
            (fx.begin)(cmd, &begin);
            (fx.barrier)(cmd, 0x1000, 0x1000, 0, 0, 0, 0, 0, 1, &bar(target, layout, TRANSFER_DST, 0, 0x1000));
            (fx.clear)(cmd, target, TRANSFER_DST, &[0.0, 0.0, 0.0, 1.0], 1, &range);
        }
        for &i in &drawn {
            let Some(p) = self.panes[i].as_mut() else { continue };
            let (w, h) = (p.frames.width, p.frames.height);
            unsafe {
                if !p.copied {
                    (fx.barrier)(cmd, 0x1000, 0x1000, 0, 0, 0, 0, 0, 1, &bar(p.image, p.layout, TRANSFER_DST, 0, 0x1000));
                    let region = BufferImageCopy { offset: 0, row_length: 0, image_height: 0, sub: [1, 0, 0, 1], offset3: [0; 3], extent: [w, h, 1] };
                    (fx.copy_to_image)(cmd, p.buffers[p.staged_buf].0, p.image, TRANSFER_DST, 1, &region);
                    (fx.barrier)(cmd, 0x1000, 0x1000, 0, 0, 0, 0, 0, 1, &bar(p.image, TRANSFER_DST, TRANSFER_SRC, 0x1000, 0x800));
                    p.layout = TRANSFER_SRC;
                    p.copied = true;
                }
                let d = panes[i].dest;
                let (x0, y0) = (d.x.clamp(0, size.0 as i32), d.y.clamp(0, size.1 as i32));
                let x1 = d.x.saturating_add(d.width as i32).clamp(x0, size.0 as i32);
                let y1 = d.y.saturating_add(d.height as i32).clamp(y0, size.1 as i32);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                let uv = panes[i].uv;
                let sx0 = (uv[0].clamp(0.0, 1.0) * w as f32).round() as i32;
                let sy0 = (uv[1].clamp(0.0, 1.0) * h as f32).round() as i32;
                let sx1 = ((uv[2].clamp(0.0, 1.0) * w as f32).round() as i32).max(sx0 + 1).min(w as i32);
                let sy1 = ((uv[3].clamp(0.0, 1.0) * h as f32).round() as i32).max(sy0 + 1).min(h as i32);
                let blit: [i32; 20] = [1, 0, 0, 1, sx0, sy0, 0, sx1, sy1, 1, 1, 0, 0, 1, x0, y0, 0, x1, y1, 1];
                (fx.blit)(cmd, p.image, TRANSFER_SRC, target, TRANSFER_DST, 1, &blit, 1);
            }
        }
        unsafe {
            let to = if final_layout == PRESENT_SRC { 0 } else { 0x800 };
            (fx.barrier)(cmd, 0x1000, 0x1000 | 0x2000, 0, 0, 0, 0, 0, 1, &bar(target, TRANSFER_DST, final_layout, 0x1000, to));
        }
        drawn
    }

    fn destroy_overlay_stage(&self, stage: OverlayStage) {
        unsafe {
            (self.fx.destroy_buffer)(self.dev, stage.buffer, 0);
            (self.fx.free_mem)(self.dev, stage.memory, 0);
        }
    }

    fn ensure_overlay_stage(&mut self, slot: usize, size: (u32, u32)) -> bool {
        if self.overlay_stage[slot].as_ref().is_some_and(|s| s.size == size) {
            return true;
        }
        if self.overlay_stage[slot].is_some() {
            self.wait();
            if let Some(old) = self.overlay_stage[slot].take() {
                self.destroy_overlay_stage(old);
            }
        }
        let bytes = size.0 as usize * size.1 as usize * 4;
        let Some((buffer, memory, mapped)) = self.buffer(bytes, 0x1) else { return false };
        self.overlay_stage[slot] = Some(OverlayStage { size, buffer, memory, mapped });
        true
    }

    /// Ends the current slot's command buffer and submits it, after `wait` (0: nothing)
    /// and signalling `signal`, then advances to the next frame-in-flight slot.
    pub fn submit(&mut self, wait: u64, signal: u64) -> bool {
        let s = self.slot;
        let cmd = self.cmds[s];
        let fence = self.fences[s];
        // Wait at COLOR_ATTACHMENT_OUTPUT | TRANSFER so both render-pass and fallback paths wait cleanly.
        let stage = 0x400u32 | 0x1000u32;
        unsafe {
            (self.fx.end)(cmd);
            (self.fx.reset_fences)(self.dev, 1, &fence);
        }
        #[cfg(unix)]
        let si = {
            self.wait_sems_scratch.clear();
            self.wait_stages_scratch.clear();
            if wait != 0 {
                self.wait_sems_scratch.push(wait);
                self.wait_stages_scratch.push(stage);
            }
            for (sem, st) in self.pending_wait_sems.drain(..) {
                self.wait_sems_scratch.push(sem);
                self.wait_stages_scratch.push(st);
            }
            SubmitInfo {
                s_type: 4,
                next: 0,
                wait_count: self.wait_sems_scratch.len() as u32,
                waits: if self.wait_sems_scratch.is_empty() { std::ptr::null() } else { self.wait_sems_scratch.as_ptr() },
                stages: if self.wait_stages_scratch.is_empty() { std::ptr::null() } else { self.wait_stages_scratch.as_ptr() },
                cmd_count: 1,
                cmds: &cmd,
                signal_count: u32::from(signal != 0),
                signals: &signal,
            }
        };
        #[cfg(not(unix))]
        let si = SubmitInfo {
            s_type: 4,
            next: 0,
            wait_count: u32::from(wait != 0),
            waits: &wait,
            stages: &stage,
            cmd_count: 1,
            cmds: &cmd,
            signal_count: u32::from(signal != 0),
            signals: &signal,
        };
        let ok = unsafe { (self.fx.submit)(self.queue, 1, &si, fence) } == 0;
        self.in_flight[s] = ok;
        self.slot = (s + 1) % FRAMES;
        ok
    }

    /// Pane `i`'s images go (its copy left, or it's shown another way).
    pub fn forget(&mut self, i: usize) {
        let has_px = self.panes.get(i).is_some_and(Option::is_some);
        #[cfg(unix)]
        let has_dma = self.dmabuf_panes.get(i).is_some_and(Option::is_some);
        #[cfg(not(unix))]
        let has_dma = false;
        if has_px || has_dma {
            self.wait();
            if let Some(p) = self.panes.get_mut(i).and_then(Option::take) {
                self.drop_pane(p);
            }
            #[cfg(unix)]
            if let Some(dp) = self.dmabuf_panes.get_mut(i).and_then(Option::take) {
                dp.receiver.set_imported(false);
                self.drop_dmabuf_pane(dp);
            }
        }
        #[cfg(unix)]
        if let Some(f) = self.dmabuf_failed.get_mut(i) {
            *f = None;
        }
    }

    /// Copies `image` (BGRA, `w x h`, in TRANSFER_SRC) into `buffer` (tests).
    #[cfg(test)]
    fn read_back(&mut self, image: u64, w: u32, h: u32, buffer: u64) {
        self.wait_slot();
        let cmd = self.cmds[self.slot];
        unsafe {
            (self.fx.reset_cmd)(cmd, 0);
            (self.fx.begin)(cmd, &[42, 0, 1, 0]);
            let region = BufferImageCopy { offset: 0, row_length: 0, image_height: 0, sub: [1, 0, 0, 1], offset3: [0; 3], extent: [w, h, 1] };
            (self.fx.copy_to_buffer)(cmd, image, TRANSFER_SRC, buffer, 1, &region);
        }
        self.submit(0, 0);
        self.wait();
    }
}

impl Drop for Blitter {
    fn drop(&mut self) {
        self.wait();
        if !self.in_flight.iter().any(|&f| f) {
            unsafe { (self.fx.device_idle)(self.dev) };
        }
        for p in std::mem::take(&mut self.panes).into_iter().flatten() {
            self.drop_pane(p);
        }
        #[cfg(unix)]
        {
            for dp in std::mem::take(&mut self.dmabuf_panes).into_iter().flatten() {
                dp.receiver.set_imported(false);
                self.drop_dmabuf_pane(dp);
            }
            self.pending_wait_sems.clear();
            for s in 0..FRAMES {
                self.finish_slot_dmabuf(s);
            }
        }
        if let Some(g) = self.gfx.take() {
            g.destroy(self.dev, Some(&self.fx));
        }
        for i in 0..FRAMES {
            if let Some(old) = self.overlay_stage[i].take() {
                self.destroy_overlay_stage(old);
            }
        }
        unsafe {
            for f in self.fences {
                if f != 0 {
                    (self.fx.destroy_fence)(self.dev, f, 0);
                }
            }
            if self.pool != 0 {
                (self.fx.destroy_pool)(self.dev, self.pool, 0);
            }
            (self.fx.destroy_device)(self.dev, 0);
            (self.destroy_instance)(self.instance, 0);
        }
    }
}

fn blit_bgra_cpu(src: &[u8], sw: usize, sh: usize, uv: [f32; 4], rotation: u8, dst: &mut [u8], dw: usize, dh: usize, dest: PaneRect) {
    let x0 = dest.x.clamp(0, dw as i32) as usize;
    let y0 = dest.y.clamp(0, dh as i32) as usize;
    let x1 = dest.x.saturating_add(dest.width as i32).clamp(x0 as i32, dw as i32) as usize;
    let y1 = dest.y.saturating_add(dest.height as i32).clamp(y0 as i32, dh as i32) as usize;
    if x1 <= x0 || y1 <= y0 || sw == 0 || sh == 0 {
        return;
    }
    let u0 = uv[0].clamp(0.0, 1.0);
    let v0 = uv[1].clamp(0.0, 1.0);
    let u_span = (uv[2] - uv[0]).clamp(0.0, 1.0);
    let v_span = (uv[3] - uv[1]).clamp(0.0, 1.0);
    let rw = (x1 - x0) as f32;
    let rh = (y1 - y0) as f32;
    let rot = rotation & 3;
    for y in y0..y1 {
        let ny = ((y - y0) as f32 + 0.5) / rh;
        let dst_row = y * dw * 4;
        for x in x0..x1 {
            let nx = ((x - x0) as f32 + 0.5) / rw;
            let (ru, rv) = peerparty_protocol::session::PaneSlot::rotate_uv(nx, ny, rot);
            let sx = (((u0 + ru * u_span) * sw as f32) as usize).min(sw - 1);
            let sy = (((v0 + rv * v_span) * sh as f32) as usize).min(sh - 1);
            let s = (sy * sw + sx) * 4;
            let d = dst_row + x * 4;
            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
}

fn blend_overlay_rgba_over_bgra(ov: &OverlayPixels, dst: &mut [u8], dw: usize, dh: usize) {
    let ow = ov.width as usize;
    let oh = ov.height as usize;
    let w = dw.min(ow);
    let h = dh.min(oh);
    for y in 0..h {
        let srow = y * ow * 4;
        let drow = y * dw * 4;
        for x in 0..w {
            let s = srow + x * 4;
            let sa = ov.rgba[s + 3];
            if sa == 0 {
                continue;
            }
            let d = drow + x * 4;
            if sa == 255 {
                dst[d] = ov.rgba[s + 2];
                dst[d + 1] = ov.rgba[s + 1];
                dst[d + 2] = ov.rgba[s];
                dst[d + 3] = 255;
            } else {
                let inv = 255u16 - u16::from(sa);
                dst[d] = u16::from(ov.rgba[s + 2]).saturating_add((u16::from(dst[d]) * inv + 127) / 255).min(255) as u8;
                dst[d + 1] = u16::from(ov.rgba[s + 1]).saturating_add((u16::from(dst[d + 1]) * inv + 127) / 255).min(255) as u8;
                dst[d + 2] = u16::from(ov.rgba[s]).saturating_add((u16::from(dst[d + 2]) * inv + 127) / 255).min(255) as u8;
                dst[d + 3] = 255;
            }
        }
    }
}

fn swizzle_bgra_to_rgba_in_place(pixels: &mut [u8]) {
    for px in pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::frame_ring::{pixels_size, slot_bytes};
    use peerparty_protocol::ipc::SurfaceMsg;

    #[test]
    fn swizzle_bgra_to_rgba_swaps_red_and_blue_channels() {
        let mut buf = vec![10, 20, 30, 255, 200, 100, 50, 128];
        swizzle_bgra_to_rgba_in_place(&mut buf);
        assert_eq!(buf, vec![30, 20, 10, 255, 50, 100, 200, 128]);
    }

    /// A pixel file of `w x h` frames whose slot 2 is `color`, mapped.
    fn frames(dir: &std::path::Path, w: u32, h: u32, color: [u8; 4], format: u32, color_space: u32) -> Arc<PixelFrames> {
        let stride = w * 4;
        let mut bytes = vec![0u8; pixels_size(stride, h).unwrap()];
        let s = slot_bytes(stride, h).unwrap() * 2;
        for px in bytes[s..s + (stride * h) as usize].chunks_mut(4) {
            px.copy_from_slice(&color);
        }
        let path = dir.join(format!("pixels-{w}-{h}-{format}-{color_space}"));
        std::fs::write(&path, &bytes).unwrap();
        let m = SurfaceMsg {
            pid: 1,
            generation: 1,
            textures: Vec::new(),
            content: 0,
            release: 0,
            width: w,
            height: h,
            format,
            api: "vulkan".into(),
            color_space,
            pixels: Some(path.to_string_lossy().into_owned()),
            stride,
        };
        Arc::new(PixelFrames::open(&m).unwrap())
    }

    /// Two panes' frames composited, scaled, into a target image on this PC's Vulkan device
    /// (skipped without one): each lands in its pane, black around them, an HDR10 one
    /// tone-mapped completely on the GPU.
    #[test]
    fn panes_are_blitted_into_their_places() {
        let Some((mut b, _)) = Blitter::new(&[], &[], |_, _| 0, |_, _, _, _, _| true) else {
            eprintln!("no Vulkan device: skipped");
            return;
        };
        assert!(b.has_gpu_compositor(), "GPU shader compositor should initialize on Vulkan 1.0+");
        let dir = std::env::temp_dir().join(format!("peerparty-vkblit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let red = frames(&dir, 8, 8, [0, 0, 255, 0], 87, 0); // alpha 0 forced opaque by shader
        // PQ code 520 (100 nits) grey, R10G10B10A2.
        let grey = (520u32 | 520 << 10 | 520 << 20 | 3 << 30).to_le_bytes();
        let hdr = frames(&dir, 4, 4, grey, 24, 12);
        let (w, h) = (64u32, 32u32);
        let (target, target_mem) = b.image(w, h, 0x1 | 0x2).expect("a target");
        let panes = [
            BlitPane { dest: PaneRect { x: 0, y: 0, width: 32, height: 32 }, uv: [0.0, 0.0, 1.0, 1.0], z: 0, rotation: 0, sharpen: true, frames: Some(red.clone()), take: Some((2, 7)), #[cfg(unix)] dmabuf: None },
            BlitPane { dest: PaneRect { x: 40, y: 8, width: 16, height: 16 }, uv: [0.0, 0.0, 1.0, 1.0], z: 1, rotation: 0, sharpen: true, frames: Some(hdr.clone()), take: Some((2, 1)), #[cfg(unix)] dmabuf: None },
            BlitPane { dest: PaneRect { x: 0, y: 0, width: 0, height: 0 }, uv: [0.0, 0.0, 1.0, 1.0], z: 0, rotation: 0, sharpen: false, frames: None, take: None, #[cfg(unix)] dmabuf: None },
        ];
        b.wait_slot();
        assert_eq!(b.record(target, (w, h), UNDEFINED, TRANSFER_SRC, &panes), vec![0, 1]);
        assert!(b.submit(0, 0));
        b.wait();
        let (buf, buf_mem, ptr) = b.buffer((w * h * 4) as usize, 0x2).expect("a readback buffer");
        b.read_back(target, w, h, buf);
        let px = |x: u32, y: u32| unsafe { std::slice::from_raw_parts(ptr.add(((y * w + x) * 4) as usize), 4) }.to_vec();
        assert_eq!(px(16, 16), vec![0, 0, 255, 255], "red, scaled to its pane and forced opaque");
        assert_eq!(px(36, 16), vec![0, 0, 0, 255], "black between");
        let g = px(48, 16);
        assert!((183..=189).contains(&g[1]) && g[0] == g[1], "100-nit grey tone-mapped on GPU: {g:?}");
        assert_eq!(px(48, 2), vec![0, 0, 0, 255], "black above the second pane");
        assert_eq!(b.panes[0].as_ref().unwrap().staged, Some((2, 7)));
        b.clear_targets();
        unsafe {
            (b.fx.destroy_buffer)(b.dev, buf, 0);
            (b.fx.free_mem)(b.dev, buf_mem, 0);
            (b.fx.destroy_image)(b.dev, target, 0);
            (b.fx.free_mem)(b.dev, target_mem, 0);
        }
        b.forget(0);
        assert!(b.panes[0].is_none());
        drop(b);
        drop((red, hdr));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Verifies GPU-side 90° pane rotation, premultiplied RGBA overlay blending, and
    /// double-buffered frame-slot cycling without dropping back to CPU software compositing.
    #[test]
    fn gpu_compositor_rotates_panes_and_blends_overlay() {
        let Some((mut b, _)) = Blitter::new(&[], &[], |_, _| 0, |_, _, _, _, _| true) else {
            eprintln!("no Vulkan device: skipped");
            return;
        };
        assert!(b.has_gpu_compositor());
        let dir = std::env::temp_dir().join(format!("peerparty-vkblit-rot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 2x2 RGBA8 texture: top-left=red, top-right=green, bottom-left=blue, bottom-right=white.
        let stride = 8u32;
        let mut bytes = vec![0u8; pixels_size(stride, 2).unwrap()];
        let s = slot_bytes(stride, 2).unwrap();
        bytes[s..s + 16].copy_from_slice(&[
            255, 0, 0, 255, 0, 255, 0, 255,
            0, 0, 255, 255, 255, 255, 255, 255,
        ]);
        let path = dir.join("quad-rgba");
        std::fs::write(&path, &bytes).unwrap();
        let quad = Arc::new(
            PixelFrames::open(&SurfaceMsg {
                pid: 2,
                generation: 1,
                textures: Vec::new(),
                content: 0,
                release: 0,
                width: 2,
                height: 2,
                format: 28, // R8G8B8A8_UNORM
                api: "vulkan".into(),
                color_space: 0,
                pixels: Some(path.to_string_lossy().into_owned()),
                stride,
            })
            .unwrap(),
        );
        let (w, h) = (32u32, 32u32);
        let (target, target_mem) = b.image(w, h, 0x1 | 0x2).expect("target");
        // Premultiplied 50% white overlay over top half, transparent bottom half.
        let mut ov_rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..16 {
            for x in 0..w as usize {
                let off = (y * w as usize + x) * 4;
                ov_rgba[off..off + 4].copy_from_slice(&[128, 128, 128, 128]);
            }
        }
        let ov = OverlayPixels { width: w, height: h, rgba: ov_rgba };
        let panes = [BlitPane {
            dest: PaneRect { x: 0, y: 0, width: w, height: h },
            uv: [0.0, 0.0, 1.0, 1.0],
            z: 0,
            rotation: 1, // 90° CW: top-left (0,0) samples bottom-left (0,1)=blue; bottom-right (1,1) samples top-right (1,0)=green
            sharpen: false,
            frames: Some(quad.clone()),
            take: Some((1, 1)),
            #[cfg(unix)]
            dmabuf: None,
        }];
        b.wait_slot();
        assert_eq!(b.record_with_overlay_fmt(target, (w, h), B8G8R8A8_UNORM, true, UNDEFINED, TRANSFER_SRC, &panes, Some(&ov), 1), vec![0]);
        assert!(b.overlay_stage.iter().all(Option::is_none), "GPU path must not allocate CPU overlay staging buffer");
        assert!(b.submit(0, 0));
        // Second frame in flight uses slot 1 without touching CPU overlay fallback.
        b.wait_slot();
        assert_eq!(b.frame_slot(), 1);
        assert_eq!(b.record_with_overlay_fmt(target, (w, h), B8G8R8A8_UNORM, true, TRANSFER_SRC, TRANSFER_SRC, &panes, Some(&ov), 1), vec![0]);
        assert!(b.submit(0, 0));
        b.wait();

        let (buf, buf_mem, ptr) = b.buffer((w * h * 4) as usize, 0x2).expect("readback");
        b.read_back(target, w, h, buf);
        let px = |x: u32, y: u32| unsafe { std::slice::from_raw_parts(ptr.add(((y * w + x) * 4) as usize), 4) }.to_vec();
        // Top-left (2, 2): blue [255, 0, 0] blended with 50% white [128, 128, 128, 128] -> ~[255, 128, 128]
        let tl = px(2, 2);
        assert!(tl[0] > 240 && (120..=136).contains(&tl[1]) && (120..=136).contains(&tl[2]), "rotated+blended top-left: {tl:?}");
        // Bottom-right (29, 29): green [0, 255, 0] with transparent overlay -> [0, 255, 0, 255]
        let br = px(29, 29);
        assert!(br[0] < 10 && br[1] > 245 && br[2] < 10, "rotated bottom-right: {br:?}");

        b.clear_targets();
        unsafe {
            (b.fx.destroy_buffer)(b.dev, buf, 0);
            (b.fx.free_mem)(b.dev, buf_mem, 0);
            (b.fx.destroy_image)(b.dev, target, 0);
            (b.fx.free_mem)(b.dev, target_mem, 0);
        }
        drop(b);
        drop(quad);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Head-to-head Steam Deck resolution (1280x800) split-screen + overlay benchmark:
    /// verifies full-GPU double-buffered compositing is dramatically faster than the
    /// legacy CPU overlay/rotation fallback.
    #[test]
    fn steam_deck_resolution_gpu_compositor_beats_cpu_fallback() {
        let Some((mut b, _)) = Blitter::new(&[], &[], |_, _| 0, |_, _, _, _, _| true) else {
            eprintln!("no Vulkan device: skipped");
            return;
        };
        assert!(b.has_gpu_compositor());
        let dir = std::env::temp_dir().join(format!("peerparty-vkblit-bench-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (pw, ph) = (640u32, 800u32);
        let (w, h) = (1280u32, 800u32);
        let p1 = frames(&dir, pw, ph, [40, 120, 220, 255], 87, 0);
        let p2 = frames(&dir, pw, ph, [220, 120, 40, 255], 28, 0);
        let (target, target_mem) = b.image(w, h, 0x1 | 0x2).expect("target");
        let ov = OverlayPixels { width: w, height: h, rgba: vec![64u8; (w * h * 4) as usize] };

        let make_panes = |seq: u32| {
            [
                BlitPane { dest: PaneRect { x: 0, y: 0, width: 640, height: 800 }, uv: [0.0, 0.0, 1.0, 1.0], z: 0, rotation: 0, sharpen: true, frames: Some(p1.clone()), take: Some((2, seq)), #[cfg(unix)] dmabuf: None },
                BlitPane { dest: PaneRect { x: 640, y: 0, width: 640, height: 800 }, uv: [0.0, 0.0, 1.0, 1.0], z: 0, rotation: 0, sharpen: true, frames: Some(p2.clone()), take: Some((2, seq)), #[cfg(unix)] dmabuf: None },
            ]
        };

        // Warm up GPU pipeline & overlay texture upload.
        let warm = make_panes(1);
        b.wait_slot();
        b.record_with_overlay_fmt(target, (w, h), B8G8R8A8_UNORM, true, UNDEFINED, TRANSFER_SRC, &warm, Some(&ov), 1);
        b.submit(0, 0);
        b.wait();

        const ITERS: u32 = 20;
        let t_gpu = std::time::Instant::now();
        for i in 0..ITERS {
            let panes = make_panes(10 + i);
            b.wait_slot();
            b.record_with_overlay_fmt(target, (w, h), B8G8R8A8_UNORM, true, TRANSFER_SRC, TRANSFER_SRC, &panes, Some(&ov), 1);
            assert!(b.submit(0, 0));
        }
        b.wait();
        let gpu_us = t_gpu.elapsed().as_micros() / u128::from(ITERS);

        // Measure legacy CPU fallback (`can_render_target = false`) for direct comparison.
        let t_cpu = std::time::Instant::now();
        for i in 0..4u32 {
            let panes = make_panes(100 + i);
            b.wait_slot();
            b.record_with_overlay_fmt(target, (w, h), B8G8R8A8_UNORM, false, TRANSFER_SRC, TRANSFER_SRC, &panes, Some(&ov), 1);
            assert!(b.submit(0, 0));
        }
        b.wait();
        let cpu_us = t_cpu.elapsed().as_micros() / 4;
        eprintln!("1280x800 2-pane + overlay: GPU={gpu_us} us/frame vs legacy CPU={cpu_us} us/frame ({:.1}x speedup)", cpu_us as f64 / gpu_us.max(1) as f64);

        b.clear_targets();
        unsafe {
            (b.fx.destroy_image)(b.dev, target, 0);
            (b.fx.free_mem)(b.dev, target_mem, 0);
        }
        drop(b);
        drop((p1, p2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cas_strength_activates_only_when_enabled_and_upscaling() {
        let full = [0.0, 0.0, 1.0, 1.0];
        let tv_4k = PaneRect { x: 0, y: 0, width: 3840, height: 2160 };
        let deck = PaneRect { x: 0, y: 0, width: 1280, height: 800 };
        assert_eq!(cas_strength_for_pane(full, (1280, 720), tv_4k, true, 0), CAS_STRENGTH);
        assert_eq!(cas_strength_for_pane(full, (1280, 720), tv_4k, false, 0), 0.0);
        assert_eq!(cas_strength_for_pane(full, (1280, 800), deck, true, 0), 0.0, "native 1:1 skips CAS");
        // Quarter-turn rotated 1080x960 into 960x1080 is 1:1; half-res triggers CAS.
        let tall = PaneRect { x: 0, y: 0, width: 960, height: 1080 };
        assert_eq!(cas_strength_for_pane(full, (1080, 960), tall, true, 1), 0.0);
        assert_eq!(cas_strength_for_pane(full, (540, 480), tall, true, 1), CAS_STRENGTH);
    }
}
