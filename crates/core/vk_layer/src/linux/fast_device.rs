//! Lock-free inline cache of per-device passthrough Vulkan dispatch pointers.
//!
//! Mirrors `FastQueueSubmitTable<N>` (`vk_proto::vk_dispatch`) so steady-state
//! `vkAcquireNextImage*KHR` and `vkQueuePresentKHR` passthrough calls avoid taking
//! the global `DEVICES` `RwLock` when no virtual swapchain or capture is active.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::sync::Mutex;
use crate::vk;

/// Default inline slot count for lock-free per-`VkDevice` passthrough caches.
pub(super) const FAST_DEVICE_SLOTS: usize = 8;

/// Cached per-device flags and downstream function pointers for `FastDeviceTable`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FastDeviceFns {
    pub(super) capture_enabled: bool,
    pub(super) has_virtual_swapchain: bool,
    pub(super) acquire_next_image: usize,
    pub(super) acquire_next_image2: usize,
    pub(super) queue_present: usize,
}

/// Cache-line-aligned lock-free slot for a live `VkDevice`.
#[repr(align(64))]
pub(super) struct FastDeviceSlot {
    /// `0` means empty; non-zero holds a live Vulkan device dispatch key.
    device_key: AtomicUsize,
    capture_enabled: AtomicBool,
    has_virtual_swapchain: AtomicBool,
    acquire_next_image: AtomicUsize,
    acquire_next_image2: AtomicUsize,
    queue_present: AtomicUsize,
}

