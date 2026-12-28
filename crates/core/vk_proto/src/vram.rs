//! Fair-share GPU memory budget calculations and Vulkan `VK_EXT_memory_budget`
//! `pNext`-chain clamping shared by `vk_layer` (Linux) and `hook_video` (Windows).
//!
//! When 2–16 split-screen copies share one GPU, each queries `VK_EXT_memory_budget`
//! (or DXGI `QueryVideoMemoryInfo` on Windows) and sizes its streaming pools for the
//! entire GPU. Clamping device-local heap budgets to `min(real_budget, fair_cap)`—where
//! `fair_cap` is `max(85% * physical_heap / share, min(physical_heap, 512 MiB))`—lets
//! engines downsize streaming pools gracefully without thrashing, while never
//! double-dividing when the OS or driver has already lowered `heapBudget`.

use crate::vk_ffi::{
    VK_MAX_MEMORY_HEAPS, VK_MEMORY_HEAP_DEVICE_LOCAL_BIT,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT, VkBaseOutStructure,
    VkPhysicalDeviceMemoryBudgetPropertiesEXT, VkPhysicalDeviceMemoryProperties2,
};

/// Headroom left for the compositor and shared frame textures (85% to copies).
const USABLE_PCT: u64 = 85;
/// Safety floor (512 MiB) so tiny GPUs or 4-way splits on small cards never report near-zero.
const MIN_BUDGET_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum `pNext` hops inspected so a malformed or cyclic chain can never loop forever.
const MAX_PNEXT_DEPTH: usize = 64;

/// Summary of the first device-local Vulkan heap clamped by [`clamp_vulkan_budget_with`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VulkanBudgetClamp {
    /// Reported `heapBudget` (bytes) before clamping.
    pub before: u64,
    /// Clamped `heapBudget` (bytes) written back to the struct.
    pub capped: u64,
    /// Total physical size (bytes) of the device-local heap.
    pub heap_size: u64,
}

/// Parses a `PEERPARTY_VRAM_SHARE` value into a valid fair-share divisor (`2..=16`).
///
/// ```
/// use peerparty_vk_proto::vram::parse_vram_share;
///
/// assert_eq!(parse_vram_share(Some("4")), Some(4));
/// assert_eq!(parse_vram_share(Some("1")), None);
/// assert_eq!(parse_vram_share(Some("17")), None);
/// ```
pub fn parse_vram_share(raw: Option<&str>) -> Option<u32> {
    raw?.trim()
        .parse::<u32>()
        .ok()
        .filter(|&n| (2..=16).contains(&n))
}

/// Computes the fair-share VRAM budget cap for one copy out of `share`, never exceeding
/// `real_budget` and never double-dividing when the OS or driver already reduced `real_budget`.
///
/// ```
/// use peerparty_vk_proto::vram::fair_budget;
///
/// const GIB: u64 = 1024 * 1024 * 1024;
/// // 8 GiB GPU shared across 2 copies -> 85% * 8 GiB / 2.
/// assert_eq!(fair_budget(8 * GIB, 7 * GIB, 2), (8 * GIB * 85 / 100) / 2);
/// // Already lower than fair cap -> never double-divided.
/// assert_eq!(fair_budget(8 * GIB, 2 * GIB, 2), 2 * GIB);
/// ```
pub fn fair_budget(physical_bytes: u64, real_budget: u64, share: u32) -> u64 {
    if share <= 1 || physical_bytes == 0 || real_budget == 0 {
        return real_budget;
    }
    let usable = physical_bytes.saturating_mul(USABLE_PCT) / 100;
    let floor = physical_bytes.min(MIN_BUDGET_BYTES);
    let fair_cap = (usable / u64::from(share)).max(floor);
    real_budget.min(fair_cap)
}

