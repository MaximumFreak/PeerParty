//! Platform-independent core helpers for zero-copy virtual Vulkan swapchains shared
//! between `vk_layer` (Linux DMA-BUF) and `hook_video` (Windows D3D11 interop).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use peerparty_protocol::env;
use peerparty_protocol::frame_ring::SLOTS;

use crate::dmabuf::{vk_format_raw_unorm, vk_format_to_dxgi};
use crate::vk_ffi::{
    VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_MEMORY_READ_BIT, VK_ACCESS_SHADER_WRITE_BIT,
    VK_ACCESS_TRANSFER_READ_BIT, VK_ACCESS_TRANSFER_WRITE_BIT, VK_ERROR_INITIALIZATION_FAILED,
    VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT, VK_IMAGE_LAYOUT_GENERAL,
    VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_UNDEFINED,
    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_IMAGE_USAGE_STORAGE_BIT, VK_INCOMPLETE,
    VK_MAX_MEMORY_TYPES, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, VK_MEMORY_PROPERTY_HOST_CACHED_BIT,
    VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,
    VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
    VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
    VK_PIPELINE_STAGE_TRANSFER_BIT, VK_QUEUE_FAMILY_EXTERNAL, VK_QUEUE_FAMILY_IGNORED,
    VK_SHARING_MODE_CONCURRENT, VK_SHARING_MODE_EXCLUSIVE,
    VK_STRUCTURE_TYPE_DEVICE_GROUP_PRESENT_INFO_KHR,
    VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
    VK_STRUCTURE_TYPE_PRESENT_ID_2_KHR, VK_STRUCTURE_TYPE_PRESENT_ID_KHR,
    VK_STRUCTURE_TYPE_PRESENT_REGIONS_KHR, VK_STRUCTURE_TYPE_PRESENT_TIMES_INFO_GOOGLE,
    VK_STRUCTURE_TYPE_PRESENT_TIMINGS_INFO_EXT, VK_STRUCTURE_TYPE_SUBMIT_INFO,
    VK_STRUCTURE_TYPE_SWAPCHAIN_CALIBRATED_TIMESTAMP_INFO_EXT,
    VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT,
    VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_MODE_INFO_EXT, VK_SUCCESS,
    VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR, VK_SWAPCHAIN_CREATE_PRESENT_ID_2_BIT_KHR,
    VK_SWAPCHAIN_CREATE_PRESENT_TIMING_BIT_EXT, VK_SWAPCHAIN_CREATE_PRESENT_WAIT_2_BIT_KHR,
    VkBaseInStructure, VkExtent3D, VkFence, VkFlags, VkFormat, VkImage, VkImageCopy,
    VkImageFormatListCreateInfo, VkImageMemoryBarrier, VkImageSubresourceLayers,
    VkImageSubresourceRange, VkOffset3D, VkPhysicalDeviceMemoryProperties, VkPresentIdKHR,
    VkResult, VkSemaphore, VkSubmitInfo, VkSwapchainCalibratedTimestampInfoEXT, VkSwapchainKHR,
    VkSwapchainPresentFenceInfoEXT, VkSwapchainPresentModeInfoEXT, raw,
};

/// Base value for synthetic non-null `VkSwapchainKHR` handles owned by PeerParty (`"PPVS"`).
pub const VIRTUAL_SWAPCHAIN_HANDLE_BASE: VkSwapchainKHR = 0x5050_5653_0000_0001;

/// Lock-free monotonic allocator for synthetic `VkSwapchainKHR` handles starting at
/// [`VIRTUAL_SWAPCHAIN_HANDLE_BASE`].
pub struct VirtualHandleAllocator(AtomicU64);

impl Default for VirtualHandleAllocator {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualHandleAllocator {
    /// Creates a new handle allocator starting at [`VIRTUAL_SWAPCHAIN_HANDLE_BASE`].
    pub const fn new() -> Self {
        Self(AtomicU64::new(VIRTUAL_SWAPCHAIN_HANDLE_BASE))
    }

    /// Allocates the next non-zero synthetic virtual swapchain handle.
    pub fn alloc(&self) -> VkSwapchainKHR {
        self.0.fetch_add(1, Ordering::Relaxed)
    }
}

/// Allocates the next synthetic virtual swapchain handle from a caller-locked counter,
/// clamping wrap-around back to [`VIRTUAL_SWAPCHAIN_HANDLE_BASE`].
pub fn next_virtual_swapchain_handle(next: &mut VkSwapchainKHR) -> VkSwapchainKHR {
    let handle = (*next).max(VIRTUAL_SWAPCHAIN_HANDLE_BASE);
    *next = handle.wrapping_add(1).max(VIRTUAL_SWAPCHAIN_HANDLE_BASE);
    handle
}

/// Strips a synthetic virtual `old_swapchain` handle before forwarding swapchain creation
/// to the real ICD so synthetic PeerParty handles are never passed downstream.
#[inline]
pub const fn sanitize_old_swapchain_handle(
    old_swapchain: VkSwapchainKHR,
    old_is_virtual: bool,
) -> VkSwapchainKHR {
    if old_is_virtual { 0 } else { old_swapchain }
}

/// Maximum width or height supported by a virtual swapchain image.
pub const MAX_VIRTUAL_SWAPCHAIN_DIMENSION: u32 = 16_384;

/// Swapchain create flags supported by virtual swapchains.
pub const ALLOWED_VIRTUAL_SWAPCHAIN_FLAGS: VkFlags = VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR
    | VK_SWAPCHAIN_CREATE_PRESENT_ID_2_BIT_KHR
    | VK_SWAPCHAIN_CREATE_PRESENT_WAIT_2_BIT_KHR
    | VK_SWAPCHAIN_CREATE_PRESENT_TIMING_BIT_EXT;

/// Maximum `pNext` chain hops inspected when searching for `VkImageFormatListCreateInfo`.
const MAX_PNEXT_CHAIN_DEPTH: usize = 64;

/// Maximum view-format entries copied from `VkImageFormatListCreateInfo`.
const MAX_VIEW_FORMATS: usize = 64;

/// Maximum concurrent queue family indices copied from `VkSwapchainCreateInfoKHR`.
const MAX_CONCURRENT_QUEUE_FAMILIES: usize = 16;

/// Stack capacity for `PresentWaitStages` before spilling to a heap `Vec`.
const INLINE_WAIT_STAGES: usize = 16;

/// Pure env-var parser: enabled by default unless explicitly set to `0`/`false`/`off`/`no`.
pub fn is_virtual_swapchain_enabled_val(val: Option<&str>) -> bool {
    match val.map(str::trim) {
        None | Some("") => true,
        Some(v) => !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ),
    }
}

/// Returns `true` unless `PEERPARTY_VK_VIRTUAL_SWAPCHAIN` is explicitly disabled.
pub fn is_virtual_swapchain_enabled() -> bool {
    let val = std::env::var(env::VK_VIRTUAL_SWAPCHAIN).ok();
    is_virtual_swapchain_enabled_val(val.as_deref())
}

/// Maps a supported virtual swapchain `VkFormat` to `(dxgi_format, raw_unorm_vk_format)`.
///
/// Supported formats match both the Linux DMA-BUF compositor and Windows D3D11 interop:
/// BGRA8 (`44`/`50`), RGBA8 (`37`/`43`), A2B10G10R10 (`64`), and RGBA16F (`97`).
pub fn virtual_swapchain_format_pair(vk_format: VkFormat) -> Option<(u32, VkFormat)> {
    Some((
        vk_format_to_dxgi(vk_format)?,
        vk_format_raw_unorm(vk_format)?,
    ))
}

/// Returns `true` when `vk_format` is supported by PeerParty's virtual Vulkan swapchains.
pub fn is_virtual_swapchain_format_supported(vk_format: VkFormat) -> bool {
    virtual_swapchain_format_pair(vk_format).is_some()
}

/// Platform-independent geometry, usage, flag, and sharing-mode fields of a swapchain
/// creation request used to determine virtual-swapchain eligibility.
#[derive(Clone, Copy, Debug)]
pub struct VirtualSwapchainGeometry {
    pub width: u32,
    pub height: u32,
    pub array_layers: u32,
    pub min_image_count: u32,
    pub image_usage: VkFlags,
    pub flags: VkFlags,
    pub sharing_mode: u32,
    pub queue_family_index_count: u32,
    pub has_queue_family_indices: bool,
}

/// Checks the platform-independent geometry, image count, usage, flags, and sharing-mode
/// invariants required for a zero-copy virtual swapchain backed by `SLOTS` images.
pub fn is_virtual_swapchain_geometry_eligible(geom: VirtualSwapchainGeometry) -> bool {
    if !(1..=MAX_VIRTUAL_SWAPCHAIN_DIMENSION).contains(&geom.width)
        || !(1..=MAX_VIRTUAL_SWAPCHAIN_DIMENSION).contains(&geom.height)
    {
        return false;
    }
    if geom.array_layers != 1
        || geom.min_image_count > SLOTS as u32
        || geom.image_usage == 0
        || (geom.flags & !ALLOWED_VIRTUAL_SWAPCHAIN_FLAGS) != 0
    {
        return false;
    }
    match geom.sharing_mode {
        VK_SHARING_MODE_EXCLUSIVE => true,
        VK_SHARING_MODE_CONCURRENT => {
            geom.queue_family_index_count >= 2 && geom.has_queue_family_indices
        }
        _ => false,
    }
}

/// Full platform-independent virtual swapchain eligibility check covering pixel format,
/// dimensions, array layers, image count, usage, flags, and queue-family sharing mode.
pub fn is_virtual_swapchain_eligible(vk_format: VkFormat, geom: VirtualSwapchainGeometry) -> bool {
    is_virtual_swapchain_format_supported(vk_format) && is_virtual_swapchain_geometry_eligible(geom)
}

