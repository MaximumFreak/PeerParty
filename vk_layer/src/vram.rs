//! Fair-share Vulkan VRAM budget reporting for Linux/SteamOS split-screen copies
//! (`PEERPARTY_VRAM_SHARE`).
//!
//! When 2–16 copies share one GPU, each queries `vkGetPhysicalDeviceMemoryProperties2`
//! (`VK_EXT_memory_budget`) and sizes its streaming pools for the entire GPU. Clamping
//! device-local heap budgets to `min(real_budget, fair_cap)`—where `fair_cap` is
//! `max(85% * physical_heap / share, min(physical_heap, 512 MiB))`—lets engines and
//! DXVK/VKD3D-Proton downsize streaming pools gracefully without thrashing, while never
//! double-dividing when the driver has already lowered `heapBudget`.

use std::sync::OnceLock;

use peerparty_protocol::env;

use crate::vk;

/// Headroom left for the compositor and shared frame textures (85% to copies).
const USABLE_PCT: u64 = 85;
/// Safety floor (512 MiB) so tiny GPUs or 4-way splits on small cards never report near-zero.
const MIN_BUDGET_BYTES: u64 = 512 * 1024 * 1024;

static VRAM_SHARE: OnceLock<Option<u32>> = OnceLock::new();

/// Parses a `PEERPARTY_VRAM_SHARE` value into a valid fair-share divisor (`2..=16`).
pub(crate) fn parse_vram_share(raw: Option<&str>) -> Option<u32> {
    raw?.trim()
        .parse::<u32>()
        .ok()
        .filter(|&n| (2..=16).contains(&n))
}

/// Fair-share divisor (`2..=16`) when `PEERPARTY_VRAM_SHARE` is enabled, else `None`.
pub(crate) fn vram_share() -> Option<u32> {
    *VRAM_SHARE.get_or_init(|| {
        let raw = std::env::var(env::VRAM_SHARE).ok();
        parse_vram_share(raw.as_deref())
    })
}

/// Computes the fair-share VRAM budget cap for one copy out of `share`, never exceeding
/// `real_budget` and never double-dividing when the driver already reduced `real_budget`.
pub(crate) fn fair_budget(physical_bytes: u64, real_budget: u64, share: u32) -> u64 {
    if share <= 1 || physical_bytes == 0 || real_budget == 0 {
        return real_budget;
    }
    let usable = physical_bytes.saturating_mul(USABLE_PCT) / 100;
    let floor = physical_bytes.min(MIN_BUDGET_BYTES);
    let fair_cap = (usable / u64::from(share)).max(floor);
    real_budget.min(fair_cap)
}

/// Walks a `VkPhysicalDeviceMemoryProperties2`'s `pNext` chain and clamps any
/// `VkPhysicalDeviceMemoryBudgetPropertiesEXT` device-local heap budgets to this copy's
/// fair share (`PEERPARTY_VRAM_SHARE`).
pub(crate) fn clamp_vulkan_budget(props: *mut vk::VkPhysicalDeviceMemoryProperties2) {
    let Some(n) = vram_share() else { return };
    clamp_vulkan_budget_with(props, n);
}

