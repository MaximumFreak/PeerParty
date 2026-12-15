//! Platform-independent core helpers for zero-copy virtual Vulkan swapchains shared
//! between `vk_layer` (Linux DMA-BUF) and `hook_video` (Windows D3D11 interop).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use peerparty_protocol::env;
use peerparty_protocol::frame_ring::SLOTS;

use crate::dmabuf::{vk_format_raw_unorm, vk_format_to_dxgi};
use crate::vk_ffi::{
    VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_MEMORY_READ_BIT, VK_ACCESS_SHADER_WRITE_BIT,
    VK_ACCESS_TRANSFER_READ_BIT, VK_ACCESS_TRANSFER_WRITE_BIT, VK_ERROR_INITIALIZATION_FAILED,
    VK_ERROR_OUT_OF_DATE_KHR, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT,
    VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_UNDEFINED,
    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_IMAGE_USAGE_STORAGE_BIT, VK_INCOMPLETE,
    VK_MAX_MEMORY_TYPES, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, VK_MEMORY_PROPERTY_HOST_CACHED_BIT,
    VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, VK_NOT_READY,
    VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
    VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
    VK_PIPELINE_STAGE_TRANSFER_BIT, VK_QUEUE_FAMILY_EXTERNAL, VK_QUEUE_FAMILY_IGNORED,
    VK_SHARING_MODE_CONCURRENT, VK_SHARING_MODE_EXCLUSIVE,
    VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
    VK_STRUCTURE_TYPE_SUBMIT_INFO, VK_SUBOPTIMAL_KHR, VK_SUCCESS,
    VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR, VK_TIMEOUT, VkBaseInStructure, VkExtent3D, VkFlags,
    VkFormat, VkImage, VkImageCopy, VkImageFormatListCreateInfo, VkImageMemoryBarrier,
    VkImageSubresourceLayers, VkImageSubresourceRange, VkOffset3D,
    VkPhysicalDeviceMemoryProperties, VkResult, VkSemaphore, VkSubmitInfo, VkSwapchainKHR, raw,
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

/// Swapchain create flags supported by virtual swapchains (`MUTABLE_FORMAT_BIT_KHR` only).
pub const ALLOWED_VIRTUAL_SWAPCHAIN_FLAGS: VkFlags = VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR;

/// Maximum time (ms) a virtual swapchain acquire waits for a compositor-held slot before
/// falling back to reusing a busy slot so a stalled host can never deadlock a game.
pub const SLOT_WAIT_CAP_MS: u64 = 20;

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

/// Computes the acquire deadline for `vkAcquireNextImage*KHR` from `start` and `timeout_ns`.
/// Returns `None` for non-blocking (`0`), infinite (`u64::MAX`), or overflowing timeouts.
pub fn acquire_deadline(start: Instant, timeout_ns: u64) -> Option<Instant> {
    if timeout_ns == 0 || timeout_ns == u64::MAX {
        None
    } else {
        start.checked_add(Duration::from_nanos(timeout_ns))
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

/// Picks the first available slot index in `0..slot_count` starting round-robin from
/// `next_idx % slot_count`.
pub fn pick_round_robin_slot(
    slot_count: usize,
    next_idx: usize,
    mut is_available: impl FnMut(usize) -> bool,
) -> Option<usize> {
    if slot_count == 0 {
        return None;
    }
    let start = next_idx % slot_count;
    (0..slot_count)
        .map(|off| (start + off) % slot_count)
        .find(|&i| is_available(i))
}

/// High-level lifecycle phase of a single virtual swapchain slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotPhase {
    /// Available for `vkAcquireNextImage*KHR`.
    Free,
    /// Handed out to the application between acquire and present.
    Acquired,
    /// Present barrier submitted and still executing on the GPU.
    Submitted,
    /// GPU work completed, but the host compositor still holds the slot awaiting release.
    Presented,
    /// Owning swapchain has been retired / marked out-of-date.
    Retired,
}

/// Per-slot acquire, GPU submission, and host-compositor ownership state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotState {
    pub acquired: bool,
    pub gpu_pending: bool,
    pub host_busy: bool,
}

impl SlotState {
    /// Returns the high-level lifecycle phase of this slot given whether its swapchain is
    /// retired.
    pub fn phase(self, retired: bool) -> SlotPhase {
        if retired {
            SlotPhase::Retired
        } else if self.acquired {
            SlotPhase::Acquired
        } else if self.gpu_pending {
            SlotPhase::Submitted
        } else if self.host_busy {
            SlotPhase::Presented
        } else {
            SlotPhase::Free
        }
    }
}

/// Picks the next free slot index in `0..slots.len()` starting round-robin from `next_idx`.
/// Never picks a slot currently `acquired` by the game, `gpu_pending`, or `host_busy`. When
/// `compositor_live && !allow_busy_fallback`, also skips any slot currently held by the
/// compositor (`is_busy(i)`).
pub fn pick_virtual_slot(
    slots: &[SlotState],
    next_idx: usize,
    compositor_live: bool,
    allow_busy_fallback: bool,
    is_busy: impl Fn(usize) -> bool,
) -> Option<usize> {
    let check_busy = compositor_live && !allow_busy_fallback;
    pick_round_robin_slot(slots.len(), next_idx, |i| {
        !slots[i].acquired
            && !slots[i].gpu_pending
            && !slots[i].host_busy
            && (!check_busy || !is_busy(i))
    })
}

/// Platform-independent slot-ring state machine managing round-robin acquisition,
/// GPU-fence reclamation, host-compositor release tracking, present completion/cancellation,
/// and retirement invariants for a virtual Vulkan swapchain.
#[derive(Clone, Debug)]
pub struct VirtualSlotRing {
    slots: Vec<SlotState>,
    next_idx: usize,
    retired: bool,
}

impl VirtualSlotRing {
    /// Creates a new active ring with `slot_count` slots initialized to `SlotPhase::Free`.
    pub fn new(slot_count: usize) -> Self {
        Self {
            slots: vec![SlotState::default(); slot_count],
            next_idx: 0,
            retired: false,
        }
    }

    /// Number of slots in the ring.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Returns `true` when the ring has zero slots.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Returns a slice of all per-slot states.
    pub fn slots(&self) -> &[SlotState] {
        &self.slots
    }

    /// Returns the state of `idx`, or `None` if out of bounds.
    pub fn slot(&self, idx: usize) -> Option<SlotState> {
        self.slots.get(idx).copied()
    }

    /// Returns the lifecycle phase of `idx`, or `None` if out of bounds.
    pub fn phase(&self, idx: usize) -> Option<SlotPhase> {
        self.slot(idx).map(|s| s.phase(self.retired))
    }

    /// Current round-robin acquire cursor.
    pub fn next_idx(&self) -> usize {
        self.next_idx
    }

    /// Returns `true` once the swapchain has been retired / marked out-of-date.
    pub fn is_retired(&self) -> bool {
        self.retired
    }

    /// Marks the swapchain retired so further acquires and presents fail with out-of-date.
    pub fn retire(&mut self) {
        self.retired = true;
    }

    /// Reclaims any `gpu_pending` slots whose fence/sync has signaled.
    pub fn reclaim_gpu_slots(&mut self, mut is_signaled: impl FnMut(usize) -> bool) {
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.gpu_pending && is_signaled(i) {
                slot.gpu_pending = false;
            }
        }
    }

    /// Clears `gpu_pending` on every slot (e.g. after waiting on all fences during command
    /// pool recreation).
    pub fn clear_all_gpu_pending(&mut self) {
        for slot in &mut self.slots {
            slot.gpu_pending = false;
        }
    }

    /// Iterates indices of slots currently marked `gpu_pending`.
    pub fn pending_gpu_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.gpu_pending.then_some(i))
    }

    /// Marks `idx` as released by the host compositor (`host_busy = false`).
    pub fn mark_host_released(&mut self, idx: usize) {
        if let Some(slot) = self.slots.get_mut(idx) {
            slot.host_busy = false;
        }
    }

    /// Acquires the next available slot round-robin from `next_idx`, marking it `acquired`
    /// and advancing `next_idx`.
    ///
    /// Never picks a slot when the ring is retired, or when the slot is `acquired` or
    /// `host_busy`. When `check_external_busy` is `true`, skips any slot for which
    /// `is_external_busy(i)` returns `true`. For a slot that is `gpu_pending`, calls
    /// `try_reclaim_gpu(i)` and clears `gpu_pending` when it returns `true`.
    pub fn try_acquire(
        &mut self,
        check_external_busy: bool,
        mut is_external_busy: impl FnMut(usize) -> bool,
        mut try_reclaim_gpu: impl FnMut(usize) -> bool,
    ) -> Option<usize> {
        if self.retired || self.slots.is_empty() {
            return None;
        }
        let num_slots = self.slots.len();
        let idx = pick_round_robin_slot(num_slots, self.next_idx, |i| {
            let slot = &mut self.slots[i];
            if slot.acquired || slot.host_busy {
                return false;
            }
            if check_external_busy && is_external_busy(i) {
                return false;
            }
            if slot.gpu_pending {
                if !try_reclaim_gpu(i) {
                    return false;
                }
                slot.gpu_pending = false;
            }
            true
        })?;
        self.slots[idx].acquired = true;
        self.next_idx = (idx + 1) % num_slots;
        Some(idx)
    }

    /// Clears `acquired` on `idx` when an acquire sync submit or pre-present check fails.
    pub fn cancel_acquired(&mut self, idx: usize) {
        if let Some(slot) = self.slots.get_mut(idx) {
            slot.acquired = false;
        }
    }

    /// Checks whether `idx` is valid and presentable. When retired or `extra_invalid` is
    /// `true`, clears `acquired` on `idx` (if in bounds) and returns `false`.
    pub fn check_presentable(&mut self, idx: usize, extra_invalid: bool) -> bool {
        let Some(slot) = self.slots.get_mut(idx) else {
            return false;
        };
        if self.retired || extra_invalid {
            slot.acquired = false;
            return false;
        }
        true
    }

    /// Completes a present on `idx`: always clears `acquired`, and when `submitted` is
    /// `true`, updates `gpu_pending` and `host_busy`.
    pub fn finish_present(
        &mut self,
        idx: usize,
        submitted: bool,
        gpu_pending: bool,
        host_busy: bool,
    ) {
        if let Some(slot) = self.slots.get_mut(idx) {
            slot.acquired = false;
            if submitted {
                slot.gpu_pending = gpu_pending;
                slot.host_busy = host_busy;
            }
        }
    }
}