/// Computes the Vulkan `VkImageUsageFlags` for backing virtual swapchain images.
///
/// Always preserves `requested_usage`; when `ensure_color_attachment` is `true` (e.g. so
/// an in-game overlay can render into the image on Windows), also ensures
/// `VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT` is set.
pub fn virtual_image_usage(requested_usage: VkFlags, ensure_color_attachment: bool) -> VkFlags {
    if ensure_color_attachment {
        requested_usage | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
    } else {
        requested_usage
    }
}

/// Extracted image creation parameters derived from a `VkSwapchainCreateInfoKHR`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VirtualSwapchainImageParams {
    pub image_flags: VkFlags,
    pub view_formats: Vec<VkFormat>,
    pub queue_families: Vec<u32>,
    pub is_concurrent: bool,
}

/// Extracts mutable image flags, `VkImageFormatListCreateInfo` view formats, and
/// concurrent queue family indices from `VkSwapchainCreateInfoKHR` fields.
///
/// # Safety
/// If `swapchain_flags` includes `VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR`, every
/// non-null node reachable from `p_next` must satisfy `extract_image_format_list`'s
/// safety contract. If `sharing_mode == VK_SHARING_MODE_CONCURRENT` and
/// `p_queue_family_indices` is non-null, it must be valid for
/// `queue_family_index_count.min(16)` `u32` reads.
pub unsafe fn extract_virtual_image_params(
    swapchain_flags: VkFlags,
    p_next: *const c_void,
    sharing_mode: u32,
    queue_family_index_count: u32,
    p_queue_family_indices: *const u32,
) -> VirtualSwapchainImageParams {
    let mutable = (swapchain_flags & VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR) != 0;
    let image_flags = if mutable {
        VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT
    } else {
        0
    };
    let view_formats = if mutable {
        unsafe { extract_image_format_list(p_next) }
    } else {
        Vec::new()
    };
    let is_concurrent = sharing_mode == VK_SHARING_MODE_CONCURRENT;
    let queue_families = if is_concurrent && !p_queue_family_indices.is_null() {
        let count = (queue_family_index_count as usize).min(MAX_CONCURRENT_QUEUE_FAMILIES);
        (0..count)
            .map(|i| unsafe { *p_queue_family_indices.add(i) })
            .collect()
    } else {
        Vec::new()
    };
    VirtualSwapchainImageParams {
        image_flags,
        view_formats,
        queue_families,
        is_concurrent,
    }
}

/// Derives the narrowed `(src_stage_mask, src_access_mask)` for a virtual swapchain's
/// present release barrier and `vkQueueSubmit` wait stage mask from its `imageUsage`.
pub fn present_barrier_masks(image_usage: VkFlags) -> (VkFlags, VkFlags) {
    let mut stage = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT | VK_PIPELINE_STAGE_TRANSFER_BIT;
    let mut access = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT | VK_ACCESS_TRANSFER_WRITE_BIT;
    if (image_usage & VK_IMAGE_USAGE_STORAGE_BIT) != 0 {
        stage |= VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT;
        access |= VK_ACCESS_SHADER_WRITE_BIT;
    }
    (stage, access)
}

/// Computes `srcQueueFamilyIndex` for a virtual swapchain's external release barrier
/// (`VK_QUEUE_FAMILY_IGNORED` for `CONCURRENT` images, `queue_family` for `EXCLUSIVE`).
pub fn present_release_src_queue_family(is_concurrent: bool, queue_family: u32) -> u32 {
    if is_concurrent {
        VK_QUEUE_FAMILY_IGNORED
    } else {
        queue_family
    }
}

/// Standard single-mip, single-layer color `VkImageSubresourceRange`.
pub const fn color_subresource_range() -> VkImageSubresourceRange {
    VkImageSubresourceRange {
        aspect_mask: VK_IMAGE_ASPECT_COLOR_BIT,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    }
}

/// Standard mip-0, layer-0 color `VkImageSubresourceLayers`.
pub const fn color_subresource_layers() -> VkImageSubresourceLayers {
    VkImageSubresourceLayers {
        aspect_mask: VK_IMAGE_ASPECT_COLOR_BIT,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    }
}

/// Builds a full-extent 2D color `VkImageCopy` region at offset `(0, 0, 0)`.
pub const fn full_image_copy_2d(width: u32, height: u32) -> VkImageCopy {
    let layers = color_subresource_layers();
    let zero = VkOffset3D { x: 0, y: 0, z: 0 };
    VkImageCopy {
        src_subresource: layers,
        src_offset: zero,
        dst_subresource: layers,
        dst_offset: zero,
        extent: VkExtent3D {
            width,
            height,
            depth: 1,
        },
    }
}

/// Converts a `VkImageMemoryBarrier` to the compact `vk_ffi::raw::ImageBarrier` layout
/// used by `hook_video`.
pub fn to_raw_image_barrier(barrier: &VkImageMemoryBarrier) -> raw::ImageBarrier {
    raw::ImageBarrier {
        s_type: barrier.s_type,
        next: barrier.p_next as usize,
        src_access: barrier.src_access_mask,
        dst_access: barrier.dst_access_mask,
        old_layout: barrier.old_layout,
        new_layout: barrier.new_layout,
        src_family: barrier.src_queue_family_index,
        dst_family: barrier.dst_queue_family_index,
        image: barrier.image,
        aspect: barrier.subresource_range.aspect_mask,
        base_mip: barrier.subresource_range.base_mip_level,
        mips: barrier.subresource_range.level_count,
        base_layer: barrier.subresource_range.base_array_layer,
        layers: barrier.subresource_range.layer_count,
    }
}

/// Selects the first memory type index whose bit is set in `type_bits` and whose
/// `property_flags` contain all bits in `required_flags`.
pub fn find_memory_type_with_flags(
    mem_props: &VkPhysicalDeviceMemoryProperties,
    type_bits: u32,
    required_flags: VkFlags,
) -> Option<u32> {
    let count = (mem_props.memory_type_count as usize).min(VK_MAX_MEMORY_TYPES);
    for (i, mem_type) in mem_props.memory_types[..count].iter().enumerate() {
        if (type_bits & (1u32 << i)) != 0
            && (mem_type.property_flags & required_flags) == required_flags
        {
            return Some(i as u32);
        }
    }
    None
}

/// Selects a compatible memory type for GPU-local capture/swapchain images, preferring
/// `VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT` and falling back to any compatible type.
pub fn find_device_local_memory_type(
    mem_props: &VkPhysicalDeviceMemoryProperties,
    type_bits: u32,
) -> Option<u32> {
    find_memory_type_with_flags(mem_props, type_bits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)
        .or_else(|| find_memory_type_with_flags(mem_props, type_bits, 0))
}

/// Selects a host-visible memory type optimized for CPU readback (GPU writes, CPU reads).
///
/// Prefers `HOST_VISIBLE | HOST_COHERENT | HOST_CACHED` (`coherent = true`), then
/// `HOST_VISIBLE | HOST_CACHED` (`coherent = false`, caller must invalidate), falling back
/// to uncached `HOST_VISIBLE | HOST_COHERENT` (`coherent = true`).
pub fn find_readback_memory_type(
    mem_props: &VkPhysicalDeviceMemoryProperties,
    type_bits: u32,
) -> Option<(u32, bool)> {
    let vis_coh_cached = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT
        | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT
        | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
    let vis_cached = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
    let vis_coh = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    find_memory_type_with_flags(mem_props, type_bits, vis_coh_cached)
        .map(|t| (t, true))
        .or_else(|| {
            find_memory_type_with_flags(mem_props, type_bits, vis_cached).map(|t| (t, false))
        })
        .or_else(|| find_memory_type_with_flags(mem_props, type_bits, vis_coh).map(|t| (t, true)))
}

/// Pre-copy and post-copy `VkImageMemoryBarrier` pairs for copying a swapchain image into
/// an externally shared capture image (DMA-BUF on Linux, D3D11 shared texture on Windows).
pub struct CaptureCopyBarriers {
    pub before: [VkImageMemoryBarrier; 2],
    pub after: [VkImageMemoryBarrier; 2],
}

impl CaptureCopyBarriers {
    /// Builds the pre-copy and post-copy barrier pairs for `src_image -> dst_image`.
    ///
    /// - `acquire_dst_from_external`: when `true`, the pre-copy barrier on `dst_image`
    ///   acquires ownership from `VK_QUEUE_FAMILY_EXTERNAL -> queue_family` (Windows D3D11
    ///   shared texture interop); when `false`, uses `VK_QUEUE_FAMILY_IGNORED` (Linux
    ///   DMA-BUF export).
    /// - `preserve_src_memory_read`: when `true`, includes `VK_ACCESS_MEMORY_READ_BIT` on
    ///   the `PRESENT_SRC_KHR` side of `src_image`'s barriers.
    pub fn new(
        src_image: VkImage,
        dst_image: VkImage,
        queue_family: u32,
        acquire_dst_from_external: bool,
        preserve_src_memory_read: bool,
    ) -> Self {
        let range = color_subresource_range();
        let src_present_access = if preserve_src_memory_read {
            VK_ACCESS_MEMORY_READ_BIT
        } else {
            0
        };
        let (dst_pre_src_family, dst_pre_dst_family) = if acquire_dst_from_external {
            (VK_QUEUE_FAMILY_EXTERNAL, queue_family)
        } else {
            (VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED)
        };
        let before = [
            VkImageMemoryBarrier {
                s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                p_next: std::ptr::null(),
                src_access_mask: src_present_access,
                dst_access_mask: VK_ACCESS_TRANSFER_READ_BIT,
                old_layout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                new_layout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                src_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
                dst_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
                image: src_image,
                subresource_range: range,
            },
            VkImageMemoryBarrier {
                s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                p_next: std::ptr::null(),
                src_access_mask: 0,
                dst_access_mask: VK_ACCESS_TRANSFER_WRITE_BIT,
                old_layout: VK_IMAGE_LAYOUT_UNDEFINED,
                new_layout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                src_queue_family_index: dst_pre_src_family,
                dst_queue_family_index: dst_pre_dst_family,
                image: dst_image,
                subresource_range: range,
            },
        ];
        let after = [
            VkImageMemoryBarrier {
                s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                p_next: std::ptr::null(),
                src_access_mask: VK_ACCESS_TRANSFER_WRITE_BIT,
                dst_access_mask: 0,
                old_layout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                new_layout: VK_IMAGE_LAYOUT_GENERAL,
                src_queue_family_index: queue_family,
                dst_queue_family_index: VK_QUEUE_FAMILY_EXTERNAL,
                image: dst_image,
                subresource_range: range,
            },
            VkImageMemoryBarrier {
                s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                p_next: std::ptr::null(),
                src_access_mask: VK_ACCESS_TRANSFER_READ_BIT,
                dst_access_mask: src_present_access,
                old_layout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                new_layout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                src_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
                dst_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
                image: src_image,
                subresource_range: range,
            },
        ];
        Self { before, after }
    }