/// Walks `props`'s `pNext` chain and clamps device-local heap budgets using `share`.
pub(crate) fn clamp_vulkan_budget_with(
    props: *mut vk::VkPhysicalDeviceMemoryProperties2,
    share: u32,
) {
    if !(2..=16).contains(&share) || props.is_null() {
        return;
    }
    unsafe {
        let mem = &(*props).memory_properties;
        let heap_count = (mem.memory_heap_count as usize).min(vk::VK_MAX_MEMORY_HEAPS);
        let mut cur = (*props).p_next.cast::<vk::VkBaseOutStructure>();
        // Bound chain length so a malformed or cyclic pNext can never loop forever.
        for _ in 0..64 {
            if cur.is_null() {
                break;
            }
            if (*cur).s_type == vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT {
                let budget = &mut *cur.cast::<vk::VkPhysicalDeviceMemoryBudgetPropertiesEXT>();
                for i in 0..heap_count {
                    let heap = mem.memory_heaps[i];
                    if heap.flags & vk::VK_MEMORY_HEAP_DEVICE_LOCAL_BIT == 0 {
                        continue;
                    }
                    let before = budget.heap_budget[i];
                    let capped = fair_budget(heap.size, before, share);
                    if capped < before {
                        budget.heap_budget[i] = capped;
                    }
                }
            }
            cur = (*cur).p_next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let mut tail = vk::VkBaseOutStructure {
            s_type: 999_999,
            p_next: ptr::null_mut(),
        };
        let mut budget = vk::VkPhysicalDeviceMemoryBudgetPropertiesEXT {
            s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
            p_next: (&mut tail as *mut vk::VkBaseOutStructure).cast::<c_void>(),
            heap_budget: [0; vk::VK_MAX_MEMORY_HEAPS],
            heap_usage: [0; vk::VK_MAX_MEMORY_HEAPS],
        };
        budget.heap_budget[0] = 7 * GIB;
        budget.heap_usage[0] = GIB;
        budget.heap_budget[1] = 12 * GIB;
        budget.heap_usage[1] = 2 * GIB;
        budget.heap_budget[2] = 3 * GIB;
        budget.heap_usage[2] = 512 * MIB;

        let mut head = vk::VkBaseOutStructure {
            s_type: 123_456,
            p_next: (&mut budget as *mut vk::VkPhysicalDeviceMemoryBudgetPropertiesEXT)
                .cast::<vk::VkBaseOutStructure>(),
        };

        let mut props = vk::VkPhysicalDeviceMemoryProperties2 {
            s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
            p_next: (&mut head as *mut vk::VkBaseOutStructure).cast::<c_void>(),
            memory_properties: vk::VkPhysicalDeviceMemoryProperties::default(),
        };
        props.memory_properties.memory_heap_count = 3;
        props.memory_properties.memory_heaps[0] = vk::VkMemoryHeap {
            size: 8 * GIB,
            flags: vk::VK_MEMORY_HEAP_DEVICE_LOCAL_BIT,
        };
        props.memory_properties.memory_heaps[1] = vk::VkMemoryHeap {
            size: 16 * GIB,
            flags: 0,
        };
        props.memory_properties.memory_heaps[2] = vk::VkMemoryHeap {
            size: 4 * GIB,
            flags: vk::VK_MEMORY_HEAP_DEVICE_LOCAL_BIT | 0x2,
        };

        clamp_vulkan_budget_with(&mut props, 2);

        assert_eq!(
            budget.heap_budget[0],
            (8 * GIB * 85 / 100) / 2,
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
        clamp_vulkan_budget_with(ptr::null_mut(), 2);

        let mut budget = vk::VkPhysicalDeviceMemoryBudgetPropertiesEXT {
            s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
            p_next: ptr::null_mut(),
            heap_budget: [0; vk::VK_MAX_MEMORY_HEAPS],
            heap_usage: [0; vk::VK_MAX_MEMORY_HEAPS],
        };
        budget.heap_budget[0] = 7 * GIB;

        let mut props = vk::VkPhysicalDeviceMemoryProperties2 {
            s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
            p_next: (&mut budget as *mut vk::VkPhysicalDeviceMemoryBudgetPropertiesEXT)
                .cast::<c_void>(),
            memory_properties: vk::VkPhysicalDeviceMemoryProperties::default(),
        };
        props.memory_properties.memory_heap_count = 1;
        props.memory_properties.memory_heaps[0] = vk::VkMemoryHeap {
            size: 8 * GIB,
            flags: vk::VK_MEMORY_HEAP_DEVICE_LOCAL_BIT,
        };

        // Disabled or out-of-range share values leave budgets untouched.
        for bad_share in [0, 1, 17, u32::MAX] {
            clamp_vulkan_budget_with(&mut props, bad_share);
            assert_eq!(budget.heap_budget[0], 7 * GIB);
        }

        // Cyclic pNext chain terminates cleanly at the safety bound.
        let mut cycle = vk::VkBaseOutStructure {
            s_type: 42,
            p_next: ptr::null_mut(),
        };
        cycle.p_next = &mut cycle as *mut vk::VkBaseOutStructure;
        props.p_next = (&mut cycle as *mut vk::VkBaseOutStructure).cast::<c_void>();
        clamp_vulkan_budget_with(&mut props, 2);
    }
}