/// High-level health state of a virtual Vulkan swapchain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapchainStatus {
    /// Active and optimal (`VK_SUCCESS`).
    Optimal,
    /// Active, but host capabilities or configuration changed (`VK_SUBOPTIMAL_KHR`).
    Suboptimal,
    /// Retired or rejected; further acquires and presents must fail (`VK_ERROR_OUT_OF_DATE_KHR`).
    OutOfDate,
}

impl SwapchainStatus {
    /// Converts this status to the corresponding Vulkan `VkResult`.
    pub const fn vk_result(self) -> VkResult {
        match self {
            Self::Optimal => VK_SUCCESS,
            Self::Suboptimal => VK_SUBOPTIMAL_KHR,
            Self::OutOfDate => VK_ERROR_OUT_OF_DATE_KHR,
        }
    }
}

/// Platform backend for creating and destroying per-queue-family command pools and
/// per-slot command-buffer entries owned by a [`VirtualSwapchainCore`].
pub trait CommandPoolBackend {
    type Pool;
    type Entry;

    /// Creates a command pool on `queue_family` and allocates `slot_count` per-slot
    /// command entries. Returns `None` on Vulkan allocation failure.
    fn create_pool(
        &mut self,
        queue_family: u32,
        slot_count: usize,
    ) -> Option<(Self::Pool, Vec<Self::Entry>)>;

    /// Waits for any in-flight GPU work referencing `pool`/`entries` (identified by
    /// `pending_gpu_slots`) and destroys the command pool and any associated per-slot
    /// objects.
    fn destroy_pool(
        &mut self,
        pool: Self::Pool,
        entries: Vec<Self::Entry>,
        pending_gpu_slots: &[usize],
    );
}

/// Platform-independent snapshot of a slot prepared for zero-copy present barrier
/// recording and submission outside the swapchain lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentSlotPlan<E> {
    pub slot_idx: usize,
    pub image: VkImage,
    pub cmd_entry: E,
    pub queue_family: u32,
    pub image_usage: VkFlags,
    pub is_concurrent: bool,
    pub gpu_pending: bool,
}

impl<E> PresentSlotPlan<E> {
    /// Builds the `PRESENT_SRC_KHR -> GENERAL` + external queue-family ownership
    /// release barrier for this prepared slot.
    pub fn release_barrier(&self) -> PresentReleaseBarrier {
        PresentReleaseBarrier::new(
            self.image,
            self.image_usage,
            self.is_concurrent,
            self.queue_family,
        )
    }
}

/// Platform-independent virtual Vulkan swapchain lifecycle and state machine shared
/// between `hook_video` (Windows) and `vk_layer` (Linux).
///
/// Manages swapchain image handles, status transitions (`Optimal` / `Suboptimal` /
/// `OutOfDate`), round-robin slot acquisition/release/retirement via [`VirtualSlotRing`],
/// per-queue-family command-pool lifecycle, present-slot preparation, and present
/// sequence tracking.
pub struct VirtualSwapchainCore<Q, P, E> {
    images: Vec<VkImage>,
    image_usage: VkFlags,
    is_concurrent: bool,
    suboptimal: bool,
    present_queue: Option<Q>,
    cmd_pool: Option<(u32, P)>,
    cmd_entries: Vec<E>,
    ring: VirtualSlotRing,
    present_seq: u32,
}

impl<Q: Copy, P, E: Copy> VirtualSwapchainCore<Q, P, E> {
    /// Creates a new active virtual swapchain state machine for `images`.
    pub fn new(images: Vec<VkImage>, image_usage: VkFlags, is_concurrent: bool) -> Self {
        let slot_count = images.len();
        Self {
            images,
            image_usage,
            is_concurrent,
            suboptimal: false,
            present_queue: None,
            cmd_pool: None,
            cmd_entries: Vec::new(),
            ring: VirtualSlotRing::new(slot_count),
            present_seq: 0,
        }
    }

    /// Backing `VkImage` handles owned by this virtual swapchain.
    pub fn images(&self) -> &[VkImage] {
        &self.images
    }

    /// Number of swapchain image slots.
    pub fn slot_count(&self) -> usize {
        self.ring.len()
    }

    /// Image usage flags configured on the backing images.
    pub fn image_usage(&self) -> VkFlags {
        self.image_usage
    }

    /// Whether backing images were created with `VK_SHARING_MODE_CONCURRENT`.
    pub fn is_concurrent(&self) -> bool {
        self.is_concurrent
    }

    /// Current health status (`OutOfDate` takes precedence over `Suboptimal`).
    pub fn status(&self) -> SwapchainStatus {
        if self.ring.is_retired() {
            SwapchainStatus::OutOfDate
        } else if self.suboptimal {
            SwapchainStatus::Suboptimal
        } else {
            SwapchainStatus::Optimal
        }
    }

    /// Returns `true` once the swapchain has been retired / marked out-of-date.
    pub fn is_retired(&self) -> bool {
        self.ring.is_retired()
    }

    /// Returns `true` when the swapchain is marked suboptimal (and not retired).
    pub fn is_suboptimal(&self) -> bool {
        self.suboptimal && !self.ring.is_retired()
    }

    /// Marks the swapchain retired so further acquires and presents fail with out-of-date.
    pub fn retire(&mut self) {
        self.ring.retire();
    }

    /// Marks the swapchain suboptimal (no-op if already retired).
    pub fn mark_suboptimal(&mut self) {
        if !self.ring.is_retired() {
            self.suboptimal = true;
        }
    }

    /// Last queue observed presenting this swapchain, if any.
    pub fn present_queue(&self) -> Option<Q> {
        self.present_queue
    }

    /// Monotonic count of submitted presents (wraps on overflow).
    pub fn present_seq(&self) -> u32 {
        self.present_seq
    }

    /// Queue family index of the active command pool, if allocated.
    pub fn cmd_pool_family(&self) -> Option<u32> {
        self.cmd_pool.as_ref().map(|(f, _)| *f)
    }

    /// Slice of per-slot command entries for the active command pool (empty before first present).
    pub fn cmd_entries(&self) -> &[E] {
        &self.cmd_entries
    }

    /// Direct read-only access to per-slot states.
    pub fn slots(&self) -> &[SlotState] {
        self.ring.slots()
    }

    /// State of slot `idx`, or `None` if out of bounds.
    pub fn slot(&self, idx: usize) -> Option<SlotState> {
        self.ring.slot(idx)
    }