    /// Converts both barrier pairs to `vk_ffi::raw::ImageBarrier` arrays for `hook_video`.
    pub fn to_raw(&self) -> ([raw::ImageBarrier; 2], [raw::ImageBarrier; 2]) {
        (
            [
                to_raw_image_barrier(&self.before[0]),
                to_raw_image_barrier(&self.before[1]),
            ],
            [
                to_raw_image_barrier(&self.after[0]),
                to_raw_image_barrier(&self.after[1]),
            ],
        )
    }
}

/// Pre-copy and post-copy `VkImageMemoryBarrier` pair for CPU readback copies
/// (`PRESENT_SRC_KHR -> TRANSFER_SRC_OPTIMAL` before `vkCmdCopyImageToBuffer`, and
/// `TRANSFER_SRC_OPTIMAL -> PRESENT_SRC_KHR` after).
pub struct ReadbackCopyBarriers {
    pub before: VkImageMemoryBarrier,
    pub after: VkImageMemoryBarrier,
}

impl ReadbackCopyBarriers {
    /// Builds the pre-copy and post-copy image barriers for reading back `src_image`.
    pub fn new(src_image: VkImage) -> Self {
        let range = color_subresource_range();
        let before = VkImageMemoryBarrier {
            s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
            p_next: std::ptr::null(),
            src_access_mask: 0,
            dst_access_mask: VK_ACCESS_TRANSFER_READ_BIT,
            old_layout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
            new_layout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            src_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            image: src_image,
            subresource_range: range,
        };
        let after = VkImageMemoryBarrier {
            s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
            p_next: std::ptr::null(),
            src_access_mask: VK_ACCESS_TRANSFER_READ_BIT,
            dst_access_mask: 0,
            old_layout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            new_layout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
            src_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            image: src_image,
            subresource_range: range,
        };
        Self { before, after }
    }

    /// Converts both barriers to `vk_ffi::raw::ImageBarrier` for `hook_video`.
    pub fn to_raw(&self) -> (raw::ImageBarrier, raw::ImageBarrier) {
        (
            to_raw_image_barrier(&self.before),
            to_raw_image_barrier(&self.after),
        )
    }
}

/// Builds an empty `VkSubmitInfo` that only signals `signal_semaphore` (when non-zero),
/// used by virtual swapchain `vkAcquireNextImageKHR` to satisfy Vulkan semaphore/fence
/// signaling semantics on the presenting queue.
pub fn empty_signal_submit_info(signal_semaphore: &VkSemaphore) -> VkSubmitInfo {
    let has_sem = *signal_semaphore != 0;
    VkSubmitInfo {
        s_type: VK_STRUCTURE_TYPE_SUBMIT_INFO,
        p_next: std::ptr::null(),
        wait_semaphore_count: 0,
        p_wait_semaphores: std::ptr::null(),
        p_wait_dst_stage_mask: std::ptr::null(),
        command_buffer_count: 0,
        p_command_buffers: std::ptr::null(),
        signal_semaphore_count: u32::from(has_sem),
        p_signal_semaphores: if has_sem {
            signal_semaphore as *const VkSemaphore
        } else {
            std::ptr::null()
        },
    }
}

/// Compact `vk_ffi::raw::SubmitInfo` equivalent of [`empty_signal_submit_info`] for
/// `hook_video`.
pub fn empty_signal_raw_submit_info(signal_semaphore: &VkSemaphore) -> raw::SubmitInfo {
    let has_sem = *signal_semaphore != 0;
    raw::SubmitInfo {
        s_type: VK_STRUCTURE_TYPE_SUBMIT_INFO,
        next: 0,
        wait_count: 0,
        waits: std::ptr::null(),
        stages: std::ptr::null(),
        cmd_count: 0,
        cmds: std::ptr::null(),
        signal_count: u32::from(has_sem),
        signals: if has_sem {
            signal_semaphore as *const VkSemaphore
        } else {
            std::ptr::null()
        },
    }
}

/// Tracks wait-semaphore consumption and chaining across mixed virtual + real
/// `vkQueuePresentKHR` batches so the game's original wait semaphores are consumed
/// exactly once and downstream swapchains in the same batch serialize behind the
/// previous item's `done_semaphore`.
pub struct PresentWaitChain {
    orig_wait_count: u32,
    orig_waits: *const VkSemaphore,
    orig_consumed: bool,
    carry_sem: Option<VkSemaphore>,
}

/// Stack-owned wait-semaphore state for a single step in a [`PresentWaitChain`].
/// Keep this value alive for the duration of the step so [`Self::waits`] remains valid.
pub struct PresentWaitStep {
    orig_wait_count: u32,
    orig_waits: *const VkSemaphore,
    orig_consumed: bool,
    carried: Option<VkSemaphore>,
}

impl PresentWaitStep {
    /// Returns `(wait_semaphore_count, p_wait_semaphores)` for this step.
    /// The returned pointer is valid as long as `self` (and the original present info)
    /// remain alive and unmoved.
    pub fn waits(&self) -> (u32, *const VkSemaphore) {
        if !self.orig_consumed {
            if self.orig_waits.is_null() {
                (0, std::ptr::null())
            } else {
                (self.orig_wait_count, self.orig_waits)
            }
        } else if let Some(ref sem) = self.carried {
            (1, sem as *const VkSemaphore)
        } else {
            (0, std::ptr::null())
        }
    }

    /// Returns `true` if the game's original wait semaphores were already consumed by an
    /// earlier step.
    pub fn orig_consumed(&self) -> bool {
        self.orig_consumed
    }
}

impl PresentWaitChain {
    /// Creates a new wait-semaphore chain for a present batch with `orig_wait_count`
    /// semaphores at `orig_waits`.
    pub fn new(orig_wait_count: u32, orig_waits: *const VkSemaphore) -> Self {
        Self {
            orig_wait_count,
            orig_waits,
            orig_consumed: false,
            carry_sem: None,
        }
    }

    /// Returns `true` when the `v_pos`-th virtual swapchain (of `virtual_count`) must
    /// signal a `done_semaphore` for a subsequent virtual or real swapchain in the batch.
    #[inline]
    pub const fn needs_signal_sem(v_pos: usize, virtual_count: usize, has_real: bool) -> bool {
        has_real || (v_pos + 1 < virtual_count)
    }

    /// Begins the next step in the batch, taking ownership of any carried semaphore.
    pub fn begin_step(&mut self) -> PresentWaitStep {
        let carried = if self.orig_consumed {
            self.carry_sem.take()
        } else {
            None
        };
        PresentWaitStep {
            orig_wait_count: self.orig_wait_count,
            orig_waits: self.orig_waits,
            orig_consumed: self.orig_consumed,
            carried,
        }
    }

    /// Completes a step started by [`Self::begin_step`].
    ///
    /// - When `consumed` is `true`, marks the original wait semaphores consumed and
    ///   carries `next_sem` forward to the next step.
    /// - When `consumed` is `false`, preserves any previously carried semaphore so a
    ///   failed or skipped swapchain never drops synchronization for later items.
    pub fn finish_step(
        &mut self,
        step: PresentWaitStep,
        consumed: bool,
        next_sem: Option<VkSemaphore>,
    ) {
        if consumed {
            self.orig_consumed = true;
            self.carry_sem = next_sem;
        } else if step.carried.is_some() {
            self.carry_sem = step.carried;
        }
    }
}

/// Pre-populated `PRESENT_SRC_KHR -> GENERAL` + external queue-family ownership release
/// barrier and pipeline stage masks for a virtual swapchain present submit.
pub struct PresentReleaseBarrier {
    pub src_stage_mask: VkFlags,
    pub dst_stage_mask: VkFlags,
    pub barrier: VkImageMemoryBarrier,
}

impl PresentReleaseBarrier {
    /// Builds the virtual-swapchain present release barrier for `image`.
    pub fn new(
        image: VkImage,
        image_usage: VkFlags,
        is_concurrent: bool,
        queue_family: u32,
    ) -> Self {
        let (src_stage_mask, src_access_mask) = present_barrier_masks(image_usage);
        let barrier = VkImageMemoryBarrier {
            s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
            p_next: std::ptr::null(),
            src_access_mask,
            dst_access_mask: 0,
            old_layout: VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
            new_layout: VK_IMAGE_LAYOUT_GENERAL,
            src_queue_family_index: present_release_src_queue_family(is_concurrent, queue_family),
            dst_queue_family_index: VK_QUEUE_FAMILY_EXTERNAL,
            image,
            subresource_range: color_subresource_range(),
        };
        Self {
            src_stage_mask,
            dst_stage_mask: VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
            barrier,
        }
    }

    /// Converts the barrier to the compact `vk_ffi::raw::ImageBarrier` layout used by
    /// `hook_video`.
    pub fn to_raw(&self) -> raw::ImageBarrier {
        to_raw_image_barrier(&self.barrier)
    }
}

