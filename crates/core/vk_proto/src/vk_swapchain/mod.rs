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
///
/// ```
/// use peerparty_vk_proto::vk_swapchain::{VIRTUAL_SWAPCHAIN_HANDLE_BASE, VirtualHandleAllocator};
///
/// let alloc = VirtualHandleAllocator::new();
/// assert_eq!(alloc.alloc(), VIRTUAL_SWAPCHAIN_HANDLE_BASE);
/// assert_eq!(alloc.alloc(), VIRTUAL_SWAPCHAIN_HANDLE_BASE + 1);
/// ```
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
        Some(v) => {
            !(v == "0"
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("no"))
        }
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
    /// Requested swapchain width in pixels.
    pub width: u32,
    /// Requested swapchain height in pixels.
    pub height: u32,
    /// Requested `imageArrayLayers` (must be `1`).
    pub array_layers: u32,
    /// Requested `minImageCount` (must be in `1..=SLOTS`).
    pub min_image_count: u32,
    /// Requested `imageUsage` flags (must be non-zero).
    pub image_usage: VkFlags,
    /// Requested `VkSwapchainCreateFlagsKHR`.
    pub flags: VkFlags,
    /// Requested `imageSharingMode` (`EXCLUSIVE` or `CONCURRENT`).
    pub sharing_mode: u32,
    /// Number of entries in `pQueueFamilyIndices`.
    pub queue_family_index_count: u32,
    /// Whether `pQueueFamilyIndices` is non-null.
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
        || geom.min_image_count == 0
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
    /// Derived `VkImageCreateFlags` (e.g. `VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT`).
    pub image_flags: VkFlags,
    /// View formats extracted from `VkImageFormatListCreateInfo`, when mutable.
    pub view_formats: Vec<VkFormat>,
    /// Queue family indices extracted when `sharing_mode == CONCURRENT`.
    pub queue_families: Vec<u32>,
    /// Whether the swapchain uses `VK_SHARING_MODE_CONCURRENT`.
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
        // SAFETY: Caller guarantees `p_next` points to valid `VkBaseInStructure` nodes.
        unsafe { extract_image_format_list(p_next) }
    } else {
        Vec::new()
    };
    let is_concurrent = sharing_mode == VK_SHARING_MODE_CONCURRENT;
    let queue_families = if is_concurrent && !p_queue_family_indices.is_null() {
        let count = (queue_family_index_count as usize).min(MAX_CONCURRENT_QUEUE_FAMILIES);
        (0..count)
            // SAFETY: Caller guarantees `p_queue_family_indices` has `queue_family_index_count` readable elements.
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
    for (i, mem_type) in mem_props.memory_types.iter().take(count).enumerate() {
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
    /// Barriers recorded before `vkCmdCopyImage` (`[src, dst]`).
    pub before: [VkImageMemoryBarrier; 2],
    /// Barriers recorded after `vkCmdCopyImage` (`[dst, src]`).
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
    /// Barrier recorded before `vkCmdCopyImageToBuffer`.
    pub before: VkImageMemoryBarrier,
    /// Barrier recorded after `vkCmdCopyImageToBuffer`.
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
    /// Source pipeline stage mask derived from the swapchain's `imageUsage`.
    pub src_stage_mask: VkFlags,
    /// Destination pipeline stage mask (`VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT`).
    pub dst_stage_mask: VkFlags,
    /// Image memory barrier releasing ownership to `VK_QUEUE_FAMILY_EXTERNAL`.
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
            self.stack.get(..self.count as usize).unwrap_or(&self.stack)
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

mod pnext;
pub use pnext::{
    PresentPNextSlice, calibrated_timestamp_swapchain, copy_swapchain_images,
    extract_image_format_list, extract_present_fence, pick_round_robin_slot,
};

#[cfg(test)]
mod tests;