    /// High-level lifecycle phase of slot `idx`, or `None` if out of bounds.
    pub fn phase(&self, idx: usize) -> Option<SlotPhase> {
        self.ring.phase(idx)
    }

    /// Implements `vkGetSwapchainImagesKHR` count/array/`VK_INCOMPLETE` semantics.
    ///
    /// # Safety
    /// Same pointer validity requirements as [`copy_swapchain_images`].
    pub unsafe fn get_swapchain_images(
        &self,
        p_count: *mut u32,
        p_images: *mut VkImage,
    ) -> VkResult {
        unsafe { copy_swapchain_images(&self.images, p_count, p_images) }
    }

    /// Marks `idx` as released by the host compositor (`host_busy = false`).
    pub fn mark_host_released(&mut self, idx: usize) {
        self.ring.mark_host_released(idx);
    }

    /// Reclaims any `gpu_pending` slots whose fence/sync has signaled.
    pub fn reclaim_gpu_slots(&mut self, mut is_signaled: impl FnMut(usize, Option<E>) -> bool) {
        let cmd_entries = &self.cmd_entries;
        self.ring
            .reclaim_gpu_slots(|i| is_signaled(i, cmd_entries.get(i).copied()));
    }

    /// Acquires the next available slot round-robin, marking it `acquired`.
    pub fn try_acquire(
        &mut self,
        check_external_busy: bool,
        is_external_busy: impl FnMut(usize) -> bool,
        try_reclaim_gpu: impl FnMut(usize) -> bool,
    ) -> Option<usize> {
        self.ring
            .try_acquire(check_external_busy, is_external_busy, try_reclaim_gpu)
    }

    /// Clears `acquired` on `idx` when an acquire sync submit or pre-present check fails.
    pub fn cancel_acquired(&mut self, idx: usize) {
        self.ring.cancel_acquired(idx);
    }

    /// Checks whether `idx` is valid and presentable; clears `acquired` when retired or
    /// `extra_invalid` is `true`.
    pub fn check_presentable(&mut self, idx: usize, extra_invalid: bool) -> bool {
        self.ring.check_presentable(idx, extra_invalid)
    }

    /// Ensures a command pool and per-slot command entries exist for `queue_family`,
    /// tearing down and recreating any pool previously bound to a different queue family.
    pub fn ensure_cmd_pool<B>(&mut self, backend: &mut B, queue_family: u32) -> bool
    where
        B: CommandPoolBackend<Pool = P, Entry = E>,
    {
        if self
            .cmd_pool
            .as_ref()
            .is_some_and(|(f, _)| *f == queue_family)
        {
            return true;
        }
        self.destroy_cmd_pool(backend);
        let slot_count = self.ring.len();
        let Some((pool, entries)) = backend.create_pool(queue_family, slot_count) else {
            return false;
        };
        if entries.len() != slot_count {
            backend.destroy_pool(pool, entries, &[]);
            return false;
        }
        self.cmd_pool = Some((queue_family, pool));
        self.cmd_entries = entries;
        true
    }

    /// Waits for any in-flight GPU submissions and destroys the active command pool, if any.
    pub fn destroy_cmd_pool<B>(&mut self, backend: &mut B)
    where
        B: CommandPoolBackend<Pool = P, Entry = E>,
    {
        if let Some((_, old_pool)) = self.cmd_pool.take() {
            let pending: Vec<usize> = self.ring.pending_gpu_indices().collect();
            let old_entries = std::mem::take(&mut self.cmd_entries);
            backend.destroy_pool(old_pool, old_entries, &pending);
            self.ring.clear_all_gpu_pending();
        }
    }

    /// Retires the swapchain, drains/destroys its command pool via `pool_backend`, invokes
    /// `destroy_resources` with the owned backing `VkImage` slice, and clears `images`.
    pub fn destroy_with<B>(
        &mut self,
        pool_backend: &mut B,
        destroy_resources: impl FnOnce(&[VkImage]),
    ) where
        B: CommandPoolBackend<Pool = P, Entry = E>,
    {
        self.retire();
        self.destroy_cmd_pool(pool_backend);
        destroy_resources(&self.images);
        self.images.clear();
    }

    /// Validates that `slot_idx` is presentable, records `queue` as the presenting queue,
    /// ensures a command pool exists for `queue_family`, and returns a [`PresentSlotPlan`]
    /// for unlocked barrier recording and queue submission.
    ///
    /// On failure (retired, `extra_invalid`, out-of-bounds, or pool creation failure),
    /// clears `acquired` on `slot_idx` and returns `None`.
    pub fn prepare_present<B>(
        &mut self,
        backend: &mut B,
        slot_idx: usize,
        queue_family: u32,
        queue: Q,
        extra_invalid: bool,
    ) -> Option<PresentSlotPlan<E>>
    where
        B: CommandPoolBackend<Pool = P, Entry = E>,
    {
        if !self.ring.check_presentable(slot_idx, extra_invalid) {
            return None;
        }
        self.present_queue = Some(queue);
        if !self.ensure_cmd_pool(backend, queue_family) {
            self.ring.cancel_acquired(slot_idx);
            return None;
        }
        let image = *self.images.get(slot_idx)?;
        let cmd_entry = *self.cmd_entries.get(slot_idx)?;
        let gpu_pending = self.ring.slot(slot_idx).is_some_and(|s| s.gpu_pending);
        Some(PresentSlotPlan {
            slot_idx,
            image,
            cmd_entry,
            queue_family,
            image_usage: self.image_usage,
            is_concurrent: self.is_concurrent,
            gpu_pending,
        })
    }

    /// Completes a present on `slot_idx`: always clears `acquired`; when `submitted` is
    /// `true`, updates `gpu_pending`/`host_busy` and increments `present_seq`.
    pub fn complete_present(
        &mut self,
        slot_idx: usize,
        submitted: bool,
        gpu_pending: bool,
        host_busy: bool,
    ) {
        self.ring
            .finish_present(slot_idx, submitted, gpu_pending, host_busy);
        if submitted {
            self.present_seq = self.present_seq.wrapping_add(1);
        }
    }
}

/// Platform backend for recording and submitting a virtual swapchain's
/// `PRESENT_SRC_KHR -> GENERAL` + external release barrier outside the swapchain lock.
pub trait PresentBarrierBackend {
    /// Platform-specific payload returned on successful submission.
    type Output;

    /// Waits for the previous GPU submission on this slot when `plan.gpu_pending` is
    /// `true`. Called before entering the queue submit lock. Returns `false` if waiting
    /// failed or timed out.
    fn wait_previous_gpu(&mut self) -> bool {
        true
    }

    /// Runs `f` while holding the per-queue submit lock (or directly if the caller
    /// already holds it).
    fn with_submit_lock<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        f(self)
    }

    /// Resets the slot's fence and command buffer and begins one-time-submit recording.
    fn reset_and_begin(&mut self) -> bool;

    /// Records the `PRESENT_SRC_KHR -> GENERAL` + external release barrier.
    fn record_barrier(&mut self, barrier: &PresentReleaseBarrier);

    /// Ends the command buffer, submits it to the presenting queue with `wait_stages`,
    /// and performs any post-submit export (e.g. `vkGetFenceFdKHR`).
    fn end_and_submit(&mut self, wait_stages: &PresentWaitStages) -> Option<Self::Output>;
}

/// Executes the shared virtual swapchain present-barrier sequence for `plan`:
/// 1. Waits on the previous GPU fence if `plan.gpu_pending` is set.
/// 2. Builds the narrowed [`PresentReleaseBarrier`] and [`PresentWaitStages`].
/// 3. Under `backend.with_submit_lock`, resets/begins the command buffer, records the
///    release barrier, ends recording, and submits to the presenting queue.
pub fn submit_present_release<E, B: PresentBarrierBackend>(
    plan: &PresentSlotPlan<E>,
    wait_count: u32,
    has_waits: bool,
    backend: &mut B,
) -> Option<B::Output> {
    if plan.gpu_pending && !backend.wait_previous_gpu() {
        return None;
    }
    let rel = plan.release_barrier();
    let wait_stages = PresentWaitStages::new(wait_count, has_waits, rel.src_stage_mask);
    backend.with_submit_lock(|b| {
        if !b.reset_and_begin() {
            return None;
        }
        b.record_barrier(&rel);
        b.end_and_submit(&wait_stages)
    })
}