/// Stack-first storage for `VkSubmitInfo::pWaitDstStageMask` (avoids heap allocation for
/// the common `<= 16` wait-semaphore case while supporting arbitrarily large wait lists).
pub struct PresentWaitStages {
    count: u32,
    stack: [VkFlags; INLINE_WAIT_STAGES],
    heap: Vec<VkFlags>,
}

impl PresentWaitStages {
    /// Builds a wait-stage array repeating `stage_mask` for `wait_count` wait semaphores
    /// (empty when `!has_waits` or `wait_count == 0`).
    pub fn new(wait_count: u32, has_waits: bool, stage_mask: VkFlags) -> Self {
        let count = if has_waits { wait_count } else { 0 };
        let heap = if (count as usize) > INLINE_WAIT_STAGES {
            vec![stage_mask; count as usize]
        } else {
            Vec::new()
        };
        Self {
            count,
            stack: [stage_mask; INLINE_WAIT_STAGES],
            heap,
        }
    }

    /// Number of active wait-stage entries.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// Returns the active wait-stage slice.
    pub fn as_slice(&self) -> &[VkFlags] {
        if self.count == 0 {
            &[]
        } else if !self.heap.is_empty() {
            &self.heap
        } else {
            &self.stack[..self.count as usize]
        }
    }

    /// Returns a pointer suitable for `VkSubmitInfo::pWaitDstStageMask` (null when empty).
    pub fn as_ptr(&self) -> *const VkFlags {
        if self.count == 0 {
            std::ptr::null()
        } else if !self.heap.is_empty() {
            self.heap.as_ptr()
        } else {
            self.stack.as_ptr()
        }
    }
}

/// Combines per-swapchain `vkQueuePresentKHR` results according to Vulkan precedence:
/// the first negative error code wins; otherwise the first non-`VK_SUCCESS` positive status
/// (such as `VK_SUBOPTIMAL_KHR`) wins over `VK_SUCCESS`.
pub fn merge_present_result(acc: VkResult, item: VkResult) -> VkResult {
    if acc < 0 {
        acc
    } else if item < 0 {
        item
    } else if acc != VK_SUCCESS {
        acc
    } else {
        item
    }
}

/// Extracts `VkImageFormatListCreateInfo::pViewFormats` from a Vulkan `pNext` chain
/// (bounded to 64 chain links and 64 format entries).
///
/// # Safety
/// Every non-null node reachable from `p_next` must be a valid `VkBaseInStructure`.
/// Any node whose `s_type == VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO` must be a
/// valid `VkImageFormatListCreateInfo` whose `p_view_formats` pointer is valid for
/// `view_format_count` reads when non-null.
pub unsafe fn extract_image_format_list(p_next: *const c_void) -> Vec<VkFormat> {
    let mut cur = p_next.cast::<VkBaseInStructure>();
    for _ in 0..MAX_PNEXT_CHAIN_DEPTH {
        if cur.is_null() {
            return Vec::new();
        }
        if unsafe { (*cur).s_type } == VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO {
            let list = cur.cast::<VkImageFormatListCreateInfo>();
            let count = unsafe { (*list).view_format_count } as usize;
            let ptr = unsafe { (*list).p_view_formats };
            if count > 0 && !ptr.is_null() {
                let bounded = count.min(MAX_VIEW_FORMATS);
                return (0..bounded).map(|i| unsafe { *ptr.add(i) }).collect();
            }
            return Vec::new();
        }
        cur = unsafe { (*cur).p_next };
    }
    Vec::new()
}

/// Extracts the non-null `VkFence` at `batch_index` from a `VkSwapchainPresentFenceInfoEXT`
/// (or `VK_KHR_swapchain_maintenance1` alias) node in `VkPresentInfoKHR::pNext`.
///
/// # Safety
/// Every non-null node reachable from `p_next` must be a valid `VkBaseInStructure`.
/// Any node with `s_type == VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT` must be a
/// valid `VkSwapchainPresentFenceInfoEXT` whose `p_fences` pointer is valid for
/// `swapchain_count` reads when non-null.
pub unsafe fn extract_present_fence(p_next: *const c_void, batch_index: usize) -> Option<VkFence> {
    let mut cur = p_next.cast::<VkBaseInStructure>();
    for _ in 0..MAX_PNEXT_CHAIN_DEPTH {
        if cur.is_null() {
            return None;
        }
        if unsafe { (*cur).s_type } == VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT {
            let info = cur.cast::<VkSwapchainPresentFenceInfoEXT>();
            let count = unsafe { (*info).swapchain_count } as usize;
            let ptr = unsafe { (*info).p_fences };
            if batch_index < count && !ptr.is_null() {
                let fence = unsafe { *ptr.add(batch_index) };
                if fence != 0 {
                    return Some(fence);
                }
            }
            return None;
        }
        cur = unsafe { (*cur).p_next };
    }
    None
}

/// Extracts the `VkSwapchainKHR` from a chained `VkSwapchainCalibratedTimestampInfoEXT`
/// in `VkCalibratedTimestampInfoKHR::pNext`, if present.
///
/// # Safety
/// Every non-null node reachable from `p_next` must be a valid `VkBaseInStructure`.
pub unsafe fn calibrated_timestamp_swapchain(p_next: *const c_void) -> Option<VkSwapchainKHR> {
    let mut cur = p_next.cast::<VkBaseInStructure>();
    for _ in 0..MAX_PNEXT_CHAIN_DEPTH {
        if cur.is_null() {
            return None;
        }
        if unsafe { (*cur).s_type } == VK_STRUCTURE_TYPE_SWAPCHAIN_CALIBRATED_TIMESTAMP_INFO_EXT {
            let info = cur.cast::<VkSwapchainCalibratedTimestampInfoEXT>();
            let sc = unsafe { (*info).swapchain };
            return (sc != 0).then_some(sc);
        }
        cur = unsafe { (*cur).p_next };
    }
    None
}

fn is_per_swapchain_present_pnext(s_type: u32) -> bool {
    matches!(
        s_type,
        VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT
            | VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_MODE_INFO_EXT
            | VK_STRUCTURE_TYPE_PRESENT_ID_KHR
            | VK_STRUCTURE_TYPE_PRESENT_ID_2_KHR
            | VK_STRUCTURE_TYPE_PRESENT_REGIONS_KHR
            | VK_STRUCTURE_TYPE_PRESENT_TIMES_INFO_GOOGLE
            | VK_STRUCTURE_TYPE_PRESENT_TIMINGS_INFO_EXT
            | VK_STRUCTURE_TYPE_DEVICE_GROUP_PRESENT_INFO_KHR
    )
}

/// Owns sliced copies of per-swapchain `VkPresentInfoKHR::pNext` structs for the real-ICD
/// subset (`real_indices`) of a mixed virtual + real `vkQueuePresentKHR` batch.
///
/// If `orig_p_next` contains no per-swapchain structs, `as_ptr()` returns `orig_p_next`
/// unchanged without allocating. Otherwise, it returns a newly linked chain of sliced
/// copies (preserving any trailing non-per-swapchain suffix after the last per-swapchain
/// node, and dropping unsupported per-swapchain structs such as `VkPresentRegionsKHR`,
/// `VkPresentTimesInfoGOOGLE`, or `VkDeviceGroupPresentInfoKHR` rather than forwarding
/// mismatched `swapchainCount` arrays).
pub struct PresentPNextSlice {
    head: *const c_void,
    // Heap-allocated via `Box::into_raw` so moving vectors/structs never invalidates
    // raw `head` / `p_next` pointers under Stacked Borrows / `Box` `noalias` rules.
    fence_nodes: Vec<(*mut VkSwapchainPresentFenceInfoEXT, Vec<VkFence>)>,
    mode_nodes: Vec<(*mut VkSwapchainPresentModeInfoEXT, Vec<u32>)>,
    id_nodes: Vec<(*mut VkPresentIdKHR, Vec<u64>)>,
}

impl Drop for PresentPNextSlice {
    fn drop(&mut self) {
        for (ptr, _) in self.fence_nodes.drain(..) {
            unsafe { drop(Box::from_raw(ptr)) };
        }
        for (ptr, _) in self.mode_nodes.drain(..) {
            unsafe { drop(Box::from_raw(ptr)) };
        }
        for (ptr, _) in self.id_nodes.drain(..) {
            unsafe { drop(Box::from_raw(ptr)) };
        }
    }
}

