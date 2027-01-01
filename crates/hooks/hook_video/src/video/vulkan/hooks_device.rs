//! Vulkan `vkCreateDevice`, `vkGetDeviceQueue`, and `vkGetDeviceQueue2` hook wrappers.

use super::super::*;
use super::{CreateDevice, DispatchFn, GetQueue, GetQueue2, HOOKS, real_for};

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn create_device(phys: usize, info: *const u8, alloc: usize, out: *mut usize) -> i32 {
        let pfn = real_for(None, DispatchFn::CreateDevice);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.create_device.detour_for(pfn) {
            // SAFETY: Calling the saved `vkCreateDevice` export detour trampoline.
            return creating_device(&|p, i, a, o| unsafe { detour.call(p, i, a, o) }, phys, info, alloc, out);
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkCreateDevice`.
        let real: CreateDevice = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        creating_device(&|p, i, a, o| unsafe { real(p, i, a, o) }, phys, info, alloc, out)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_device_export(phys: usize, info: *const u8, alloc: usize, out: *mut usize) -> i32 {
        let Some(detour) = HOOKS.detours.create_device.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        // SAFETY: Calling the saved `vkCreateDevice` export detour trampoline.
        creating_device(&|p, i, a, o| unsafe { detour.call(p, i, a, o) }, phys, info, alloc, out)
    }
}

/// Extracts the first `flags == 0` queue family with `queueCount > 0` from
/// `VkDeviceCreateInfo::pQueueCreateInfos`, so `vkGetDeviceQueue(dev, fam, 0, ..)` is
/// guaranteed valid even if the game calls `vkAcquireNextImageKHR` before `vkGetDeviceQueue`.
pub(in crate::video::vulkan) fn default_queue_family_from_create_info(
    info: *const u8,
) -> Option<u32> {
    if info.is_null()
        || !crate::sys::win::readable(
            info as usize,
            std::mem::size_of::<vkcapture::DeviceCreateInfo>(),
        )
    {
        return None;
    }
    // SAFETY: Caller checked `info` is non-null and readable for `DeviceCreateInfo`.
    let given = unsafe { *(info as *const vkcapture::DeviceCreateInfo) };
    if given.queues == 0 || given.queue_count == 0 {
        return None;
    }
    let ptr = given.queues as *const peerparty_vk_proto::vk_ffi::raw::QueueInfo;
    let n = (given.queue_count as usize).min(64);
    let bytes = n.checked_mul(std::mem::size_of::<
        peerparty_vk_proto::vk_ffi::raw::QueueInfo,
    >())?;
    if !crate::sys::win::readable(given.queues, bytes) {
        return None;
    }
    for i in 0..n {
        // SAFETY: `given.queues` was just verified readable for `n` `QueueInfo` entries.
        let q = unsafe { *ptr.add(i) };
        if q.flags == 0 && q.count > 0 {
            return Some(q.family);
        }
    }
    None
}

/// Makes the device, with what importing shared textures (and, when supported, signalling
/// the shared content fence via timeline semaphore) takes added for a split-screen copy
/// whose frames the session draws (falling back to memory-import-only or as the game asked).
pub(super) fn creating_device(
    real: &dyn Fn(usize, *const u8, usize, *mut usize) -> i32,
    phys: usize,
    info: *const u8,
    alloc: usize,
    out: *mut usize,
) -> i32 {
    let default_queue_family = default_queue_family_from_create_info(info);
    let mut can_capture = false;
    let mut can_timeline = false;
    let mut r = None;
    if crate::video::capture::wanted() && !info.is_null() {
        // SAFETY: Caller checked `info` is non-null; Vulkan guarantees a valid `VkDeviceCreateInfo`.
        let given = unsafe { *(info as *const vkcapture::DeviceCreateInfo) };
        let plan = vkcapture::extensions_for(phys, &given);
        if plan.can_import {
            let need_timeline_feature =
                plan.can_timeline && !vkcapture::has_timeline_feature_struct(given.next);
            if plan.list.is_some() || need_timeline_feature {
                let mut tl = vkcapture::TimelineSemaphoreFeatures {
                    s_type: 1000207000,
                    next: given.next,
                    timeline_semaphore: 1,
                };
                let (ext_count, exts) = match plan.list.as_ref() {
                    Some(list) => (list.len() as u32, list.as_ptr()),
                    None => (given.ext_count, given.exts),
                };
                let changed = vkcapture::DeviceCreateInfo {
                    next: if need_timeline_feature {
                        &mut tl as *mut _ as usize
                    } else {
                        given.next
                    },
                    ext_count,
                    exts,
                    ..given
                };
                let hr = real(
                    phys,
                    &changed as *const vkcapture::DeviceCreateInfo as *const u8,
                    alloc,
                    out,
                );
                if hr == 0 {
                    can_capture = true;
                    can_timeline = plan.can_timeline;
                    r = Some(hr);
                } else if plan.can_timeline {
                    // Retry with shared-texture import extensions only (without timeline/win32 semaphore).
                    if let Some(mem_list) = plan.mem_only {
                        let changed_mem = vkcapture::DeviceCreateInfo {
                            ext_count: mem_list.len() as u32,
                            exts: mem_list.as_ptr(),
                            ..given
                        };
                        let hr2 = real(
                            phys,
                            &changed_mem as *const vkcapture::DeviceCreateInfo as *const u8,
                            alloc,
                            out,
                        );
                        if hr2 == 0 {
                            can_capture = true;
                            r = Some(hr2);
                        } else {
                            log!(
                                "video: the Vulkan device refused the extensions for shared textures ({hr2}); made as the game asked"
                            );
                        }
                    } else {
                        // Memory-import extensions were already requested by the game.
                        can_capture = true;
                    }
                } else {
                    log!(
                        "video: the Vulkan device refused the extensions for shared textures ({hr}); made as the game asked"
                    );
                }
            } else {
                can_capture = true;
                can_timeline = plan.can_timeline;
            }
        }
    }
    let r = r.unwrap_or_else(|| real(phys, info, alloc, out));
    if r == 0 && !out.is_null() {
        // SAFETY: Caller checked `out` is non-null and `vkCreateDevice` succeeded.
        let d = unsafe { *out };
        // Without importing, its frames can still be read back (pixel mode).
        let capture = crate::video::capture::wanted()
            .then(|| vkcapture::VkCapture::new(vkcapture::luid(phys), can_capture, can_timeline));
        let mut dev_state = Dev::new(phys, capture);
        dev_state.default_queue_family = default_queue_family;
        crate::sys::lock(&STATE.world).devices.insert(d, dev_state);
    }
    r
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn get_queue(dev: usize, family: u32, index: u32, out: *mut usize) {
        let pfn = real_for(Some(dev), DispatchFn::GetQueue);
        if pfn == 0 {
            return;
        }
        if let Some(detour) = HOOKS.detours.get_queue.detour_for(pfn) {
            // SAFETY: Calling the saved `vkGetDeviceQueue` export detour trampoline.
            unsafe { detour.call(dev, family, index, out) };
        } else {
            // SAFETY: `pfn` was captured from Vulkan for `vkGetDeviceQueue`.
            let real: GetQueue = unsafe { std::mem::transmute(pfn) };
            // SAFETY: Forwarding original Vulkan arguments unchanged.
            unsafe { real(dev, family, index, out) };
        }
        note_queue(out, dev, family);
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_queue_export(dev: usize, family: u32, index: u32, out: *mut usize) {
        let Some(detour) = HOOKS.detours.get_queue.get() else {
            return;
        };
        // SAFETY: Calling the saved `vkGetDeviceQueue` export detour trampoline.
        unsafe { detour.call(dev, family, index, out) };
        note_queue(out, dev, family);
    }
}

/// Read-mostly side map caching `VkQueue -> Dev::fence_wait_lock` so `capture` / `read_back`
/// avoid acquiring `STATE.world` twice per `vkQueuePresentKHR`. Leaf lock: always acquired
/// alone (read) or after `STATE.world` (write in `note_queue` / `forget_device`).
static QUEUE_WAIT_LOCKS: LazyLock<peerparty_base::sync::RwLock<HashMap<usize, Arc<Mutex<()>>>>> =
    LazyLock::new(|| peerparty_base::sync::RwLock::new(HashMap::new()));

pub(in crate::video::vulkan) fn queue_wait_lock(queue: usize) -> Option<Arc<Mutex<()>>> {
    QUEUE_WAIT_LOCKS.read().get(&queue).cloned()
}

pub(in crate::video::vulkan) fn register_queue_wait_lock(queue: usize, lock: Arc<Mutex<()>>) {
    QUEUE_WAIT_LOCKS.write().insert(queue, lock);
}

pub(in crate::video::vulkan) fn remove_queue_wait_locks(queues: &[usize]) {
    if !queues.is_empty() {
        let mut wait_locks = QUEUE_WAIT_LOCKS.write();
        for &q in queues {
            wait_locks.remove(&q);
        }
    }
}

pub(in crate::video::vulkan) fn note_queue(out: *mut usize, dev: usize, family: u32) {
    if !out.is_null() {
        // SAFETY: Caller checked `out` is non-null.
        let q = unsafe { *out };
        if q != 0 {
            {
                let mut w = crate::sys::lock(&STATE.world);
                w.queues.insert(q, (dev, family));
                if let Some(lock) = w.devices.get(&dev).map(|d| Arc::clone(&d.fence_wait_lock)) {
                    register_queue_wait_lock(q, lock);
                }
            }
            HOOKS.queue_devs.insert(q, dev);
            virtual_swapchain::ensure_queue_submit_lock(q);
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn get_queue2(dev: usize, info: *const QueueInfo2, out: *mut usize) {
        let pfn = real_for(Some(dev), DispatchFn::GetQueue2);
        if pfn == 0 {
            return;
        }
        if let Some(detour) = HOOKS.detours.get_queue2.detour_for(pfn) {
            // SAFETY: Calling the saved `vkGetDeviceQueue2` export detour trampoline.
            unsafe { detour.call(dev, info, out) };
        } else {
            // SAFETY: `pfn` was captured from Vulkan for `vkGetDeviceQueue2`.
            let real: GetQueue2 = unsafe { std::mem::transmute(pfn) };
            // SAFETY: Forwarding original Vulkan arguments unchanged.
            unsafe { real(dev, info, out) };
        }
        if !info.is_null() {
            // SAFETY: Caller checked `info` is non-null.
            note_queue(out, dev, unsafe { (*info).family });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_queue2_export(dev: usize, info: *const QueueInfo2, out: *mut usize) {
        let Some(detour) = HOOKS.detours.get_queue2.get() else {
            return;
        };
        // SAFETY: Calling the saved `vkGetDeviceQueue2` export detour trampoline.
        unsafe { detour.call(dev, info, out) };
        if !info.is_null() {
            // SAFETY: Caller checked `info` is non-null.
            note_queue(out, dev, unsafe { (*info).family });
        }
    }
}