/// Result of a single locked acquire attempt inside [`drive_acquire`].
pub enum AcquireAttempt<S, W> {
    /// A slot was acquired; `status` is `VK_SUCCESS` or `VK_SUBOPTIMAL_KHR`.
    Acquired {
        slot_idx: usize,
        status: VkResult,
        signal_ctx: S,
    },
    /// No slot is currently free; caller may wait using `wait_ctx` and retry.
    Wait(W),
    /// Swapchain is retired, rejected, or disconnected; return `VK_ERROR_OUT_OF_DATE_KHR`.
    OutOfDate,
}

/// Platform driver for the shared `vkAcquireNextImage*KHR` retry, timeout, and
/// semaphore/fence signaling loop in [`drive_acquire`].
pub trait AcquireDriver {
    type SignalCtx;
    type WaitCtx;

    /// Attempts to acquire a free slot (typically under the swapchain state lock).
    fn try_acquire_step(
        &mut self,
        start: Instant,
        timeout_ns: u64,
    ) -> AcquireAttempt<Self::SignalCtx, Self::WaitCtx>;

    /// Waits for a slot to become available up to `deadline`. Returns `false` if the
    /// deadline expired before waiting could start.
    fn wait_for_slot(&mut self, wait_ctx: Self::WaitCtx, deadline: Option<Instant>) -> bool;

    /// Submits an empty queue sync to signal `semaphore` and/or `fence` (called only
    /// when `semaphore != 0 || fence != 0`).
    fn signal_acquire_sync(
        &mut self,
        signal_ctx: Self::SignalCtx,
        semaphore: u64,
        fence: u64,
    ) -> VkResult;

    /// Rolls back `acquired` on `slot_idx` when `signal_acquire_sync` fails.
    fn cancel_acquired(&mut self, slot_idx: usize);
}

/// Drives the shared `vkAcquireNextImage*KHR` state machine: validates `out_index`,
/// loops `try_acquire_step` / `wait_for_slot` with `VK_NOT_READY` and `VK_TIMEOUT`
/// semantics, signals `semaphore`/`fence` with rollback on failure, and writes
/// `*out_index`.
///
/// # Safety
/// If `out_index` is non-null, it must be valid for a single `u32` write.
pub unsafe fn drive_acquire<D: AcquireDriver>(
    driver: &mut D,
    timeout_ns: u64,
    semaphore: u64,
    fence: u64,
    out_index: *mut u32,
) -> VkResult {
    if out_index.is_null() {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    let start = Instant::now();
    let deadline = acquire_deadline(start, timeout_ns);

    let (slot_idx, status, signal_ctx) = loop {
        match driver.try_acquire_step(start, timeout_ns) {
            AcquireAttempt::Acquired {
                slot_idx,
                status,
                signal_ctx,
            } => break (slot_idx, status, signal_ctx),
            AcquireAttempt::OutOfDate => return VK_ERROR_OUT_OF_DATE_KHR,
            AcquireAttempt::Wait(wait_ctx) => {
                if timeout_ns == 0 {
                    return VK_NOT_READY;
                }
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    return VK_TIMEOUT;
                }
                if !driver.wait_for_slot(wait_ctx, deadline) {
                    return VK_TIMEOUT;
                }
            }
        }
    };

    if semaphore != 0 || fence != 0 {
        let sync_res = driver.signal_acquire_sync(signal_ctx, semaphore, fence);
        if sync_res != VK_SUCCESS {
            driver.cancel_acquired(slot_idx);
            return sync_res;
        }
    }

    unsafe { *out_index = slot_idx as u32 };
    status
}

/// One virtual swapchain entry inside a multi-swapchain `vkQueuePresentKHR` batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentBatchItem {
    pub batch_index: usize,
    pub swapchain: VkSwapchainKHR,
    pub image_index: usize,
}

/// Outcome of presenting one virtual swapchain item inside [`drive_present_batch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentVirtualOutcome {
    pub result: VkResult,
    pub consumed_waits: bool,
    pub next_semaphore: Option<VkSemaphore>,
}

/// Platform backend for orchestrating a mixed virtual + real `vkQueuePresentKHR` batch
/// via [`drive_present_batch`].
pub trait PresentBatchBackend {
    /// Presents one virtual swapchain item with the current step's wait semaphores.
    fn present_virtual(
        &mut self,
        item: PresentBatchItem,
        wait_count: u32,
        wait_semaphores: *const VkSemaphore,
        need_signal_sem: bool,
    ) -> PresentVirtualOutcome;

    /// Forwards all non-virtual swapchains in the batch to the real ICD `vkQueuePresentKHR`.
    fn present_real(
        &mut self,
        swapchains: &[VkSwapchainKHR],
        image_indices: &[u32],
        results_out: *mut VkResult,
        wait_count: u32,
        wait_semaphores: *const VkSemaphore,
    ) -> VkResult;
}

