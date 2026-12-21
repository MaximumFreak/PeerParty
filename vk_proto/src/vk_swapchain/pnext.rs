use super::*;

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
        // SAFETY: Caller guarantees every reachable `p_next` node is a valid `VkBaseInStructure`.
        if unsafe { (*cur).s_type } == VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO {
            let list = cur.cast::<VkImageFormatListCreateInfo>();
            // SAFETY: `s_type` matched `VkImageFormatListCreateInfo`.
            let count = unsafe { (*list).view_format_count } as usize;
            // SAFETY: `s_type` matched `VkImageFormatListCreateInfo`.
            let ptr = unsafe { (*list).p_view_formats };
            if count > 0 && !ptr.is_null() {
                let bounded = count.min(MAX_VIEW_FORMATS);
                // SAFETY: Caller guarantees `p_view_formats` is valid for `view_format_count` reads.
                return (0..bounded).map(|i| unsafe { *ptr.add(i) }).collect();
            }
            return Vec::new();
        }
        // SAFETY: Caller guarantees every reachable `p_next` node is a valid `VkBaseInStructure`.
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
        // SAFETY: Caller guarantees every reachable `p_next` node is a valid `VkBaseInStructure`.
        if unsafe { (*cur).s_type } == VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT {
            let info = cur.cast::<VkSwapchainPresentFenceInfoEXT>();
            // SAFETY: `s_type` matched `VkSwapchainPresentFenceInfoEXT`.
            let count = unsafe { (*info).swapchain_count } as usize;
            // SAFETY: `s_type` matched `VkSwapchainPresentFenceInfoEXT`.
            let ptr = unsafe { (*info).p_fences };
            if batch_index < count && !ptr.is_null() {
                // SAFETY: `batch_index < count` and caller guarantees `p_fences` is valid for `count` reads.
                let fence = unsafe { *ptr.add(batch_index) };
                if fence != 0 {
                    return Some(fence);
                }
            }
            return None;
        }
        // SAFETY: Caller guarantees every reachable `p_next` node is a valid `VkBaseInStructure`.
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
        // SAFETY: Caller guarantees every reachable `p_next` node is a valid `VkBaseInStructure`.
        if unsafe { (*cur).s_type } == VK_STRUCTURE_TYPE_SWAPCHAIN_CALIBRATED_TIMESTAMP_INFO_EXT {
            let info = cur.cast::<VkSwapchainCalibratedTimestampInfoEXT>();
            // SAFETY: `s_type` matched `VkSwapchainCalibratedTimestampInfoEXT`.
            let sc = unsafe { (*info).swapchain };
            return (sc != 0).then_some(sc);
        }
        // SAFETY: Caller guarantees every reachable `p_next` node is a valid `VkBaseInStructure`.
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
            // SAFETY: `ptr` was created exclusively via `Box::into_raw` in `PresentPNextSlice::new`.
            unsafe { drop(Box::from_raw(ptr)) };
        }
        for (ptr, _) in self.mode_nodes.drain(..) {
            // SAFETY: `ptr` was created exclusively via `Box::into_raw` in `PresentPNextSlice::new`.
            unsafe { drop(Box::from_raw(ptr)) };
        }
        for (ptr, _) in self.id_nodes.drain(..) {
            // SAFETY: `ptr` was created exclusively via `Box::into_raw` in `PresentPNextSlice::new`.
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
            // SAFETY: Caller guarantees every reachable `p_next` node is a valid `VkBaseInStructure`.
            let next = unsafe { (*cur).p_next };
            // SAFETY: Caller guarantees every reachable `p_next` node is a valid `VkBaseInStructure`.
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
            // SAFETY: Caller guarantees every reachable `p_next` node is a valid `VkBaseInStructure`.
            let s_type = unsafe { (*cur).s_type };
            match s_type {
                VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT => {
                    let src = cur.cast::<VkSwapchainPresentFenceInfoEXT>();
                    // SAFETY: `s_type` matched the cast Vulkan `pNext` struct.
                    let src_count = unsafe { (*src).swapchain_count } as usize;
                    // SAFETY: `s_type` matched `VkSwapchainPresentFenceInfoEXT`.
                    let src_ptr = unsafe { (*src).p_fences };
                    let buf: Vec<VkFence> = real_indices
                        .iter()
                        .map(|&idx| {
                            if idx < src_count && !src_ptr.is_null() {
                                // SAFETY: `idx < src_count` and caller guarantees array pointer is valid for `src_count` reads.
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
                    // SAFETY: `s_type` matched the cast Vulkan `pNext` struct.
                    let src_count = unsafe { (*src).swapchain_count } as usize;
                    // SAFETY: `s_type` matched `VkSwapchainPresentModeInfoEXT`.
                    let src_ptr = unsafe { (*src).p_present_modes };
                    let buf: Vec<u32> = real_indices
                        .iter()
                        .map(|&idx| {
                            if idx < src_count && !src_ptr.is_null() {
                                // SAFETY: `idx < src_count` and caller guarantees array pointer is valid for `src_count` reads.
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
                    // SAFETY: `s_type` matched the cast Vulkan `pNext` struct.
                    let src_count = unsafe { (*src).swapchain_count } as usize;
                    // SAFETY: `s_type` matched `VkPresentIdKHR`.
                    let src_ptr = unsafe { (*src).p_present_ids };
                    let buf: Vec<u64> = real_indices
                        .iter()
                        .map(|&idx| {
                            if idx < src_count && !src_ptr.is_null() {
                                // SAFETY: `idx < src_count` and caller guarantees array pointer is valid for `src_count` reads.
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
            // SAFETY: Caller guarantees every reachable `p_next` node is a valid `VkBaseInStructure`.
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
        // SAFETY: Caller guarantees `p_count` is valid and writable when non-null.
        unsafe { *p_count = total as u32 };
        return VK_SUCCESS;
    }
    // SAFETY: Caller guarantees `p_count` is valid and readable when non-null.
    let cap = unsafe { *p_count } as usize;
    let to_write = cap.min(total);
    for (i, &img) in images.iter().take(to_write).enumerate() {
        // SAFETY: `i < to_write <= cap` and caller guarantees `p_images` has `cap` writable slots.
        unsafe { *p_images.add(i) = img };
    }
    // SAFETY: Caller guarantees `p_count` is valid and writable when non-null.
    unsafe { *p_count = to_write as u32 };
    if to_write < total {
        VK_INCOMPLETE
    } else {
        VK_SUCCESS
    }
}

// Retained for non-virtual capture rings (`vk_layer/src/capture.rs`, `hook_video/src/video/vkcapture.rs`).
pub use crate::swapchain_lifecycle::pick_round_robin_slot;