impl PresentPNextSlice {
    /// Builds a sliced `pNext` chain for `real_indices` from `orig_p_next`.
    ///
    /// # Safety
    /// Every non-null node reachable from `orig_p_next` must be a valid `VkBaseInStructure`,
    /// and any recognized per-swapchain struct must have valid pointers for its `swapchain_count`.
    pub unsafe fn new(orig_p_next: *const c_void, real_indices: &[usize]) -> Self {
        if orig_p_next.is_null() {
            return Self {
                head: std::ptr::null(),
                fence_nodes: Vec::new(),
                mode_nodes: Vec::new(),
                id_nodes: Vec::new(),
            };
        }

        let mut has_per_swapchain = false;
        let mut trailing_suffix: *const c_void = std::ptr::null();
        let mut cur = orig_p_next.cast::<VkBaseInStructure>();
        for _ in 0..MAX_PNEXT_CHAIN_DEPTH {
            if cur.is_null() {
                break;
            }
            let next = unsafe { (*cur).p_next };
            if is_per_swapchain_present_pnext(unsafe { (*cur).s_type }) {
                has_per_swapchain = true;
                trailing_suffix = next.cast::<c_void>();
            }
            cur = next;
        }
        if !has_per_swapchain {
            return Self {
                head: orig_p_next,
                fence_nodes: Vec::new(),
                mode_nodes: Vec::new(),
                id_nodes: Vec::new(),
            };
        }

        let mut head: *const c_void = trailing_suffix;
        let mut fence_nodes = Vec::new();
        let mut mode_nodes = Vec::new();
        let mut id_nodes = Vec::new();

        let mut cur = orig_p_next.cast::<VkBaseInStructure>();
        for _ in 0..MAX_PNEXT_CHAIN_DEPTH {
            if cur.is_null() {
                break;
            }
            let s_type = unsafe { (*cur).s_type };
            match s_type {
                VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT => {
                    let src = cur.cast::<VkSwapchainPresentFenceInfoEXT>();
                    let src_count = unsafe { (*src).swapchain_count } as usize;
                    let src_ptr = unsafe { (*src).p_fences };
                    let buf: Vec<VkFence> = real_indices
                        .iter()
                        .map(|&idx| {
                            if idx < src_count && !src_ptr.is_null() {
                                unsafe { *src_ptr.add(idx) }
                            } else {
                                0
                            }
                        })
                        .collect();
                    let p_fences = if buf.is_empty() {
                        std::ptr::null()
                    } else {
                        buf.as_ptr()
                    };
                    let ptr = Box::into_raw(Box::new(VkSwapchainPresentFenceInfoEXT {
                        s_type,
                        p_next: head,
                        swapchain_count: buf.len() as u32,
                        p_fences,
                    }));
                    head = ptr.cast::<c_void>();
                    fence_nodes.push((ptr, buf));
                }
                VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_MODE_INFO_EXT => {
                    let src = cur.cast::<VkSwapchainPresentModeInfoEXT>();
                    let src_count = unsafe { (*src).swapchain_count } as usize;
                    let src_ptr = unsafe { (*src).p_present_modes };
                    let buf: Vec<u32> = real_indices
                        .iter()
                        .map(|&idx| {
                            if idx < src_count && !src_ptr.is_null() {
                                unsafe { *src_ptr.add(idx) }
                            } else {
                                0
                            }
                        })
                        .collect();
                    let p_present_modes = if buf.is_empty() {
                        std::ptr::null()
                    } else {
                        buf.as_ptr()
                    };
                    let ptr = Box::into_raw(Box::new(VkSwapchainPresentModeInfoEXT {
                        s_type,
                        p_next: head,
                        swapchain_count: buf.len() as u32,
                        p_present_modes,
                    }));
                    head = ptr.cast::<c_void>();
                    mode_nodes.push((ptr, buf));
                }
                VK_STRUCTURE_TYPE_PRESENT_ID_KHR | VK_STRUCTURE_TYPE_PRESENT_ID_2_KHR => {
                    let src = cur.cast::<VkPresentIdKHR>();
                    let src_count = unsafe { (*src).swapchain_count } as usize;
                    let src_ptr = unsafe { (*src).p_present_ids };
                    let buf: Vec<u64> = real_indices
                        .iter()
                        .map(|&idx| {
                            if idx < src_count && !src_ptr.is_null() {
                                unsafe { *src_ptr.add(idx) }
                            } else {
                                0
                            }
                        })
                        .collect();
                    let p_present_ids = if buf.is_empty() {
                        std::ptr::null()
                    } else {
                        buf.as_ptr()
                    };
                    let ptr = Box::into_raw(Box::new(VkPresentIdKHR {
                        s_type,
                        p_next: head,
                        swapchain_count: buf.len() as u32,
                        p_present_ids,
                    }));
                    head = ptr.cast::<c_void>();
                    id_nodes.push((ptr, buf));
                }
                _ => {}
            }
            cur = unsafe { (*cur).p_next };
        }

        Self {
            head,
            fence_nodes,
            mode_nodes,
            id_nodes,
        }
    }

    /// Returns the sliced `pNext` head pointer valid for the lifetime of `self`.
    pub fn as_ptr(&self) -> *const c_void {
        self.head
    }
}

