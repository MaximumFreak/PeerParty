//! Vulkan `vkQueuePresentKHR` hook wrappers and batch present orchestration.

use peerparty_vk_proto::swapchain_lifecycle::{
    PresentBatchBackend, PresentBatchItem, PresentVirtualOutcome, drive_present_batch,
};
use peerparty_vk_proto::vk_swapchain::{PresentPNextSlice, extract_present_fence};

use super::super::*;
use super::{DispatchFn, HOOKS, QueuePresent, device_for_queue, note_present, real_for};

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn queue_present(queue: usize, info: *const PresentInfo) -> i32 {
        let dev = device_for_queue(queue);
        let pfn = real_for(dev, DispatchFn::Present);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.present.detour_for(pfn) {
            // SAFETY: Calling the saved `vkQueuePresentKHR` export detour trampoline.
            return presenting(&|q, i| unsafe { detour.call(q, i) }, queue, info);
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkQueuePresentKHR`.
        let real: QueuePresent = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        presenting(&|q, i| unsafe { real(q, i) }, queue, info)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_present_export(queue: usize, info: *const PresentInfo) -> i32 {
        let Some(detour) = HOOKS.detours.present.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        // SAFETY: Calling the saved `vkQueuePresentKHR` export detour trampoline.
        presenting(&|q, i| unsafe { detour.call(q, i) }, queue, info)
    }
}

struct WinPresentBatchBackend<'a> {
    real: &'a dyn Fn(usize, *const PresentInfo) -> i32,
    queue: usize,
    info: &'a PresentInfo,
    real_indices: &'a [usize],
}

impl PresentBatchBackend for WinPresentBatchBackend<'_> {
    fn present_virtual(
        &mut self,
        item: PresentBatchItem,
        wait_count: u32,
        wait_semaphores: *const u64,
        need_signal_sem: bool,
    ) -> PresentVirtualOutcome {
        // SAFETY: `self.info.next` is a Vulkan `pNext` chain head or null.
        let present_fence = unsafe {
            extract_present_fence(self.info.next as *const std::ffi::c_void, item.batch_index)
        };
        if !virtual_swapchain::check_presentable(item.swapchain, item.image_index) {
            let consumed_waits = virtual_swapchain::signal_refused_present_sync(
                self.queue,
                !need_signal_sem,
                wait_count,
                wait_semaphores,
                present_fence,
            );
            return PresentVirtualOutcome {
                result: VK_ERROR_OUT_OF_DATE_KHR,
                consumed_waits,
                next_semaphore: None,
            };
        }
        let slot_u32 = item.image_index as u32;
        let single_info = PresentInfo {
            s_type: self.info.s_type,
            next: 0,
            wait_count,
            waits: wait_semaphores,
            swap_count: 1,
            swaps: &item.swapchain,
            indices: &slot_u32,
            results: std::ptr::null_mut(),
        };
        let drew = std::panic::catch_unwind(|| draw(self.queue, &single_info))
            .ok()
            .flatten();
        if drew.is_some() {
            crate::video::drew("Vulkan");
        }
        let (cur_wait_count, cur_waits) = match drew.as_ref() {
            Some(sem) => (1u32, sem as *const u64),
            None => (wait_count, wait_semaphores),
        };
        let outcome = std::panic::catch_unwind(|| {
            virtual_swapchain::present_slot(
                self.queue,
                item.swapchain,
                item.image_index,
                cur_wait_count,
                cur_waits,
                need_signal_sem,
                present_fence,
            )
        })
        .unwrap_or(PresentVirtualOutcome {
            result: VK_ERROR_OUT_OF_DATE_KHR,
            consumed_waits: false,
            next_semaphore: None,
        });
        if outcome.consumed_waits {
            outcome
        } else if drew.is_some() {
            // Overlay already consumed the wait semaphores and signalled `drew`.
            // If this is the last item, consume `drew` and signal `present_fence`;
            // otherwise signal `present_fence` and carry `drew` forward.
            if !need_signal_sem {
                let _ = virtual_swapchain::signal_refused_present_sync(
                    self.queue,
                    true,
                    cur_wait_count,
                    cur_waits,
                    present_fence,
                );
                PresentVirtualOutcome {
                    result: outcome.result,
                    consumed_waits: true,
                    next_semaphore: None,
                }
            } else {
                let _ = virtual_swapchain::signal_refused_present_sync(
                    self.queue,
                    false,
                    0,
                    std::ptr::null(),
                    present_fence,
                );
                PresentVirtualOutcome {
                    result: outcome.result,
                    consumed_waits: true,
                    next_semaphore: drew,
                }
            }
        } else {
            let consumed_waits = virtual_swapchain::signal_refused_present_sync(
                self.queue,
                !need_signal_sem,
                wait_count,
                wait_semaphores,
                present_fence,
            );
            PresentVirtualOutcome {
                result: outcome.result,
                consumed_waits,
                next_semaphore: None,
            }
        }
    }

    fn present_real(
        &mut self,
        swapchains: &[u64],
        image_indices: &[u32],
        results_out: *mut i32,
        wait_count: u32,
        wait_semaphores: *const u64,
    ) -> i32 {
        // SAFETY: `self.info.next` is a Vulkan `pNext` chain head or null.
        let p_next_slice = unsafe {
            PresentPNextSlice::new(self.info.next as *const std::ffi::c_void, self.real_indices)
        };
        let filtered = PresentInfo {
            s_type: self.info.s_type,
            next: p_next_slice.as_ptr() as usize,
            wait_count,
            waits: wait_semaphores,
            swap_count: swapchains.len() as u32,
            swaps: swapchains.as_ptr(),
            indices: image_indices.as_ptr(),
            results: results_out,
        };
        virtual_swapchain::with_queue_submit_lock(self.queue, || (self.real)(self.queue, &filtered))
    }
}

/// The overlay drawn into the image, then the image copied for the session's window (or,
/// for a virtual swapchain, released directly to `VK_QUEUE_FAMILY_EXTERNAL` with the shared
/// timeline fence signalled and real WSI present skipped).
pub(super) fn presenting(
    real: &dyn Fn(usize, *const PresentInfo) -> i32,
    queue: usize,
    info: *const PresentInfo,
) -> i32 {
    if info.is_null() {
        return real(queue, info);
    }
    note_present();
    crate::video::presented();
    // SAFETY: Caller checked `info` is non-null; Vulkan guarantees a valid `VkPresentInfoKHR`.
    let i = unsafe { &*info };

    if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire)
        && i.swap_count > 0
        && !i.swaps.is_null()
        && !i.indices.is_null()
    {
        let count = i.swap_count as usize;
        if count == 1 {
            // SAFETY: `swaps` is valid for `swap_count == 1` per Vulkan contract.
            let sc = unsafe { *i.swaps };
            // SAFETY: `indices` is valid for `swap_count == 1` per Vulkan contract.
            let img_idx = unsafe { *i.indices } as usize;
            let is_virtual = crate::sys::lock(&STATE.world)
                .virtual_swaps
                .contains_key(&sc);
            if is_virtual {
                let item = PresentBatchItem {
                    batch_index: 0,
                    swapchain: sc,
                    image_index: img_idx,
                };
                let mut backend = WinPresentBatchBackend {
                    real,
                    queue,
                    info: i,
                    real_indices: &[],
                };
                // SAFETY: `i.swaps`, `i.indices`, `i.results`, and `i.waits` come from `VkPresentInfoKHR`.
                let overall_res = unsafe {
                    drive_present_batch(
                        core::slice::from_ref(&item),
                        &[],
                        i.swaps,
                        i.indices,
                        i.results,
                        i.wait_count,
                        i.waits,
                        &mut backend,
                    )
                };
                crate::video::capture::pace();
                return overall_res;
            }
        } else {
            const INLINE_BATCH: usize = 4;
            let mut inline_virtual = [PresentBatchItem {
                batch_index: 0,
                swapchain: 0,
                image_index: 0,
            }; INLINE_BATCH];
            let mut inline_virtual_len = 0usize;
            let mut inline_real = [0usize; INLINE_BATCH];
            let mut inline_real_len = 0usize;
            let mut heap_virtual: Vec<PresentBatchItem> = Vec::new();
            let mut heap_real: Vec<usize> = Vec::new();
            let use_heap = count > INLINE_BATCH;
            {
                let w = crate::sys::lock(&STATE.world);
                for idx in 0..count {
                    // SAFETY: `swaps` is valid for `swap_count` elements per Vulkan contract.
                    let sc = unsafe { *i.swaps.add(idx) };
                    // SAFETY: `indices` is valid for `swap_count` elements per Vulkan contract.
                    let img_idx = unsafe { *i.indices.add(idx) } as usize;
                    if w.virtual_swaps.contains_key(&sc) {
                        if use_heap {
                            if heap_virtual.is_empty() && idx > 0 {
                                heap_real.extend(0..idx);
                            }
                            heap_virtual.push(PresentBatchItem {
                                batch_index: idx,
                                swapchain: sc,
                                image_index: img_idx,
                            });
                        } else {
                            if inline_virtual_len == 0 && idx > 0 {
                                for prev in 0..idx {
                                    if let Some(slot) = inline_real.get_mut(inline_real_len) {
                                        *slot = prev;
                                        inline_real_len += 1;
                                    }
                                }
                            }
                            if let Some(slot) = inline_virtual.get_mut(inline_virtual_len) {
                                *slot = PresentBatchItem {
                                    batch_index: idx,
                                    swapchain: sc,
                                    image_index: img_idx,
                                };
                                inline_virtual_len += 1;
                            }
                        }
                    } else if use_heap {
                        if !heap_virtual.is_empty() {
                            heap_real.push(idx);
                        }
                    } else if inline_virtual_len > 0
                        && let Some(slot) = inline_real.get_mut(inline_real_len)
                    {
                        *slot = idx;
                        inline_real_len += 1;
                    }
                }
            }
            let virtual_slice = if use_heap {
                heap_virtual.as_slice()
            } else {
                inline_virtual.get(..inline_virtual_len).unwrap_or(&[])
            };
            let real_slice = if use_heap {
                heap_real.as_slice()
            } else {
                inline_real.get(..inline_real_len).unwrap_or(&[])
            };
            if !virtual_slice.is_empty() {
                let mut backend = WinPresentBatchBackend {
                    real,
                    queue,
                    info: i,
                    real_indices: real_slice,
                };
                // SAFETY: `i.swaps`, `i.indices`, `i.results`, and `i.waits` come from `VkPresentInfoKHR`.
                let overall_res = unsafe {
                    drive_present_batch(
                        virtual_slice,
                        real_slice,
                        i.swaps,
                        i.indices,
                        i.results,
                        i.wait_count,
                        i.waits,
                        &mut backend,
                    )
                };
                crate::video::capture::pace();
                return overall_res;
            }
        }
    }

    let drew = std::panic::catch_unwind(|| draw(queue, i)).ok().flatten();
    if drew.is_some() {
        crate::video::drew("Vulkan");
    }
    let copied = std::panic::catch_unwind(|| vkcapture::capture(queue, i, drew))
        .ok()
        .flatten();
    let call_real = |p: *const PresentInfo| {
        if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire)
            && !virtual_swapchain::in_internal_submit()
        {
            virtual_swapchain::with_queue_submit_lock(queue, || real(queue, p))
        } else {
            real(queue, p)
        }
    };
    let r = match copied.or(drew) {
        Some(sem) => {
            let changed = PresentInfo {
                s_type: i.s_type,
                next: i.next,
                wait_count: 1,
                waits: &sem,
                swap_count: i.swap_count,
                swaps: i.swaps,
                indices: i.indices,
                results: i.results,
            };
            call_real(&changed)
        }
        None => call_real(info),
    };
    crate::video::capture::pace();
    r
}