/// Walks `props`'s `pNext` chain and clamps any `VkPhysicalDeviceMemoryBudgetPropertiesEXT`
/// device-local heap budgets using `share` (`2..=16`).
///
/// Returns the first clamped heap's `(before, capped, heap_size)` for one-shot diagnostics,
/// or `None` if no heap was reduced.
///
/// # Safety
/// When non-null, `props` must point to a valid, writable `VkPhysicalDeviceMemoryProperties2`
/// whose `p_next` chain consists of valid Vulkan output structs matching their `s_type`.
pub unsafe fn clamp_vulkan_budget_with(
    props: *mut VkPhysicalDeviceMemoryProperties2,
    share: u32,
) -> Option<VulkanBudgetClamp> {
    if !(2..=16).contains(&share) || props.is_null() {
        return None;
    }
    let mut first_clamped = None;
    // SAFETY: Caller guarantees `props` and every reachable `p_next` node are valid and writable;
    // the walk is bounded by `MAX_PNEXT_DEPTH` and `heap_count` is clamped to `VK_MAX_MEMORY_HEAPS`.
    unsafe {
        let mem = &(*props).memory_properties;
        let heap_count = (mem.memory_heap_count as usize).min(VK_MAX_MEMORY_HEAPS);
        let mut cur = (*props).p_next.cast::<VkBaseOutStructure>();
        for _ in 0..MAX_PNEXT_DEPTH {
            if cur.is_null() {
                break;
            }
            if (*cur).s_type == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT {
                let budget = &mut *cur.cast::<VkPhysicalDeviceMemoryBudgetPropertiesEXT>();
                for (heap, slot) in mem
                    .memory_heaps
                    .iter()
                    .zip(&mut budget.heap_budget)
                    .take(heap_count)
                {
                    if heap.flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT == 0 {
                        continue;
                    }
                    let before = *slot;
                    let capped = fair_budget(heap.size, before, share);
                    if capped < before {
                        *slot = capped;
                        if first_clamped.is_none() {
                            first_clamped = Some(VulkanBudgetClamp {
                                before,
                                capped,
                                heap_size: heap.size,
                            });
                        }
                    }
                }
            }
            cur = (*cur).p_next;
        }
    }
    first_clamped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vk_ffi::{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2, VkMemoryHeap,
        VkPhysicalDeviceMemoryProperties,
    };
    use std::ffi::c_void;
    use std::ptr;

    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;

    #[test]
    fn parse_vram_share_accepts_2_to_16_and_rejects_invalid() {
        assert_eq!(parse_vram_share(None), None);
        assert_eq!(parse_vram_share(Some("")), None);
        assert_eq!(parse_vram_share(Some("   ")), None);
        assert_eq!(parse_vram_share(Some("0")), None);
        assert_eq!(parse_vram_share(Some("1")), None);
        assert_eq!(parse_vram_share(Some("17")), None);
        assert_eq!(parse_vram_share(Some("-2")), None);
        assert_eq!(parse_vram_share(Some("two")), None);
        assert_eq!(parse_vram_share(Some("2")), Some(2));
        assert_eq!(parse_vram_share(Some(" 4 ")), Some(4));
        assert_eq!(parse_vram_share(Some("16")), Some(16));
    }

    #[test]
    fn fair_budget_caps_without_double_dividing() {
        // 8 GiB GPU, 2 copies: fair cap = 85% * 8 GiB / 2 = 3.4 GiB.
        assert_eq!(fair_budget(8 * GIB, 7 * GIB, 2), (8 * GIB * 85 / 100) / 2);

        // If the driver already lowered the budget to 2.5 GiB, keep it (never double-divide).
        assert_eq!(fair_budget(8 * GIB, 2560 * MIB, 2), 2560 * MIB);

        // 4 copies on 2 GiB GPU: 85% * 2 GiB / 4 = 435 MiB -> clamped up to 512 MiB floor.
        assert_eq!(fair_budget(2 * GIB, 1800 * MIB, 4), 512 * MIB);

        // Tiny GPU under 512 MiB: floor doesn't exceed physical size or real budget.
        assert_eq!(fair_budget(256 * MIB, 200 * MIB, 4), 200 * MIB);

        // Share <= 1 or zero inputs leave real_budget untouched.
        assert_eq!(fair_budget(8 * GIB, 7 * GIB, 1), 7 * GIB);
        assert_eq!(fair_budget(8 * GIB, 7 * GIB, 0), 7 * GIB);
        assert_eq!(fair_budget(0, 7 * GIB, 2), 7 * GIB);
        assert_eq!(fair_budget(8 * GIB, 0, 2), 0);
    }

    #[test]
    fn clamp_vulkan_budget_walks_pnext_and_only_clamps_device_local_heaps() {
        let mut tail = VkBaseOutStructure {
            s_type: 999_999,
            p_next: ptr::null_mut(),
        };
        let mut budget = VkPhysicalDeviceMemoryBudgetPropertiesEXT {
            s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
            p_next: (&mut tail as *mut VkBaseOutStructure).cast::<c_void>(),
            heap_budget: [0; VK_MAX_MEMORY_HEAPS],
            heap_usage: [0; VK_MAX_MEMORY_HEAPS],
        };
        budget.heap_budget[0] = 7 * GIB;
        budget.heap_usage[0] = GIB;
        budget.heap_budget[1] = 12 * GIB;
        budget.heap_usage[1] = 2 * GIB;
        budget.heap_budget[2] = 3 * GIB;
        budget.heap_usage[2] = 512 * MIB;

        let mut head = VkBaseOutStructure {
            s_type: 123_456,
            p_next: (&mut budget as *mut VkPhysicalDeviceMemoryBudgetPropertiesEXT)
                .cast::<VkBaseOutStructure>(),
        };

        let mut props = VkPhysicalDeviceMemoryProperties2 {
            s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
            p_next: (&mut head as *mut VkBaseOutStructure).cast::<c_void>(),
            memory_properties: VkPhysicalDeviceMemoryProperties::default(),
        };
        props.memory_properties.memory_heap_count = 3;
        props.memory_properties.memory_heaps[0] = VkMemoryHeap {
            size: 8 * GIB,
            flags: VK_MEMORY_HEAP_DEVICE_LOCAL_BIT,
        };
        props.memory_properties.memory_heaps[1] = VkMemoryHeap {
            size: 16 * GIB,
            flags: 0,
        };
        props.memory_properties.memory_heaps[2] = VkMemoryHeap {
            size: 4 * GIB,
            flags: VK_MEMORY_HEAP_DEVICE_LOCAL_BIT | 0x2,
        };

        // SAFETY: `props`, `head`, `budget`, and `tail` are initialized valid Vulkan structs for this test.
        let first = unsafe { clamp_vulkan_budget_with(&mut props, 2) };
        let expected_primary = (8 * GIB * 85 / 100) / 2;
        assert_eq!(
            first,
            Some(VulkanBudgetClamp {
                before: 7 * GIB,
                capped: expected_primary,
                heap_size: 8 * GIB,
            })
        );
        assert_eq!(
            budget.heap_budget[0], expected_primary,
            "primary device-local heap capped"
        );
        assert_eq!(budget.heap_usage[0], GIB, "heap usage untouched");
        assert_eq!(budget.heap_budget[1], 12 * GIB, "system RAM heap untouched");
        assert_eq!(budget.heap_usage[1], 2 * GIB, "system RAM usage untouched");
        assert_eq!(
            budget.heap_budget[2],
            (4 * GIB * 85 / 100) / 2,
            "secondary device-local heap capped"
        );
        assert_eq!(budget.heap_usage[2], 512 * MIB, "heap usage untouched");
    }

    #[test]
    fn clamp_vulkan_budget_ignores_null_invalid_share_and_handles_cyclic_pnext() {
        assert_eq!(
            // SAFETY: `clamp_vulkan_budget_with` returns `None` immediately for null `props`.
            unsafe { clamp_vulkan_budget_with(ptr::null_mut(), 2) },
            None
        );

        let mut budget = VkPhysicalDeviceMemoryBudgetPropertiesEXT {
            s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
            p_next: ptr::null_mut(),
            heap_budget: [0; VK_MAX_MEMORY_HEAPS],
            heap_usage: [0; VK_MAX_MEMORY_HEAPS],
        };
        budget.heap_budget[0] = 7 * GIB;

        let mut props = VkPhysicalDeviceMemoryProperties2 {
            s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
            p_next: (&mut budget as *mut VkPhysicalDeviceMemoryBudgetPropertiesEXT)
                .cast::<c_void>(),
            memory_properties: VkPhysicalDeviceMemoryProperties::default(),
        };
        props.memory_properties.memory_heap_count = 1;
        props.memory_properties.memory_heaps[0] = VkMemoryHeap {
            size: 8 * GIB,
            flags: VK_MEMORY_HEAP_DEVICE_LOCAL_BIT,
        };

        // Disabled or out-of-range share values leave budgets untouched.
        for bad_share in [0, 1, 17, u32::MAX] {
            assert_eq!(
                // SAFETY: `props` and `budget` are valid initialized structs for this test.
                unsafe { clamp_vulkan_budget_with(&mut props, bad_share) },
                None
            );
            assert_eq!(budget.heap_budget[0], 7 * GIB);
        }

        // Cyclic pNext chain terminates cleanly at the safety bound.
        let mut cycle = VkBaseOutStructure {
            s_type: 42,
            p_next: ptr::null_mut(),
        };
        let cycle_ptr: *mut VkBaseOutStructure = std::ptr::addr_of_mut!(cycle);
        // SAFETY: `cycle_ptr` is derived from `cycle` and remains valid for this test;
        // setting a self-loop through one raw pointer avoids invalidating its Stacked Borrows tag.
        unsafe {
            (*cycle_ptr).p_next = cycle_ptr;
        }
        props.p_next = cycle_ptr.cast::<c_void>();
        // SAFETY: `props` is initialized and `cycle_ptr` forms a valid self-referential node.
        assert_eq!(unsafe { clamp_vulkan_budget_with(&mut props, 2) }, None);
    }
}