/// Implements `vkGetSwapchainImagesKHR` count/array/`VK_INCOMPLETE` semantics.
///
/// # Safety
/// If `p_count` is non-null, it must be valid for reads and writes. If `p_images` is
/// non-null, it must point to at least `*p_count` writable `VkImage` elements.
pub unsafe fn copy_swapchain_images(
    images: &[VkImage],
    p_count: *mut u32,
    p_images: *mut VkImage,
) -> VkResult {
    if p_count.is_null() {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    let total = images.len();
    if p_images.is_null() {
        unsafe { *p_count = total as u32 };
        return VK_SUCCESS;
    }
    let cap = unsafe { *p_count } as usize;
    let to_write = cap.min(total);
    for (i, &img) in images.iter().take(to_write).enumerate() {
        unsafe { *p_images.add(i) = img };
    }
    unsafe { *p_count = to_write as u32 };
    if to_write < total {
        VK_INCOMPLETE
    } else {
        VK_SUCCESS
    }
}

// Retained for non-virtual capture rings (`vk_layer/src/capture.rs`, `hook_video/src/video/vkcapture.rs`).
pub use crate::swapchain_lifecycle::pick_round_robin_slot;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vk_ffi::{
        VK_ACCESS_MEMORY_WRITE_BIT, VK_ERROR_OUT_OF_DATE_KHR, VK_IMAGE_USAGE_SAMPLED_BIT,
        VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
        VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_SUBOPTIMAL_KHR,
        VK_SWAPCHAIN_CREATE_PROTECTED_BIT_KHR,
        VK_SWAPCHAIN_CREATE_SPLIT_INSTANCE_BIND_REGIONS_BIT_KHR,
    };
    use std::ptr;

    #[test]
    fn enabled_val_parses_kill_switch_values() {
        assert!(is_virtual_swapchain_enabled_val(None));
        assert!(is_virtual_swapchain_enabled_val(Some("")));
        assert!(is_virtual_swapchain_enabled_val(Some("  ")));
        assert!(is_virtual_swapchain_enabled_val(Some("1")));
        assert!(is_virtual_swapchain_enabled_val(Some("true")));
        assert!(is_virtual_swapchain_enabled_val(Some("on")));
        assert!(!is_virtual_swapchain_enabled_val(Some("0")));
        assert!(!is_virtual_swapchain_enabled_val(Some(" 0 ")));
        assert!(!is_virtual_swapchain_enabled_val(Some("false")));
        assert!(!is_virtual_swapchain_enabled_val(Some("FALSE")));
        assert!(!is_virtual_swapchain_enabled_val(Some("off")));
        assert!(!is_virtual_swapchain_enabled_val(Some(" no ")));
    }

    #[test]
    fn format_pair_and_full_eligibility_cover_supported_and_rejected_cases() {
        assert_eq!(virtual_swapchain_format_pair(44), Some((87, 44)));
        assert_eq!(virtual_swapchain_format_pair(50), Some((87, 44)));
        assert_eq!(virtual_swapchain_format_pair(37), Some((28, 37)));
        assert_eq!(virtual_swapchain_format_pair(43), Some((28, 37)));
        assert_eq!(virtual_swapchain_format_pair(64), Some((24, 64)));
        assert_eq!(virtual_swapchain_format_pair(97), Some((10, 97)));
        for bad in [0u32, 4, 58, 100, 122, 9999] {
            assert_eq!(virtual_swapchain_format_pair(bad), None);
            assert!(!is_virtual_swapchain_format_supported(bad));
        }

        let base = VirtualSwapchainGeometry {
            width: 1280,
            height: 720,
            array_layers: 1,
            min_image_count: SLOTS as u32,
            image_usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            flags: 0,
            sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
            queue_family_index_count: 0,
            has_queue_family_indices: false,
        };
        for fmt in [44u32, 50, 37, 43, 64, 97] {
            assert!(is_virtual_swapchain_eligible(fmt, base));
        }
        assert!(!is_virtual_swapchain_eligible(9999, base));
    }

    #[test]
    fn geometry_eligibility_checks_bounds_flags_and_sharing() {
        let base = VirtualSwapchainGeometry {
            width: 1280,
            height: 720,
            array_layers: 1,
            min_image_count: SLOTS as u32,
            image_usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            flags: 0,
            sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
            queue_family_index_count: 0,
            has_queue_family_indices: false,
        };
        assert!(is_virtual_swapchain_geometry_eligible(base));
        assert!(is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry {
                width: MAX_VIRTUAL_SWAPCHAIN_DIMENSION,
                height: MAX_VIRTUAL_SWAPCHAIN_DIMENSION,
                flags: VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR,
                ..base
            }
        ));
        assert!(!is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry { width: 0, ..base }
        ));
        assert!(!is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry {
                height: MAX_VIRTUAL_SWAPCHAIN_DIMENSION + 1,
                ..base
            }
        ));
        assert!(!is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry {
                array_layers: 2,
                ..base
            }
        ));
        assert!(!is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry {
                min_image_count: SLOTS as u32 + 1,
                ..base
            }
        ));
        assert!(!is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry {
                image_usage: 0,
                ..base
            }
        ));
        assert!(!is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry {
                flags: VK_SWAPCHAIN_CREATE_PROTECTED_BIT_KHR,
                ..base
            }
        ));
        assert!(!is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry {
                flags: VK_SWAPCHAIN_CREATE_SPLIT_INSTANCE_BIND_REGIONS_BIT_KHR,
                ..base
            }
        ));
        assert!(!is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry {
                sharing_mode: VK_SHARING_MODE_CONCURRENT,
                queue_family_index_count: 1,
                has_queue_family_indices: true,
                ..base
            }
        ));
        assert!(!is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry {
                sharing_mode: VK_SHARING_MODE_CONCURRENT,
                queue_family_index_count: 2,
                has_queue_family_indices: false,
                ..base
            }
        ));
        assert!(is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry {
                sharing_mode: VK_SHARING_MODE_CONCURRENT,
                queue_family_index_count: 2,
                has_queue_family_indices: true,
                ..base
            }
        ));
        assert!(!is_virtual_swapchain_geometry_eligible(
            VirtualSwapchainGeometry {
                sharing_mode: 2,
                ..base
            }
        ));
    }

    #[test]
    fn virtual_image_usage_preserves_flags_and_optionally_adds_color_attachment() {
        assert_eq!(
            virtual_image_usage(VK_IMAGE_USAGE_TRANSFER_DST_BIT, false),
            VK_IMAGE_USAGE_TRANSFER_DST_BIT
        );
        assert_eq!(
            virtual_image_usage(VK_IMAGE_USAGE_TRANSFER_DST_BIT, true),
            VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
        );
        let full = VK_IMAGE_USAGE_TRANSFER_SRC_BIT
            | VK_IMAGE_USAGE_TRANSFER_DST_BIT
            | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
            | VK_IMAGE_USAGE_STORAGE_BIT;
        assert_eq!(virtual_image_usage(full, true), full);
        assert_eq!(virtual_image_usage(full, false), full);
    }

    #[test]
    fn extract_virtual_image_params_handles_mutable_and_concurrent_caps() {
        let formats = [44u32, 50u32];
        let list = VkImageFormatListCreateInfo {
            s_type: VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO,
            p_next: ptr::null(),
            view_format_count: formats.len() as u32,
            p_view_formats: formats.as_ptr(),
        };
        let list_ptr = (&list as *const VkImageFormatListCreateInfo).cast::<c_void>();
        let qf = [0u32, 2u32, 3u32];

        // Non-mutable EXCLUSIVE ignores pNext format list and queue families.
        let p_excl = unsafe {
            extract_virtual_image_params(
                0,
                list_ptr,
                VK_SHARING_MODE_EXCLUSIVE,
                qf.len() as u32,
                qf.as_ptr(),
            )
        };
        assert_eq!(p_excl.image_flags, 0);
        assert!(p_excl.view_formats.is_empty());
        assert!(p_excl.queue_families.is_empty());
        assert!(!p_excl.is_concurrent);

        // Mutable CONCURRENT extracts both format list and queue families.
        let p_conc = unsafe {
            extract_virtual_image_params(
                VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR,
                list_ptr,
                VK_SHARING_MODE_CONCURRENT,
                qf.len() as u32,
                qf.as_ptr(),
            )
        };
        assert_eq!(p_conc.image_flags, VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT);
        assert_eq!(p_conc.view_formats, vec![44, 50]);
        assert_eq!(p_conc.queue_families, vec![0, 2, 3]);
        assert!(p_conc.is_concurrent);

        // CONCURRENT with null pointer or oversized count is bounded safely.
        let p_null = unsafe {
            extract_virtual_image_params(0, ptr::null(), VK_SHARING_MODE_CONCURRENT, 4, ptr::null())
        };
        assert!(p_null.is_concurrent);
        assert!(p_null.queue_families.is_empty());

        let many = [7u32; 24];
        let p_cap = unsafe {
            extract_virtual_image_params(
                0,
                ptr::null(),
                VK_SHARING_MODE_CONCURRENT,
                many.len() as u32,
                many.as_ptr(),
            )
        };
        assert_eq!(p_cap.queue_families.len(), MAX_CONCURRENT_QUEUE_FAMILIES);
    }

    #[test]
    fn present_barrier_masks_narrows_by_image_usage() {
        let base_stage =
            VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT | VK_PIPELINE_STAGE_TRANSFER_BIT;
        let base_access = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT | VK_ACCESS_TRANSFER_WRITE_BIT;
        let storage_stage =
            base_stage | VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT;
        let storage_access = base_access | VK_ACCESS_SHADER_WRITE_BIT;

        assert_eq!(
            present_barrier_masks(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT),
            (base_stage, base_access)
        );
        assert_eq!(
            present_barrier_masks(
                VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                    | VK_IMAGE_USAGE_TRANSFER_DST_BIT
                    | VK_IMAGE_USAGE_SAMPLED_BIT
            ),
            (base_stage, base_access)
        );
        assert_eq!(
            present_barrier_masks(VK_IMAGE_USAGE_STORAGE_BIT),
            (storage_stage, storage_access)
        );
        assert_eq!(
            present_barrier_masks(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_STORAGE_BIT),
            (storage_stage, storage_access)
        );
        assert_eq!(storage_stage & VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0);
        assert_eq!(storage_access & VK_ACCESS_MEMORY_WRITE_BIT, 0);
    }

    #[test]
    fn present_release_queue_family_uses_ignored_for_concurrent() {
        assert_eq!(present_release_src_queue_family(false, 2), 2);
        assert_eq!(
            present_release_src_queue_family(true, 2),
            VK_QUEUE_FAMILY_IGNORED
        );
    }

    #[test]
    fn present_release_barrier_populates_both_typed_and_raw_layouts() {
        let excl = PresentReleaseBarrier::new(
            0xABCD,
            VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_STORAGE_BIT,
            false,
            3,
        );
        let (exp_stage, exp_access) =
            present_barrier_masks(VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_STORAGE_BIT);
        assert_eq!(excl.src_stage_mask, exp_stage);
        assert_eq!(excl.dst_stage_mask, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT);
        assert_eq!(excl.barrier.s_type, VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER);
        assert!(excl.barrier.p_next.is_null());
        assert_eq!(excl.barrier.src_access_mask, exp_access);
        assert_eq!(excl.barrier.dst_access_mask, 0);
        assert_eq!(excl.barrier.old_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
        assert_eq!(excl.barrier.new_layout, VK_IMAGE_LAYOUT_GENERAL);
        assert_eq!(excl.barrier.src_queue_family_index, 3);
        assert_eq!(
            excl.barrier.dst_queue_family_index,
            VK_QUEUE_FAMILY_EXTERNAL
        );
        assert_eq!(excl.barrier.image, 0xABCD);
        assert_eq!(
            excl.barrier.subresource_range.aspect_mask,
            VK_IMAGE_ASPECT_COLOR_BIT
        );

        let raw_b = excl.to_raw();
        assert_eq!(raw_b.s_type, VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER);
        assert_eq!(raw_b.next, 0);
        assert_eq!(raw_b.src_access, exp_access);
        assert_eq!(raw_b.dst_access, 0);
        assert_eq!(raw_b.old_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
        assert_eq!(raw_b.new_layout, VK_IMAGE_LAYOUT_GENERAL);
        assert_eq!(raw_b.src_family, 3);
        assert_eq!(raw_b.dst_family, VK_QUEUE_FAMILY_EXTERNAL);
        assert_eq!(raw_b.image, 0xABCD);
        assert_eq!(raw_b.aspect, VK_IMAGE_ASPECT_COLOR_BIT);
        assert_eq!(raw_b.mips, 1);
        assert_eq!(raw_b.layers, 1);

        let conc = PresentReleaseBarrier::new(0x1234, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, true, 3);
        assert_eq!(conc.barrier.src_queue_family_index, VK_QUEUE_FAMILY_IGNORED);
        assert_eq!(conc.to_raw().src_family, VK_QUEUE_FAMILY_IGNORED);
    }

    #[test]
    fn present_wait_stages_handles_empty_inline_and_heap_counts() {
        let empty = PresentWaitStages::new(3, false, 0x1234);
        assert_eq!(empty.count(), 0);
        assert!(empty.as_slice().is_empty());
        assert!(empty.as_ptr().is_null());

        let zero = PresentWaitStages::new(0, true, 0x1234);
        assert_eq!(zero.count(), 0);
        assert!(zero.as_ptr().is_null());

        let small = PresentWaitStages::new(4, true, 0x5678);
        assert_eq!(small.count(), 4);
        assert_eq!(small.as_slice(), &[0x5678; 4]);
        assert!(!small.as_ptr().is_null());

        let large = PresentWaitStages::new(20, true, 0x9ABC);
        assert_eq!(large.count(), 20);
        assert_eq!(large.as_slice(), &[0x9ABC; 20]);
        assert!(!large.as_ptr().is_null());
    }

    #[test]
    fn merge_present_result_enforces_vulkan_precedence() {
        assert_eq!(merge_present_result(VK_SUCCESS, VK_SUCCESS), VK_SUCCESS);
        assert_eq!(
            merge_present_result(VK_SUCCESS, VK_ERROR_OUT_OF_DATE_KHR),
            VK_ERROR_OUT_OF_DATE_KHR
        );
        assert_eq!(
            merge_present_result(VK_ERROR_OUT_OF_DATE_KHR, VK_SUCCESS),
            VK_ERROR_OUT_OF_DATE_KHR
        );
        assert_eq!(
            merge_present_result(VK_ERROR_INITIALIZATION_FAILED, VK_ERROR_OUT_OF_DATE_KHR),
            VK_ERROR_INITIALIZATION_FAILED
        );
        assert_eq!(
            merge_present_result(VK_SUCCESS, VK_SUBOPTIMAL_KHR),
            VK_SUBOPTIMAL_KHR
        );
        assert_eq!(
            merge_present_result(VK_SUBOPTIMAL_KHR, VK_SUCCESS),
            VK_SUBOPTIMAL_KHR
        );
        assert_eq!(
            merge_present_result(VK_SUBOPTIMAL_KHR, VK_ERROR_OUT_OF_DATE_KHR),
            VK_ERROR_OUT_OF_DATE_KHR
        );
    }

    #[test]
    fn extract_image_format_list_walks_pnext_chain() {
        assert!(unsafe { extract_image_format_list(ptr::null()) }.is_empty());

        let formats = [44u32, 50u32];
        let list = VkImageFormatListCreateInfo {
            s_type: VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO,
            p_next: ptr::null(),
            view_format_count: formats.len() as u32,
            p_view_formats: formats.as_ptr(),
        };
        let head = VkBaseInStructure {
            s_type: 999,
            p_next: (&list as *const VkImageFormatListCreateInfo).cast::<VkBaseInStructure>(),
        };
        let extracted = unsafe {
            extract_image_format_list((&head as *const VkBaseInStructure).cast::<c_void>())
        };
        assert_eq!(extracted, vec![44, 50]);
    }

    #[test]
    fn copy_swapchain_images_follows_vulkan_contract() {
        let imgs = [101u64, 202, 303];
        assert_eq!(
            unsafe { copy_swapchain_images(&imgs, ptr::null_mut(), ptr::null_mut()) },
            VK_ERROR_INITIALIZATION_FAILED
        );

        let mut count = 0u32;
        assert_eq!(
            unsafe { copy_swapchain_images(&imgs, &mut count, ptr::null_mut()) },
            VK_SUCCESS
        );
        assert_eq!(count, 3);

        let mut partial = [0u64; 2];
        let mut pcount = 2u32;
        assert_eq!(
            unsafe { copy_swapchain_images(&imgs, &mut pcount, partial.as_mut_ptr()) },
            VK_INCOMPLETE
        );
        assert_eq!(pcount, 2);
        assert_eq!(partial, [101, 202]);

        let mut full = [0u64; 4];
        let mut fcount = 4u32;
        assert_eq!(
            unsafe { copy_swapchain_images(&imgs, &mut fcount, full.as_mut_ptr()) },
            VK_SUCCESS
        );
        assert_eq!(fcount, 3);
        assert_eq!(&full[..3], &imgs);
    }

    #[test]
    fn memory_type_selection_handles_device_local_readback_and_bounds() {
        let mut props = VkPhysicalDeviceMemoryProperties {
            memory_type_count: 4,
            ..Default::default()
        };
        // 0: host visible + coherent (uncached)
        props.memory_types[0].property_flags =
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        // 1: device local
        props.memory_types[1].property_flags = VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
        // 2: host visible + cached (non-coherent)
        props.memory_types[2].property_flags =
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
        // 3: host visible + coherent + cached
        props.memory_types[3].property_flags = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT
            | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT
            | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;

        // Device-local preferred over earlier compatible non-device-local type.
        assert_eq!(find_device_local_memory_type(&props, 0b0011), Some(1));
        // Falls back to non-device-local when no device-local bit is allowed.
        assert_eq!(find_device_local_memory_type(&props, 0b0001), Some(0));
        // Zero mask returns None.
        assert_eq!(find_device_local_memory_type(&props, 0), None);

        // Readback preference order: cached+coherent > cached > uncached coherent.
        assert_eq!(find_readback_memory_type(&props, 0b1111), Some((3, true)));
        assert_eq!(find_readback_memory_type(&props, 0b0101), Some((2, false)));
        assert_eq!(find_readback_memory_type(&props, 0b0001), Some((0, true)));
        assert_eq!(find_readback_memory_type(&props, 0b0010), None);

        // Oversized memory_type_count is clamped safely to VK_MAX_MEMORY_TYPES.
        props.memory_type_count = 99;
        assert_eq!(
            find_memory_type_with_flags(&props, 1 << 1, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT),
            Some(1)
        );
    }

    #[test]
    fn full_image_copy_and_capture_barriers_match_linux_and_windows_modes() {
        let copy = full_image_copy_2d(1920, 1080);
        assert_eq!(copy.src_subresource.aspect_mask, VK_IMAGE_ASPECT_COLOR_BIT);
        assert_eq!(copy.src_subresource.mip_level, 0);
        assert_eq!(copy.src_subresource.base_array_layer, 0);
        assert_eq!(copy.src_subresource.layer_count, 1);
        assert_eq!(copy.dst_subresource.aspect_mask, VK_IMAGE_ASPECT_COLOR_BIT);
        assert_eq!(copy.extent.width, 1920);
        assert_eq!(copy.extent.height, 1080);
        assert_eq!(copy.extent.depth, 1);

        // Linux DMA-BUF mode: dst pre-barrier uses IGNORED, src preserves MEMORY_READ.
        let linux_bars = CaptureCopyBarriers::new(0x111, 0x222, 3, false, true);
        assert_eq!(linux_bars.before[0].image, 0x111);
        assert_eq!(
            linux_bars.before[0].src_access_mask,
            VK_ACCESS_MEMORY_READ_BIT
        );
        assert_eq!(
            linux_bars.before[0].dst_access_mask,
            VK_ACCESS_TRANSFER_READ_BIT
        );
        assert_eq!(
            linux_bars.before[0].old_layout,
            VK_IMAGE_LAYOUT_PRESENT_SRC_KHR
        );
        assert_eq!(
            linux_bars.before[0].new_layout,
            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL
        );
        assert_eq!(linux_bars.before[1].image, 0x222);
        assert_eq!(
            linux_bars.before[1].src_queue_family_index,
            VK_QUEUE_FAMILY_IGNORED
        );
        assert_eq!(
            linux_bars.before[1].dst_queue_family_index,
            VK_QUEUE_FAMILY_IGNORED
        );
        assert_eq!(linux_bars.after[0].image, 0x222);
        assert_eq!(linux_bars.after[0].src_queue_family_index, 3);
        assert_eq!(
            linux_bars.after[0].dst_queue_family_index,
            VK_QUEUE_FAMILY_EXTERNAL
        );
        assert_eq!(linux_bars.after[0].new_layout, VK_IMAGE_LAYOUT_GENERAL);
        assert_eq!(
            linux_bars.after[1].dst_access_mask,
            VK_ACCESS_MEMORY_READ_BIT
        );

        // Windows D3D11 interop mode: dst pre-barrier acquires from EXTERNAL -> family,
        // and raw conversion matches every field.
        let win_bars = CaptureCopyBarriers::new(0x333, 0x444, 5, true, false);
        let (raw_before, raw_after) = win_bars.to_raw();
        assert_eq!(raw_before[0].image, 0x333);
        assert_eq!(raw_before[0].src_access, 0);
        assert_eq!(raw_before[1].image, 0x444);
        assert_eq!(raw_before[1].src_family, VK_QUEUE_FAMILY_EXTERNAL);
        assert_eq!(raw_before[1].dst_family, 5);
        assert_eq!(raw_after[0].image, 0x444);
        assert_eq!(raw_after[0].src_family, 5);
        assert_eq!(raw_after[0].dst_family, VK_QUEUE_FAMILY_EXTERNAL);
        assert_eq!(raw_after[1].image, 0x333);
        assert_eq!(raw_after[1].dst_access, 0);
    }

    #[test]
    fn readback_copy_barriers_and_empty_signal_submit_helpers() {
        let rb = ReadbackCopyBarriers::new(0x5555);
        assert_eq!(rb.before.old_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
        assert_eq!(rb.before.new_layout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        assert_eq!(rb.before.src_access_mask, 0);
        assert_eq!(rb.before.dst_access_mask, VK_ACCESS_TRANSFER_READ_BIT);
        assert_eq!(rb.before.src_queue_family_index, VK_QUEUE_FAMILY_IGNORED);
        assert_eq!(rb.before.dst_queue_family_index, VK_QUEUE_FAMILY_IGNORED);
        assert_eq!(rb.before.image, 0x5555);

        assert_eq!(rb.after.old_layout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        assert_eq!(rb.after.new_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
        assert_eq!(rb.after.src_access_mask, VK_ACCESS_TRANSFER_READ_BIT);
        assert_eq!(rb.after.dst_access_mask, 0);
        assert_eq!(rb.after.image, 0x5555);

        let (raw_before, raw_after) = rb.to_raw();
        assert_eq!(raw_before.old_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
        assert_eq!(raw_before.new_layout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        assert_eq!(raw_before.dst_access, VK_ACCESS_TRANSFER_READ_BIT);
        assert_eq!(raw_after.old_layout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        assert_eq!(raw_after.new_layout, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
        assert_eq!(raw_after.src_access, VK_ACCESS_TRANSFER_READ_BIT);

        let sem = 0xCAFEu64;
        let si = empty_signal_submit_info(&sem);
        assert_eq!(si.s_type, VK_STRUCTURE_TYPE_SUBMIT_INFO);
        assert_eq!(si.wait_semaphore_count, 0);
        assert_eq!(si.command_buffer_count, 0);
        assert_eq!(si.signal_semaphore_count, 1);
        assert_eq!(si.p_signal_semaphores, &sem as *const u64);

        let raw_si = empty_signal_raw_submit_info(&sem);
        assert_eq!(raw_si.s_type, VK_STRUCTURE_TYPE_SUBMIT_INFO);
        assert_eq!(raw_si.signal_count, 1);
        assert_eq!(raw_si.signals, &sem as *const u64);

        let zero = 0u64;
        let si_zero = empty_signal_submit_info(&zero);
        assert_eq!(si_zero.signal_semaphore_count, 0);
        assert!(si_zero.p_signal_semaphores.is_null());
        let raw_zero = empty_signal_raw_submit_info(&zero);
        assert_eq!(raw_zero.signal_count, 0);
        assert!(raw_zero.signals.is_null());
    }

    #[test]
    fn present_wait_chain_handles_mixed_batches_and_failure_preservation() {
        assert!(PresentWaitChain::needs_signal_sem(0, 2, false));
        assert!(!PresentWaitChain::needs_signal_sem(1, 2, false));
        assert!(PresentWaitChain::needs_signal_sem(0, 1, true));
        assert!(PresentWaitChain::needs_signal_sem(1, 2, true));

        let orig = [10u64, 20u64];
        let mut chain = PresentWaitChain::new(2, orig.as_ptr());

        // Step 0 fails before consuming waits -> original waits remain intact for Step 1.
        let s0 = chain.begin_step();
        assert!(!s0.orig_consumed());
        assert_eq!(s0.waits(), (2, orig.as_ptr()));
        chain.finish_step(s0, false, None);

        // Step 1 consumes original waits and produces done_sem = 100.
        let s1 = chain.begin_step();
        assert!(!s1.orig_consumed());
        assert_eq!(s1.waits(), (2, orig.as_ptr()));
        chain.finish_step(s1, true, Some(100));

        // Step 2 receives carried sem 100, fails without consuming -> sem 100 is preserved!
        let s2 = chain.begin_step();
        assert!(s2.orig_consumed());
        let (cnt2, ptr2) = s2.waits();
        assert_eq!(cnt2, 1);
        assert_eq!(unsafe { *ptr2 }, 100);
        chain.finish_step(s2, false, None);

        // Trailing real swapchain still receives carried sem 100.
        let s_real = chain.begin_step();
        assert!(s_real.orig_consumed());
        let (cnt_r, ptr_r) = s_real.waits();
        assert_eq!(cnt_r, 1);
        assert_eq!(unsafe { *ptr_r }, 100);
        chain.finish_step(s_real, true, None);

        // After final step with next_sem = None, subsequent steps see (0, null).
        let s_empty = chain.begin_step();
        assert!(s_empty.orig_consumed());
        assert_eq!(s_empty.waits(), (0, ptr::null()));

        // Null original pointer yields (0, null) even when orig_wait_count > 0.
        let mut null_chain = PresentWaitChain::new(3, ptr::null());
        let sn = null_chain.begin_step();
        assert_eq!(sn.waits(), (0, ptr::null()));
    }

    #[test]
    fn virtual_handle_allocator_and_old_swapchain_sanitization() {
        let alloc = VirtualHandleAllocator::new();
        assert_eq!(alloc.alloc(), VIRTUAL_SWAPCHAIN_HANDLE_BASE);
        assert_eq!(alloc.alloc(), VIRTUAL_SWAPCHAIN_HANDLE_BASE + 1);

        let mut next_id = 0u64;
        assert_eq!(
            next_virtual_swapchain_handle(&mut next_id),
            VIRTUAL_SWAPCHAIN_HANDLE_BASE
        );
        assert_eq!(next_id, VIRTUAL_SWAPCHAIN_HANDLE_BASE + 1);

        assert_eq!(sanitize_old_swapchain_handle(0x1234, true), 0);
        assert_eq!(sanitize_old_swapchain_handle(0x1234, false), 0x1234);
    }

    #[test]
    fn extract_present_fence_reads_indexed_fence_and_skips_null() {
        let fences = [0x1111u64, 0u64, 0x3333u64];
        let fence_info = VkSwapchainPresentFenceInfoEXT {
            s_type: VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT,
            p_next: ptr::null(),
            swapchain_count: fences.len() as u32,
            p_fences: fences.as_ptr(),
        };
        let wrapper = VkBaseInStructure {
            s_type: 9999,
            p_next: (&fence_info as *const VkSwapchainPresentFenceInfoEXT).cast(),
        };
        let p_next = (&wrapper as *const VkBaseInStructure).cast::<c_void>();

        unsafe {
            assert_eq!(extract_present_fence(ptr::null(), 0), None);
            assert_eq!(extract_present_fence(p_next, 0), Some(0x1111));
            assert_eq!(extract_present_fence(p_next, 1), None);
            assert_eq!(extract_present_fence(p_next, 2), Some(0x3333));
            assert_eq!(extract_present_fence(p_next, 3), None);
        }
    }

    #[test]
    fn present_pnext_slice_passthrough_and_subset_filtering() {
        let unrelated = VkBaseInStructure {
            s_type: 12345,
            p_next: ptr::null(),
        };
        let unrelated_ptr = (&unrelated as *const VkBaseInStructure).cast::<c_void>();
        unsafe {
            let empty = PresentPNextSlice::new(ptr::null(), &[0]);
            assert!(empty.as_ptr().is_null());

            let passthrough = PresentPNextSlice::new(unrelated_ptr, &[0]);
            assert_eq!(passthrough.as_ptr(), unrelated_ptr);
        }

        let fences = [0x10u64, 0x20, 0x30];
        let modes = [1u32, 2, 3];
        let ids = [100u64, 200, 300];
        let trailing_non_per_swapchain = VkBaseInStructure {
            s_type: 54321,
            p_next: ptr::null(),
        };
        let dev_group_stub = VkBaseInStructure {
            s_type: VK_STRUCTURE_TYPE_DEVICE_GROUP_PRESENT_INFO_KHR,
            p_next: (&trailing_non_per_swapchain as *const VkBaseInStructure).cast(),
        };
        let regions_stub = VkBaseInStructure {
            s_type: VK_STRUCTURE_TYPE_PRESENT_REGIONS_KHR,
            p_next: (&dev_group_stub as *const VkBaseInStructure).cast(),
        };
        let id_info = VkPresentIdKHR {
            s_type: VK_STRUCTURE_TYPE_PRESENT_ID_KHR,
            p_next: (&regions_stub as *const VkBaseInStructure).cast(),
            swapchain_count: 3,
            p_present_ids: ids.as_ptr(),
        };
        let mode_info = VkSwapchainPresentModeInfoEXT {
            s_type: VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_MODE_INFO_EXT,
            p_next: (&id_info as *const VkPresentIdKHR).cast(),
            swapchain_count: 3,
            p_present_modes: modes.as_ptr(),
        };
        let fence_info = VkSwapchainPresentFenceInfoEXT {
            s_type: VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT,
            p_next: (&mode_info as *const VkSwapchainPresentModeInfoEXT).cast(),
            swapchain_count: 3,
            p_fences: fences.as_ptr(),
        };

        unsafe {
            let sliced = PresentPNextSlice::new(
                (&fence_info as *const VkSwapchainPresentFenceInfoEXT).cast(),
                &[0, 2],
            );
            let mut seen_fence = false;
            let mut seen_mode = false;
            let mut seen_id = false;
            let mut seen_trailing = false;
            let mut cur = sliced.as_ptr().cast::<VkBaseInStructure>();
            while !cur.is_null() {
                match (*cur).s_type {
                    VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT => {
                        let f = &*cur.cast::<VkSwapchainPresentFenceInfoEXT>();
                        assert_eq!(f.swapchain_count, 2);
                        assert_eq!(*f.p_fences.add(0), 0x10);
                        assert_eq!(*f.p_fences.add(1), 0x30);
                        seen_fence = true;
                    }
                    VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_MODE_INFO_EXT => {
                        let m = &*cur.cast::<VkSwapchainPresentModeInfoEXT>();
                        assert_eq!(m.swapchain_count, 2);
                        assert_eq!(*m.p_present_modes.add(0), 1);
                        assert_eq!(*m.p_present_modes.add(1), 3);
                        seen_mode = true;
                    }
                    VK_STRUCTURE_TYPE_PRESENT_ID_KHR => {
                        let id = &*cur.cast::<VkPresentIdKHR>();
                        assert_eq!(id.swapchain_count, 2);
                        assert_eq!(*id.p_present_ids.add(0), 100);
                        assert_eq!(*id.p_present_ids.add(1), 300);
                        seen_id = true;
                    }
                    54321 => {
                        seen_trailing = true;
                    }
                    other => panic!("unexpected sType {other} in sliced pNext"),
                }
                cur = (*cur).p_next;
            }
            assert!(seen_fence && seen_mode && seen_id && seen_trailing);
        }
    }

    #[test]
    fn virtual_swapchain_allows_present_wait2_and_present_timing_flags() {
        let geom = VirtualSwapchainGeometry {
            width: 1920,
            height: 1080,
            array_layers: 1,
            min_image_count: SLOTS as u32,
            image_usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            flags: VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR
                | VK_SWAPCHAIN_CREATE_PRESENT_ID_2_BIT_KHR
                | VK_SWAPCHAIN_CREATE_PRESENT_WAIT_2_BIT_KHR
                | VK_SWAPCHAIN_CREATE_PRESENT_TIMING_BIT_EXT,
            sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
            queue_family_index_count: 0,
            has_queue_family_indices: false,
        };
        assert!(is_virtual_swapchain_geometry_eligible(geom));

        let mut protected = geom;
        protected.flags |= crate::vk_ffi::VK_SWAPCHAIN_CREATE_PROTECTED_BIT_KHR;
        assert!(!is_virtual_swapchain_geometry_eligible(protected));
    }

    #[test]
    fn present_pnext_slice_drops_present_timings_info_ext() {
        let trailing = VkBaseInStructure {
            s_type: 99999,
            p_next: std::ptr::null(),
        };
        let timings = VkBaseInStructure {
            s_type: VK_STRUCTURE_TYPE_PRESENT_TIMINGS_INFO_EXT,
            p_next: &raw const trailing,
        };
        let slice = unsafe { PresentPNextSlice::new((&raw const timings).cast(), &[1]) };
        let head = slice.as_ptr().cast::<VkBaseInStructure>();
        assert!(!head.is_null());
        unsafe {
            assert_eq!((*head).s_type, 99999);
            assert!((*head).p_next.is_null());
        }
    }

    #[test]
    fn calibrated_timestamp_swapchain_extracts_handle() {
        let sc_info = VkSwapchainCalibratedTimestampInfoEXT {
            s_type: VK_STRUCTURE_TYPE_SWAPCHAIN_CALIBRATED_TIMESTAMP_INFO_EXT,
            p_next: std::ptr::null(),
            swapchain: VIRTUAL_SWAPCHAIN_HANDLE_BASE,
            present_stage: 1,
            time_domain_id: 42,
        };
        let outer = VkBaseInStructure {
            s_type: 12345,
            p_next: (&raw const sc_info).cast(),
        };
        assert_eq!(
            unsafe { calibrated_timestamp_swapchain((&raw const outer).cast()) },
            Some(VIRTUAL_SWAPCHAIN_HANDLE_BASE)
        );
        assert_eq!(
            unsafe { calibrated_timestamp_swapchain(std::ptr::null()) },
            None
        );
    }
}
