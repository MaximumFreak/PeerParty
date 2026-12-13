//! Platform-independent core helpers for zero-copy virtual Vulkan swapchains shared
//! between `vk_layer` (Linux DMA-BUF) and `hook_video` (Windows D3D11 interop).

use std::ffi::c_void;
use std::time::{Duration, Instant};

use peerparty_protocol::env;
use peerparty_protocol::frame_ring::SLOTS;

use crate::dmabuf::{vk_format_raw_unorm, vk_format_to_dxgi};
use crate::vk_ffi::{
    VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_TRANSFER_WRITE_BIT,
    VK_ERROR_INITIALIZATION_FAILED, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT,
    VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
    VK_IMAGE_USAGE_STORAGE_BIT, VK_INCOMPLETE, VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT,
    VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
    VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_QUEUE_FAMILY_EXTERNAL,
    VK_QUEUE_FAMILY_IGNORED, VK_SHARING_MODE_CONCURRENT, VK_SHARING_MODE_EXCLUSIVE,
    VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
    VK_SUCCESS, VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR, VkBaseInStructure, VkFlags, VkFormat,
    VkImage, VkImageFormatListCreateInfo, VkImageMemoryBarrier, VkImageSubresourceRange, VkResult,
    VkSwapchainKHR, raw,
};

/// Base value for synthetic non-null `VkSwapchainKHR` handles owned by PeerParty (`"PPVS"`).
pub const VIRTUAL_SWAPCHAIN_HANDLE_BASE: VkSwapchainKHR = 0x5050_5653_0000_0001;

/// Maximum width or height supported by a virtual swapchain image.
pub const MAX_VIRTUAL_SWAPCHAIN_DIMENSION: u32 = 16_384;

/// Swapchain create flags supported by virtual swapchains (`MUTABLE_FORMAT_BIT_KHR` only).
pub const ALLOWED_VIRTUAL_SWAPCHAIN_FLAGS: VkFlags = VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR;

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
            subresource_range: VkImageSubresourceRange {
                aspect_mask: VK_IMAGE_ASPECT_COLOR_BIT,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            },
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
        raw::ImageBarrier {
            s_type: self.barrier.s_type,
            next: self.barrier.p_next as usize,
            src_access: self.barrier.src_access_mask,
            dst_access: self.barrier.dst_access_mask,
            old_layout: self.barrier.old_layout,
            new_layout: self.barrier.new_layout,
            src_family: self.barrier.src_queue_family_index,
            dst_family: self.barrier.dst_queue_family_index,
            image: self.barrier.image,
            aspect: self.barrier.subresource_range.aspect_mask,
            base_mip: self.barrier.subresource_range.base_mip_level,
            mips: self.barrier.subresource_range.level_count,
            base_layer: self.barrier.subresource_range.base_array_layer,
            layers: self.barrier.subresource_range.layer_count,
        }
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
}