impl FastDeviceSlot {
    const fn empty() -> Self {
        Self {
            device_key: AtomicUsize::new(0),
            capture_enabled: AtomicBool::new(false),
            has_virtual_swapchain: AtomicBool::new(false),
            acquire_next_image: AtomicUsize::new(0),
            acquire_next_image2: AtomicUsize::new(0),
            queue_present: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub(super) fn capture_enabled(&self) -> bool {
        self.capture_enabled.load(Ordering::Acquire)
    }

    #[inline]
    pub(super) fn has_virtual_swapchain(&self) -> bool {
        self.has_virtual_swapchain.load(Ordering::Acquire)
    }

    #[inline]
    pub(super) fn acquire_next_image_ptr(&self) -> *const () {
        std::ptr::with_exposed_provenance(self.acquire_next_image.load(Ordering::Acquire))
    }

    #[inline]
    pub(super) fn acquire_next_image2_ptr(&self) -> *const () {
        std::ptr::with_exposed_provenance(self.acquire_next_image2.load(Ordering::Acquire))
    }

    #[inline]
    pub(super) fn queue_present_ptr(&self) -> *const () {
        std::ptr::with_exposed_provenance(self.queue_present.load(Ordering::Acquire))
    }
}

/// Fixed-size lock-free per-`VkDevice` dispatch cache with `N` cache-line-aligned slots.
pub(super) struct FastDeviceTable<const N: usize> {
    slots: [FastDeviceSlot; N],
    write_lock: Mutex<()>,
}

impl<const N: usize> FastDeviceTable<N> {
    pub(super) const fn new() -> Self {
        Self {
            slots: [const { FastDeviceSlot::empty() }; N],
            write_lock: Mutex::new(()),
        }
    }

    /// Lock-free lookup by Vulkan device dispatch key.
    #[inline]
    pub(super) fn fast_slot(&self, device_key: usize) -> Option<&FastDeviceSlot> {
        if device_key == 0 {
            return None;
        }
        self.slots
            .iter()
            .find(|slot| slot.device_key.load(Ordering::Acquire) == device_key)
    }

    /// Inserts or updates a device slot. Returns `false` if all `N` inline slots are occupied.
    pub(super) fn insert(&self, device_key: usize, fns: FastDeviceFns) -> bool {
        if device_key == 0 {
            return false;
        }
        let _guard = self.write_lock.lock();
        let target = self
            .slots
            .iter()
            .find(|slot| slot.device_key.load(Ordering::Relaxed) == device_key)
            .or_else(|| {
                self.slots
                    .iter()
                    .find(|slot| slot.device_key.load(Ordering::Relaxed) == 0)
            });
        let Some(slot) = target else {
            return false;
        };
        slot.capture_enabled
            .store(fns.capture_enabled, Ordering::Release);
        slot.has_virtual_swapchain
            .store(fns.has_virtual_swapchain, Ordering::Release);
        slot.acquire_next_image
            .store(fns.acquire_next_image, Ordering::Release);
        slot.acquire_next_image2
            .store(fns.acquire_next_image2, Ordering::Release);
        slot.queue_present
            .store(fns.queue_present, Ordering::Release);
        slot.device_key.store(device_key, Ordering::Release);
        true
    }

    /// Updates `has_virtual_swapchain` for `device_key` if it occupies an inline slot.
    pub(super) fn set_has_virtual_swapchain(&self, device_key: usize, active: bool) {
        if let Some(slot) = self.fast_slot(device_key) {
            slot.has_virtual_swapchain.store(active, Ordering::Release);
        }
    }

    /// Clears the inline slot owned by `device_key` before downstream `vkDestroyDevice`.
    pub(super) fn clear(&self, device_key: usize) {
        if device_key == 0 {
            return;
        }
        let _guard = self.write_lock.lock();
        for slot in &self.slots {
            if slot.device_key.load(Ordering::Relaxed) == device_key {
                slot.device_key.store(0, Ordering::Release);
                slot.acquire_next_image.store(0, Ordering::Release);
                slot.acquire_next_image2.store(0, Ordering::Release);
                slot.queue_present.store(0, Ordering::Release);
                slot.capture_enabled.store(false, Ordering::Release);
                slot.has_virtual_swapchain.store(false, Ordering::Release);
            }
        }
    }
}

pub(super) static FAST_DEVICE_TABLE: FastDeviceTable<FAST_DEVICE_SLOTS> = FastDeviceTable::new();

/// Lock-free passthrough fast path for `vkQueuePresentKHR` when neither capture nor
/// virtual swapchains are active on the queue's owning device.
///
/// # Safety
/// Caller supplies valid Vulkan arguments for `vkQueuePresentKHR`.
#[inline]
pub(super) unsafe fn try_fast_queue_present(
    queue: vk::VkQueue,
    p_present_info: *const vk::VkPresentInfoKHR,
) -> Option<vk::VkResult> {
    // SAFETY: Caller supplies a valid dispatchable Vulkan queue handle.
    let key = unsafe { super::dispatch_key(queue) };
    let slot = FAST_DEVICE_TABLE.fast_slot(key)?;
    if slot.capture_enabled() || slot.has_virtual_swapchain() {
        return None;
    }
    let raw = slot.queue_present_ptr();
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is a non-null `PfnVkQueuePresentKHR` loaded for `key` and cleared before `vkDestroyDevice`.
    let next_present = unsafe { std::mem::transmute::<*const (), vk::PfnVkQueuePresentKHR>(raw) };
    // SAFETY: Caller guarantees `queue` and `p_present_info` satisfy the `vkQueuePresentKHR` ABI contract.
    Some(unsafe { next_present(queue, p_present_info) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_device_table_insert_lookup_toggle_and_clear() {
        let table: FastDeviceTable<2> = FastDeviceTable::new();
        assert!(table.fast_slot(0).is_none());
        assert!(table.fast_slot(0x100).is_none());

        let fns_a = FastDeviceFns {
            capture_enabled: false,
            has_virtual_swapchain: false,
            acquire_next_image: 0x1111,
            acquire_next_image2: 0x2222,
            queue_present: 0x3333,
        };
        let fns_b = FastDeviceFns {
            capture_enabled: true,
            has_virtual_swapchain: false,
            acquire_next_image: 0x4444,
            acquire_next_image2: 0x5555,
            queue_present: 0x6666,
        };

        assert!(!table.insert(0, fns_a));
        assert!(table.insert(0x100, fns_a));
        assert!(table.insert(0x200, fns_b));
        // Third distinct key overflows the 2-slot inline table cleanly.
        assert!(!table.insert(0x300, fns_a));

        let Some(slot_a) = table.fast_slot(0x100) else {
            panic!("expected inline slot for 0x100");
        };
        assert!(!slot_a.capture_enabled());
        assert!(!slot_a.has_virtual_swapchain());
        assert_eq!(slot_a.acquire_next_image_ptr() as usize, 0x1111);
        assert_eq!(slot_a.acquire_next_image2_ptr() as usize, 0x2222);
        assert_eq!(slot_a.queue_present_ptr() as usize, 0x3333);

        table.set_has_virtual_swapchain(0x100, true);
        assert!(slot_a.has_virtual_swapchain());
        table.set_has_virtual_swapchain(0x100, false);
        assert!(!slot_a.has_virtual_swapchain());

        table.clear(0x100);
        assert!(table.fast_slot(0x100).is_none());
        // Cleared slot can now be reused by a new device key.
        assert!(table.insert(0x300, fns_a));
        assert!(table.fast_slot(0x300).is_some());
    }
}
