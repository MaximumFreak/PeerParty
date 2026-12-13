//! Platform-independent core helpers for zero-copy virtual Vulkan swapchains shared
//! between `vk_layer` (Linux DMA-BUF) and `hook_video` (Windows D3D11 interop).

use std::ffi::c_void;

use peerparty_protocol::env;
use peerparty_protocol::frame_ring::SLOTS;

use crate::vk_ffi::{
    VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_TRANSFER_WRITE_BIT,
    VK_ERROR_INITIALIZATION_FAILED, VK_IMAGE_USAGE_STORAGE_BIT, VK_INCOMPLETE,
    VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
    VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_QUEUE_FAMILY_IGNORED,
    VK_SHARING_MODE_CONCURRENT, VK_SHARING_MODE_EXCLUSIVE,
    VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, VK_SUCCESS,
    VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR, VkBaseInStructure, VkFlags, VkFormat, VkImage,
    VkImageFormatListCreateInfo, VkResult, VkSwapchainKHR,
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
///
/// Callers perform their platform-specific pixel-format compatibility check separately.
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

/// Per-slot acquire and GPU submission state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotState {
    pub acquired: bool,
    pub gpu_pending: bool,
}

/// Picks the next free slot index in `0..slots.len()` starting round-robin from `next_idx`.
/// Never picks a slot currently `acquired` by the game or still `gpu_pending`. When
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
        !slots[i].acquired && !slots[i].gpu_pending && (!check_busy || !is_busy(i))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vk_ffi::{
        VK_ACCESS_MEMORY_WRITE_BIT, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        VK_IMAGE_USAGE_SAMPLED_BIT, VK_IMAGE_USAGE_TRANSFER_DST_BIT,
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

        slots[2].acquired = true;
        assert_eq!(pick_virtual_slot(&slots, 0, true, true, |_| false), None);
        assert_eq!(pick_virtual_slot(&[], 0, false, true, |_| false), None);
    }
}