/// Drives a mixed virtual + real `vkQueuePresentKHR` batch:
/// 1. Presents every virtual swapchain in `virtual_items`, chaining wait/done semaphores
///    via [`PresentWaitChain`] so the game's wait semaphores are consumed exactly once.
/// 2. If `real_indices` is non-empty, gathers the real swapchains/image indices and
///    forwards them to `backend.present_real`, scattering per-swapchain results back into
///    `p_results`.
/// 3. Folds all results with [`merge_present_result`].
///
/// # Safety
/// For every index `i` in `virtual_items` (via `batch_index`) and `real_indices`,
/// `p_swapchains.add(i)` and `p_image_indices.add(i)` must be valid for reads, and if
/// `p_results` is non-null, `p_results.add(i)` must be valid for writes. If `orig_waits`
/// is non-null, it must be valid for `orig_wait_count` reads for the duration of this call.
#[allow(clippy::too_many_arguments)]
pub unsafe fn drive_present_batch<B: PresentBatchBackend>(
    virtual_items: &[PresentBatchItem],
    real_indices: &[usize],
    p_swapchains: *const VkSwapchainKHR,
    p_image_indices: *const u32,
    p_results: *mut VkResult,
    orig_wait_count: u32,
    orig_waits: *const VkSemaphore,
    backend: &mut B,
) -> VkResult {
    let mut overall_res = VK_SUCCESS;
    let mut wait_chain = PresentWaitChain::new(orig_wait_count, orig_waits);
    let has_real = !real_indices.is_empty();

    for (v_pos, &item) in virtual_items.iter().enumerate() {
        let need_signal_sem =
            PresentWaitChain::needs_signal_sem(v_pos, virtual_items.len(), has_real);
        let step = wait_chain.begin_step();
        let (wait_cnt, wait_ptr) = step.waits();
        let outcome = backend.present_virtual(item, wait_cnt, wait_ptr, need_signal_sem);
        wait_chain.finish_step(step, outcome.consumed_waits, outcome.next_semaphore);
        if !p_results.is_null() {
            unsafe { *p_results.add(item.batch_index) = outcome.result };
        }
        overall_res = merge_present_result(overall_res, outcome.result);
    }

    if has_real {
        let real_scs: Vec<VkSwapchainKHR> = real_indices
            .iter()
            .map(|&i| unsafe { *p_swapchains.add(i) })
            .collect();
        let real_imgs: Vec<u32> = real_indices
            .iter()
            .map(|&i| unsafe { *p_image_indices.add(i) })
            .collect();
        let mut real_results = vec![VK_SUCCESS; real_indices.len()];
        let real_step = wait_chain.begin_step();
        let (wait_cnt, wait_ptr) = real_step.waits();
        let results_ptr = if p_results.is_null() {
            std::ptr::null_mut()
        } else {
            real_results.as_mut_ptr()
        };
        let real_res = backend.present_real(&real_scs, &real_imgs, results_ptr, wait_cnt, wait_ptr);
        if !p_results.is_null() {
            for (&orig_i, &r) in real_indices.iter().zip(real_results.iter()) {
                unsafe { *p_results.add(orig_i) = r };
            }
        }
        overall_res = merge_present_result(overall_res, real_res);
    }

    overall_res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vk_ffi::{
        VK_ACCESS_MEMORY_WRITE_BIT, VK_IMAGE_USAGE_SAMPLED_BIT, VK_IMAGE_USAGE_TRANSFER_DST_BIT,
        VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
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
    fn acquire_deadline_handles_zero_infinite_and_finite_timeouts() {
        let now = Instant::now();
        assert!(acquire_deadline(now, 0).is_none());
        assert!(acquire_deadline(now, u64::MAX).is_none());
        let d = acquire_deadline(now, 5_000_000).expect("finite timeout");
        assert!(d >= now + Duration::from_millis(5));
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
    fn pick_virtual_slot_rotates_and_respects_busy_and_fallback() {
        let mut slots = [SlotState::default(); 3];
        assert_eq!(
            pick_virtual_slot(&slots, 0, true, false, |_| false),
            Some(0)
        );
        assert_eq!(
            pick_virtual_slot(&slots, 1, true, false, |_| false),
            Some(1)
        );
        assert_eq!(
            pick_virtual_slot(&slots, 2, true, false, |_| false),
            Some(2)
        );
        assert_eq!(
            pick_virtual_slot(&slots, 5, true, false, |_| false),
            Some(2)
        );

        slots[0].acquired = true;
        slots[1].gpu_pending = true;
        assert_eq!(
            pick_virtual_slot(&slots, 0, true, false, |_| false),
            Some(2)
        );
        assert_eq!(pick_virtual_slot(&slots, 0, true, false, |s| s == 2), None);
        assert_eq!(
            pick_virtual_slot(&slots, 0, true, true, |s| s == 2),
            Some(2)
        );
        assert_eq!(
            pick_virtual_slot(&slots, 0, false, false, |s| s == 2),
            Some(2)
        );

        slots[2].host_busy = true;
        assert_eq!(pick_virtual_slot(&slots, 0, true, true, |_| false), None);

        slots[2].host_busy = false;
        slots[2].acquired = true;
        assert_eq!(pick_virtual_slot(&slots, 0, true, true, |_| false), None);
        assert_eq!(pick_virtual_slot(&[], 0, false, true, |_| false), None);
    }

    #[test]
    fn virtual_slot_ring_lifecycle_linux_host_busy_and_gpu_reclaim() {
        let mut ring = VirtualSlotRing::new(3);
        assert_eq!(ring.len(), 3);
        assert!(!ring.is_empty());
        assert_eq!(ring.phase(0), Some(SlotPhase::Free));
        assert_eq!(ring.phase(3), None);

        // Acquire -> Submitted (gpu_pending + host_busy) across all 3 slots.
        for expected in 0..3 {
            let idx = ring
                .try_acquire(false, |_| false, |_| false)
                .expect("free slot");
            assert_eq!(idx, expected);
            assert_eq!(ring.phase(idx), Some(SlotPhase::Acquired));
            assert!(ring.check_presentable(idx, false));
            ring.finish_present(idx, true, true, true);
            assert_eq!(ring.phase(idx), Some(SlotPhase::Submitted));
        }

        // All slots pending -> cannot acquire.
        assert_eq!(ring.try_acquire(false, |_| false, |_| true), None);

        // Reclaim GPU on slot 1 -> transitions Submitted -> Presented (still host_busy).
        ring.reclaim_gpu_slots(|i| i == 1);
        assert_eq!(ring.phase(1), Some(SlotPhase::Presented));
        assert_eq!(ring.try_acquire(false, |_| false, |_| false), None);

        // Host releases slot 1 -> Free and acquirable.
        ring.mark_host_released(1);
        assert_eq!(ring.phase(1), Some(SlotPhase::Free));
        assert_eq!(ring.try_acquire(false, |_| false, |_| false), Some(1));
        assert_eq!(ring.next_idx(), 2);

        // Cancel acquired returns slot 1 to Free.
        ring.cancel_acquired(1);
        assert_eq!(ring.phase(1), Some(SlotPhase::Free));

        // Lazy GPU reclaim inside try_acquire works once host_busy is cleared.
        ring.mark_host_released(2);
        assert_eq!(ring.phase(2), Some(SlotPhase::Submitted));
        assert_eq!(ring.try_acquire(false, |_| false, |i| i == 2), Some(2));
        assert_eq!(ring.phase(2), Some(SlotPhase::Acquired));

        // Already-signaled sync_fd (-1 on Linux): submitted with gpu_pending=false, host_busy=true.
        ring.finish_present(2, true, false, true);
        assert_eq!(ring.phase(2), Some(SlotPhase::Presented));
    }

    #[test]
    fn virtual_slot_ring_lifecycle_windows_external_busy_cancel_and_retire() {
        let mut ring = VirtualSlotRing::new(3);

        // Acquire slot 0, then fail submit -> acquired cleared without marking gpu_pending.
        let s0 = ring
            .try_acquire(true, |_| false, |_| false)
            .expect("slot 0");
        assert_eq!(s0, 0);
        ring.finish_present(s0, false, true, false);
        assert_eq!(ring.phase(0), Some(SlotPhase::Free));

        // External compositor holds slot 1 -> skipped when check_external_busy=true.
        let s2 = ring
            .try_acquire(true, |i| i == 1, |_| false)
            .expect("slot 2");
        assert_eq!(s2, 2);
        ring.finish_present(s2, true, true, false);
        assert_eq!(ring.pending_gpu_indices().collect::<Vec<_>>(), vec![2]);

        // Slot 0 acquired, slot 2 gpu_pending, slot 1 externally busy -> None without fallback.
        let s0_again = ring
            .try_acquire(true, |i| i == 1, |_| false)
            .expect("slot 0");
        assert_eq!(s0_again, 0);
        assert_eq!(ring.try_acquire(true, |i| i == 1, |_| false), None);

        // Busy fallback (check_external_busy=false) acquires slot 1.
        assert_eq!(ring.try_acquire(false, |i| i == 1, |_| false), Some(1));

        // Extra-invalid (e.g. pixel mode) clears acquired and returns false.
        assert!(!ring.check_presentable(1, true));
        assert_eq!(ring.phase(1), Some(SlotPhase::Free));

        // Clearing all GPU pending empties pending_gpu_indices.
        ring.clear_all_gpu_pending();
        assert!(ring.pending_gpu_indices().next().is_none());

        // Retiring blocks further acquires and presentability and marks all phases Retired.
        ring.retire();
        assert!(ring.is_retired());
        assert_eq!(ring.phase(0), Some(SlotPhase::Retired));
        assert!(!ring.check_presentable(0, false));
        assert_eq!(ring.slot(0).map(|s| s.acquired), Some(false));
        assert_eq!(ring.try_acquire(false, |_| false, |_| true), None);

        // Out-of-bounds indices are safe no-ops.
        assert!(!ring.check_presentable(99, false));
        ring.cancel_acquired(99);
        ring.mark_host_released(99);
        ring.finish_present(99, true, true, true);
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
    fn virtual_slot_ring_resize_retire_recreate_transition() {
        let mut old_ring = VirtualSlotRing::new(SLOTS);
        let s0 = old_ring
            .try_acquire(false, |_| false, |_| false)
            .expect("old slot 0");
        assert_eq!(s0, 0);
        old_ring.finish_present(s0, true, true, true);
        let s1 = old_ring
            .try_acquire(false, |_| false, |_| false)
            .expect("old slot 1");
        assert_eq!(s1, 1);

        // Swapchain resize retires old_ring while s1 is acquired and s0 is in-flight.
        old_ring.retire();
        assert!(old_ring.is_retired());
        assert!(!old_ring.check_presentable(s1, false));
        assert_eq!(old_ring.slot(s1).map(|s| s.acquired), Some(false));
        assert_eq!(old_ring.try_acquire(false, |_| false, |_| true), None);

        // Replacement swapchain starts cleanly at slot 0.
        let mut new_ring = VirtualSlotRing::new(SLOTS);
        assert_eq!(new_ring.next_idx(), 0);
        assert_eq!(new_ring.try_acquire(false, |_| false, |_| false), Some(0));
    }

    struct MockPoolBackend {
        next_pool_id: u64,
        fail_create: bool,
        short_entries: bool,
        created: Vec<(u32, u64)>,
        destroyed: Vec<(u64, Vec<usize>)>,
    }

    impl MockPoolBackend {
        fn new() -> Self {
            Self {
                next_pool_id: 1,
                fail_create: false,
                short_entries: false,
                created: Vec::new(),
                destroyed: Vec::new(),
            }
        }
    }

    impl CommandPoolBackend for MockPoolBackend {
        type Pool = u64;
        type Entry = u64;

        fn create_pool(
            &mut self,
            queue_family: u32,
            slot_count: usize,
        ) -> Option<(Self::Pool, Vec<Self::Entry>)> {
            if self.fail_create {
                return None;
            }
            let id = self.next_pool_id;
            self.next_pool_id += 1;
            self.created.push((queue_family, id));
            let count = if self.short_entries {
                slot_count.saturating_sub(1)
            } else {
                slot_count
            };
            let entries = (0..count).map(|i| id * 100 + i as u64).collect();
            Some((id, entries))
        }

        fn destroy_pool(
            &mut self,
            pool: Self::Pool,
            _entries: Vec<Self::Entry>,
            pending_gpu_slots: &[usize],
        ) {
            self.destroyed.push((pool, pending_gpu_slots.to_vec()));
        }
    }

    #[test]
    fn virtual_swapchain_core_status_pool_and_present_lifecycle() {
        let mut core: VirtualSwapchainCore<usize, u64, u64> = VirtualSwapchainCore::new(
            vec![0x100, 0x200, 0x300],
            VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_STORAGE_BIT,
            false,
        );
        let mut backend = MockPoolBackend::new();

        assert_eq!(core.slot_count(), 3);
        assert_eq!(core.images(), &[0x100, 0x200, 0x300]);
        assert_eq!(core.status(), SwapchainStatus::Optimal);
        assert_eq!(core.status().vk_result(), VK_SUCCESS);
        assert!(!core.is_suboptimal());
        assert!(!core.is_retired());
        assert_eq!(core.present_queue(), None);
        assert_eq!(core.cmd_pool_family(), None);
        assert_eq!(core.present_seq(), 0);

        // get_swapchain_images works directly from core.images.
        let mut img_out = [0u64; 3];
        let mut count = 3u32;
        assert_eq!(
            unsafe { core.get_swapchain_images(&mut count, img_out.as_mut_ptr()) },
            VK_SUCCESS
        );
        assert_eq!(img_out, [0x100, 0x200, 0x300]);

        // Acquire slot 0 and prepare present on family 2 -> creates pool 1 lazily.
        let s0 = core
            .try_acquire(false, |_| false, |_| false)
            .expect("slot 0");
        assert_eq!(s0, 0);
        let plan0 = core
            .prepare_present(&mut backend, s0, 2, 0xAAA, false)
            .expect("plan 0");
        assert_eq!(plan0.slot_idx, 0);
        assert_eq!(plan0.image, 0x100);
        assert_eq!(plan0.cmd_entry, 100);
        assert_eq!(plan0.queue_family, 2);
        assert!(!plan0.gpu_pending);
        assert_eq!(core.present_queue(), Some(0xAAA));
        assert_eq!(core.cmd_pool_family(), Some(2));
        assert_eq!(backend.created, vec![(2, 1)]);

        // Complete present on slot 0 -> gpu_pending=true, host_busy=true, seq=1.
        core.complete_present(s0, true, true, true);
        assert_eq!(core.present_seq(), 1);
        assert_eq!(core.phase(0), Some(SlotPhase::Submitted));

        // Failed present on slot 1 clears acquired without incrementing seq.
        let s1 = core
            .try_acquire(false, |_| false, |_| false)
            .expect("slot 1");
        assert_eq!(s1, 1);
        let plan1 = core
            .prepare_present(&mut backend, s1, 2, 0xAAA, false)
            .expect("plan 1");
        assert_eq!(plan1.cmd_entry, 101);
        // Same queue family reuses pool 1.
        assert_eq!(backend.created.len(), 1);
        core.complete_present(s1, false, true, true);
        assert_eq!(core.present_seq(), 1);
        assert_eq!(core.phase(1), Some(SlotPhase::Free));

        // Queue family switch (2 -> 5) destroys pool 1 with pending_gpu_slots=[0],
        // clears gpu_pending, and creates pool 2.
        let s2 = core
            .try_acquire(false, |_| false, |_| false)
            .expect("slot 2");
        assert_eq!(s2, 2);
        let plan2 = core
            .prepare_present(&mut backend, s2, 5, 0xBBB, false)
            .expect("plan 2");
        assert_eq!(plan2.cmd_entry, 202);
        assert_eq!(core.cmd_pool_family(), Some(5));
        assert_eq!(backend.destroyed, vec![(1, vec![0])]);
        assert_eq!(backend.created, vec![(2, 1), (5, 2)]);
        assert_eq!(core.phase(0), Some(SlotPhase::Presented));
        core.mark_host_released(0);
        assert_eq!(core.phase(0), Some(SlotPhase::Free));

        // Suboptimal -> OutOfDate precedence.
        core.mark_suboptimal();
        assert_eq!(core.status(), SwapchainStatus::Suboptimal);
        assert_eq!(core.status().vk_result(), VK_SUBOPTIMAL_KHR);
        assert!(core.is_suboptimal());

        // Pool creation failure on family switch cancels acquired and leaves no active pool.
        backend.fail_create = true;
        assert!(
            core.prepare_present(&mut backend, s2, 7, 0xCCC, false)
                .is_none()
        );
        assert_eq!(core.phase(s2), Some(SlotPhase::Free));
        assert_eq!(core.cmd_pool_family(), None);

        // Short entry allocation destroys malformed pool and cancels acquired.
        backend.fail_create = false;
        backend.short_entries = true;
        let s_retry = core.try_acquire(false, |_| false, |_| false).expect("slot");
        assert!(
            core.prepare_present(&mut backend, s_retry, 7, 0xCCC, false)
                .is_none()
        );
        assert_eq!(core.phase(s_retry), Some(SlotPhase::Free));
        assert_eq!(core.cmd_pool_family(), None);
        assert_eq!(backend.destroyed.last().map(|&(id, _)| id), Some(3));

        // Retiring overrides suboptimal and blocks acquire & present.
        core.retire();
        assert_eq!(core.status(), SwapchainStatus::OutOfDate);
        assert_eq!(core.status().vk_result(), VK_ERROR_OUT_OF_DATE_KHR);
        assert!(!core.is_suboptimal());
        core.mark_suboptimal();
        assert_eq!(core.status(), SwapchainStatus::OutOfDate);
        assert_eq!(core.try_acquire(false, |_| false, |_| true), None);

        // destroy_cmd_pool is idempotent.
        let destroyed_before = backend.destroyed.len();
        core.destroy_cmd_pool(&mut backend);
        assert_eq!(backend.destroyed.len(), destroyed_before);
    }

    struct MockBarrierBackend {
        wait_ok: bool,
        begin_ok: bool,
        submit_ok: bool,
        events: Vec<&'static str>,
        seen_src_family: Option<u32>,
        seen_wait_count: Option<u32>,
    }

    impl MockBarrierBackend {
        fn new() -> Self {
            Self {
                wait_ok: true,
                begin_ok: true,
                submit_ok: true,
                events: Vec::new(),
                seen_src_family: None,
                seen_wait_count: None,
            }
        }
    }

    impl PresentBarrierBackend for MockBarrierBackend {
        type Output = u64;

        fn wait_previous_gpu(&mut self) -> bool {
            self.events.push("wait");
            self.wait_ok
        }

        fn with_submit_lock<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
            self.events.push("lock_enter");
            let out = f(self);
            self.events.push("lock_exit");
            out
        }

        fn reset_and_begin(&mut self) -> bool {
            self.events.push("begin");
            self.begin_ok
        }

        fn record_barrier(&mut self, barrier: &PresentReleaseBarrier) {
            self.events.push("barrier");
            self.seen_src_family = Some(barrier.barrier.src_queue_family_index);
        }

        fn end_and_submit(&mut self, wait_stages: &PresentWaitStages) -> Option<Self::Output> {
            self.events.push("submit");
            self.seen_wait_count = Some(wait_stages.count());
            self.submit_ok.then_some(0xF00D)
        }
    }

    #[test]
    fn submit_present_release_orders_wait_lock_barrier_and_early_aborts() {
        let plan = PresentSlotPlan {
            slot_idx: 1,
            image: 0xABCD,
            cmd_entry: 42u64,
            queue_family: 3,
            image_usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            is_concurrent: false,
            gpu_pending: true,
        };

        // Full happy path with gpu_pending=true.
        let mut ok_backend = MockBarrierBackend::new();
        assert_eq!(
            submit_present_release(&plan, 2, true, &mut ok_backend),
            Some(0xF00D)
        );
        assert_eq!(
            ok_backend.events,
            vec![
                "wait",
                "lock_enter",
                "begin",
                "barrier",
                "submit",
                "lock_exit"
            ]
        );
        assert_eq!(ok_backend.seen_src_family, Some(3));
        assert_eq!(ok_backend.seen_wait_count, Some(2));

        // gpu_pending=false skips wait_previous_gpu; concurrent uses QUEUE_FAMILY_IGNORED.
        let conc_plan = PresentSlotPlan {
            is_concurrent: true,
            gpu_pending: false,
            ..plan
        };
        let mut conc_backend = MockBarrierBackend::new();
        assert_eq!(
            submit_present_release(&conc_plan, 0, false, &mut conc_backend),
            Some(0xF00D)
        );
        assert_eq!(
            conc_backend.events,
            vec!["lock_enter", "begin", "barrier", "submit", "lock_exit"]
        );
        assert_eq!(conc_backend.seen_src_family, Some(VK_QUEUE_FAMILY_IGNORED));
        assert_eq!(conc_backend.seen_wait_count, Some(0));

        // wait_previous_gpu failure aborts before taking submit lock.
        let mut wait_fail = MockBarrierBackend::new();
        wait_fail.wait_ok = false;
        assert_eq!(submit_present_release(&plan, 1, true, &mut wait_fail), None);
        assert_eq!(wait_fail.events, vec!["wait"]);

        // reset_and_begin failure aborts before barrier and submit.
        let mut begin_fail = MockBarrierBackend::new();
        begin_fail.begin_ok = false;
        assert_eq!(
            submit_present_release(&plan, 1, true, &mut begin_fail),
            None
        );
        assert_eq!(
            begin_fail.events,
            vec!["wait", "lock_enter", "begin", "lock_exit"]
        );
    }

    struct MockAcquireDriver {
        steps: Vec<AcquireAttempt<u32, u32>>,
        wait_ok: bool,
        wait_calls: Vec<u32>,
        sync_result: VkResult,
        sync_calls: Vec<(u32, u64, u64)>,
        cancelled: Vec<usize>,
    }

    impl MockAcquireDriver {
        fn new(steps: Vec<AcquireAttempt<u32, u32>>) -> Self {
            Self {
                steps,
                wait_ok: true,
                wait_calls: Vec::new(),
                sync_result: VK_SUCCESS,
                sync_calls: Vec::new(),
                cancelled: Vec::new(),
            }
        }
    }

    impl AcquireDriver for MockAcquireDriver {
        type SignalCtx = u32;
        type WaitCtx = u32;

        fn try_acquire_step(
            &mut self,
            _start: Instant,
            _timeout_ns: u64,
        ) -> AcquireAttempt<Self::SignalCtx, Self::WaitCtx> {
            if self.steps.is_empty() {
                AcquireAttempt::Wait(99)
            } else {
                self.steps.remove(0)
            }
        }

        fn wait_for_slot(&mut self, wait_ctx: Self::WaitCtx, _deadline: Option<Instant>) -> bool {
            self.wait_calls.push(wait_ctx);
            self.wait_ok
        }

        fn signal_acquire_sync(
            &mut self,
            signal_ctx: Self::SignalCtx,
            semaphore: u64,
            fence: u64,
        ) -> VkResult {
            self.sync_calls.push((signal_ctx, semaphore, fence));
            self.sync_result
        }

        fn cancel_acquired(&mut self, slot_idx: usize) {
            self.cancelled.push(slot_idx);
        }
    }

    #[test]
    fn drive_acquire_handles_null_not_ready_timeout_retry_suboptimal_and_rollback() {
        // Null out_index fails immediately without invoking driver.
        let mut d_null = MockAcquireDriver::new(vec![AcquireAttempt::Acquired {
            slot_idx: 0,
            status: VK_SUCCESS,
            signal_ctx: 1,
        }]);
        assert_eq!(
            unsafe { drive_acquire(&mut d_null, 0, 0, 0, ptr::null_mut()) },
            VK_ERROR_INITIALIZATION_FAILED
        );
        assert_eq!(d_null.steps.len(), 1);

        // timeout == 0 when busy returns VK_NOT_READY without waiting.
        let mut out = 99u32;
        let mut d_busy = MockAcquireDriver::new(vec![AcquireAttempt::Wait(1)]);
        assert_eq!(
            unsafe { drive_acquire(&mut d_busy, 0, 0, 0, &mut out) },
            VK_NOT_READY
        );
        assert!(d_busy.wait_calls.is_empty());
        assert_eq!(out, 99);

        // OutOfDate stops immediately.
        let mut d_ood = MockAcquireDriver::new(vec![AcquireAttempt::OutOfDate]);
        assert_eq!(
            unsafe { drive_acquire(&mut d_ood, u64::MAX, 0, 0, &mut out) },
            VK_ERROR_OUT_OF_DATE_KHR
        );

        // Wait returning false yields VK_TIMEOUT.
        let mut d_to = MockAcquireDriver::new(vec![AcquireAttempt::Wait(7)]);
        d_to.wait_ok = false;
        assert_eq!(
            unsafe { drive_acquire(&mut d_to, 50_000_000, 0, 0, &mut out) },
            VK_TIMEOUT
        );
        assert_eq!(d_to.wait_calls, vec![7]);

        // Retry then succeed with VK_SUBOPTIMAL_KHR and skip signal when sem==0 && fence==0.
        let mut d_sub = MockAcquireDriver::new(vec![
            AcquireAttempt::Wait(3),
            AcquireAttempt::Acquired {
                slot_idx: 2,
                status: VK_SUBOPTIMAL_KHR,
                signal_ctx: 11,
            },
        ]);
        assert_eq!(
            unsafe { drive_acquire(&mut d_sub, u64::MAX, 0, 0, &mut out) },
            VK_SUBOPTIMAL_KHR
        );
        assert_eq!(out, 2);
        assert_eq!(d_sub.wait_calls, vec![3]);
        assert!(d_sub.sync_calls.is_empty());

        // Non-zero semaphore invokes signal_acquire_sync; failure rolls back acquired slot
        // without clobbering out_index.
        out = 77;
        let mut d_fail_sync = MockAcquireDriver::new(vec![AcquireAttempt::Acquired {
            slot_idx: 1,
            status: VK_SUCCESS,
            signal_ctx: 5,
        }]);
        d_fail_sync.sync_result = VK_ERROR_INITIALIZATION_FAILED;
        assert_eq!(
            unsafe { drive_acquire(&mut d_fail_sync, u64::MAX, 0xBEEF, 0, &mut out) },
            VK_ERROR_INITIALIZATION_FAILED
        );
        assert_eq!(d_fail_sync.sync_calls, vec![(5, 0xBEEF, 0)]);
        assert_eq!(d_fail_sync.cancelled, vec![1]);
        assert_eq!(out, 77);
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
    fn resize_recreation_suboptimal_monotonicity_and_queue_family_migration() {
        // Old swapchain starts Optimal on queue family 0, goes Suboptimal, then migrates
        // to queue family 1, then retires on resize while a slot is still acquired.
        let mut old_sc: VirtualSwapchainCore<u64, u64, u64> = VirtualSwapchainCore::new(
            vec![100, 101, 102],
            VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            false,
        );
        let mut pool_backend = MockPoolBackend::new();

        // Acquire & present slot 0 on queue family 0.
        let s0 = old_sc.try_acquire(false, |_| false, |_| false).unwrap();
        assert_eq!(s0, 0);
        let plan0 = old_sc
            .prepare_present(&mut pool_backend, s0, 0, 0xA0, false)
            .unwrap();
        assert_eq!(old_sc.cmd_pool_family(), Some(0));
        assert_eq!(plan0.image, 100);
        old_sc.complete_present(s0, true, true, false);
        assert_eq!(old_sc.present_seq(), 1);

        // Mark suboptimal (e.g., late HostCaps or surface resize hint) -> VK_SUBOPTIMAL_KHR.
        old_sc.mark_suboptimal();
        assert!(old_sc.is_suboptimal());
        assert_eq!(old_sc.status(), SwapchainStatus::Suboptimal);
        assert_eq!(old_sc.status().vk_result(), VK_SUBOPTIMAL_KHR);

        // Acquire slot 1 and migrate present to queue family 1: old pool on family 0 must be
        // destroyed with slot 0 listed in pending_gpu_slots, and gpu_pending cleared.
        let s1 = old_sc.try_acquire(false, |_| false, |_| false).unwrap();
        assert_eq!(s1, 1);
        let plan1 = old_sc
            .prepare_present(&mut pool_backend, s1, 1, 0xB1, false)
            .unwrap();
        assert_eq!(old_sc.cmd_pool_family(), Some(1));
        assert_eq!(plan1.queue_family, 1);
        assert_eq!(pool_backend.destroyed.len(), 1);
        assert_eq!(pool_backend.destroyed[0].1, vec![0]);
        assert!(!old_sc.slot(0).unwrap().gpu_pending);
        old_sc.complete_present(s1, true, true, true);

        // Acquire slot 2, then resize retires old_sc before slot 2 is presented.
        let s2 = old_sc.try_acquire(false, |_| false, |_| false).unwrap();
        assert_eq!(s2, 2);
        old_sc.retire();
        assert!(old_sc.is_retired());
        assert!(!old_sc.is_suboptimal());
        assert_eq!(old_sc.status(), SwapchainStatus::OutOfDate);
        // mark_suboptimal after retire must remain OutOfDate.
        old_sc.mark_suboptimal();
        assert_eq!(old_sc.status(), SwapchainStatus::OutOfDate);
        // check_presentable clears acquired on s2 and returns false.
        assert!(!old_sc.check_presentable(s2, false));
        assert!(!old_sc.slot(s2).unwrap().acquired);
        assert!(old_sc.try_acquire(false, |_| false, |_| false).is_none());

        // New swapchain created for resized extent starts cleanly at slot 0, seq 0, Optimal.
        let mut new_sc: VirtualSwapchainCore<u64, u64, u64> = VirtualSwapchainCore::new(
            vec![200, 201, 202],
            VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            false,
        );
        assert_eq!(new_sc.status(), SwapchainStatus::Optimal);
        assert_eq!(new_sc.present_seq(), 0);
        let ns0 = new_sc.try_acquire(false, |_| false, |_| false).unwrap();
        assert_eq!(ns0, 0);

        // Pool creation failure during prepare_present cancels acquired cleanly.
        pool_backend.fail_create = true;
        assert!(
            new_sc
                .prepare_present(&mut pool_backend, ns0, 0, 0xA0, false)
                .is_none()
        );
        assert!(!new_sc.slot(ns0).unwrap().acquired);
        assert_eq!(new_sc.present_seq(), 0);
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
    fn destroy_with_drains_pool_and_invokes_resource_cleanup() {
        let mut sc: VirtualSwapchainCore<u64, u64, u64> =
            VirtualSwapchainCore::new(vec![10, 11], VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, false);
        let mut pool_backend = MockPoolBackend::new();
        let s0 = sc.try_acquire(false, |_| false, |_| false).unwrap();
        let _plan = sc
            .prepare_present(&mut pool_backend, s0, 2, 0x99, false)
            .unwrap();
        sc.complete_present(s0, true, true, false);

        let mut cleaned_images = Vec::new();
        sc.destroy_with(&mut pool_backend, |images| {
            cleaned_images = images.to_vec();
        });

        assert_eq!(pool_backend.destroyed.len(), 1);
        assert_eq!(pool_backend.destroyed[0].1, vec![0]);
        assert_eq!(cleaned_images, vec![10, 11]);
        assert!(sc.is_retired());
        assert_eq!(sc.cmd_pool_family(), None);
        assert!(!sc.slot(0).unwrap().gpu_pending);
    }

    struct MockPresentBackend {
        virtual_outcomes: Vec<(u64, PresentVirtualOutcome)>,
        virtual_calls: Vec<(PresentBatchItem, u32, bool)>,
        real_calls: Vec<(Vec<u64>, Vec<u32>, u32)>,
        real_result: VkResult,
    }

    impl PresentBatchBackend for MockPresentBackend {
        fn present_virtual(
            &mut self,
            item: PresentBatchItem,
            wait_count: u32,
            _wait_semaphores: *const VkSemaphore,
            need_signal_sem: bool,
        ) -> PresentVirtualOutcome {
            self.virtual_calls.push((item, wait_count, need_signal_sem));
            self.virtual_outcomes
                .iter()
                .find(|(sc, _)| *sc == item.swapchain)
                .map(|(_, o)| *o)
                .unwrap()
        }

        fn present_real(
            &mut self,
            swapchains: &[VkSwapchainKHR],
            image_indices: &[u32],
            results_out: *mut VkResult,
            wait_count: u32,
            _wait_semaphores: *const VkSemaphore,
        ) -> VkResult {
            self.real_calls
                .push((swapchains.to_vec(), image_indices.to_vec(), wait_count));
            if !results_out.is_null() {
                for i in 0..swapchains.len() {
                    unsafe { *results_out.add(i) = self.real_result };
                }
            }
            self.real_result
        }
    }

    #[test]
    fn drive_present_batch_handles_virtual_only_mixed_and_wait_consumption() {
        let waits = [100u64, 101u64];

        // 1. Virtual-only batch with two virtual swapchains: first consumes waits and signals
        // a chaining semaphore, second receives that 1 semaphore.
        let mut backend = MockPresentBackend {
            virtual_outcomes: vec![
                (
                    1,
                    PresentVirtualOutcome {
                        result: VK_SUCCESS,
                        consumed_waits: true,
                        next_semaphore: Some(500),
                    },
                ),
                (
                    2,
                    PresentVirtualOutcome {
                        result: VK_SUBOPTIMAL_KHR,
                        consumed_waits: true,
                        next_semaphore: None,
                    },
                ),
            ],
            virtual_calls: Vec::new(),
            real_calls: Vec::new(),
            real_result: VK_SUCCESS,
        };
        let scs = [1u64, 2u64];
        let imgs = [0u32, 1u32];
        let mut per_results = [0i32; 2];
        let v_items = [
            PresentBatchItem {
                batch_index: 0,
                swapchain: 1,
                image_index: 0,
            },
            PresentBatchItem {
                batch_index: 1,
                swapchain: 2,
                image_index: 1,
            },
        ];
        let res = unsafe {
            drive_present_batch(
                &v_items,
                &[],
                scs.as_ptr(),
                imgs.as_ptr(),
                per_results.as_mut_ptr(),
                waits.len() as u32,
                waits.as_ptr(),
                &mut backend,
            )
        };
        assert_eq!(res, VK_SUBOPTIMAL_KHR);
        assert_eq!(per_results, [VK_SUCCESS, VK_SUBOPTIMAL_KHR]);
        assert!(backend.real_calls.is_empty());
        assert_eq!(backend.virtual_calls[0].1, 2);
        assert!(backend.virtual_calls[0].2);
        assert_eq!(backend.virtual_calls[1].1, 1);
        assert!(!backend.virtual_calls[1].2);

        // 2. Mixed batch where virtual fails without consuming waits -> real swapchain
        // receives the original wait semaphores.
        let mut mixed = MockPresentBackend {
            virtual_outcomes: vec![(
                10,
                PresentVirtualOutcome {
                    result: VK_ERROR_OUT_OF_DATE_KHR,
                    consumed_waits: false,
                    next_semaphore: None,
                },
            )],
            virtual_calls: Vec::new(),
            real_calls: Vec::new(),
            real_result: VK_SUCCESS,
        };
        let mixed_scs = [10u64, 20u64];
        let mixed_imgs = [0u32, 3u32];
        let mut mixed_results = [0i32; 2];
        let mixed_v = [PresentBatchItem {
            batch_index: 0,
            swapchain: 10,
            image_index: 0,
        }];
        let res = unsafe {
            drive_present_batch(
                &mixed_v,
                &[1],
                mixed_scs.as_ptr(),
                mixed_imgs.as_ptr(),
                mixed_results.as_mut_ptr(),
                waits.len() as u32,
                waits.as_ptr(),
                &mut mixed,
            )
        };
        assert_eq!(res, VK_ERROR_OUT_OF_DATE_KHR);
        assert_eq!(mixed_results, [VK_ERROR_OUT_OF_DATE_KHR, VK_SUCCESS]);
        assert_eq!(mixed.real_calls.len(), 1);
        assert_eq!(mixed.real_calls[0], (vec![20], vec![3], 2));

        // 3. Mixed batch where virtual consumes waits without next_semaphore -> real swapchain
        // receives 0 wait semaphores.
        let mut consumed = MockPresentBackend {
            virtual_outcomes: vec![(
                10,
                PresentVirtualOutcome {
                    result: VK_SUCCESS,
                    consumed_waits: true,
                    next_semaphore: None,
                },
            )],
            virtual_calls: Vec::new(),
            real_calls: Vec::new(),
            real_result: VK_SUBOPTIMAL_KHR,
        };
        let consumed_imgs = [1u32, 2u32];
        let res = unsafe {
            drive_present_batch(
                &mixed_v,
                &[1],
                mixed_scs.as_ptr(),
                consumed_imgs.as_ptr(),
                std::ptr::null_mut(),
                waits.len() as u32,
                waits.as_ptr(),
                &mut consumed,
            )
        };
        assert_eq!(res, VK_SUBOPTIMAL_KHR);
        assert_eq!(consumed.real_calls.len(), 1);
        assert_eq!(consumed.real_calls[0], (vec![20], vec![2], 0));
    }
}
