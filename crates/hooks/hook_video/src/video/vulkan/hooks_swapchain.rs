//! Vulkan swapchain, acquire, queue-submit, and device-destroy hook wrappers.

use peerparty_vk_proto::vk_swapchain::sanitize_old_swapchain_handle;

use super::super::*;
use super::{
    AcquireNextImage, AcquireNextImage2, CreateSwapchain, DestroyDevice, DestroySwapchain,
    DispatchFn, GetSwapchainImages, HOOKS, QueueSubmit, QueueSubmit2, device_for_queue,
    forget_window, note_window, real_for, surface_window,
};

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn create_swapchain(dev: usize, info: *const SwapchainInfo, alloc: usize, out: *mut u64) -> i32 {
        let pfn = real_for(Some(dev), DispatchFn::CreateSwapchain);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.create_swapchain.detour_for(pfn) {
            // SAFETY: Calling the saved `vkCreateSwapchainKHR` export detour trampoline.
            return creating_swapchain(&|d, i, a, o| unsafe { detour.call(d, i, a, o) }, dev, info, alloc, out);
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkCreateSwapchainKHR`.
        let real: CreateSwapchain = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        creating_swapchain(&|d, i, a, o| unsafe { real(d, i, a, o) }, dev, info, alloc, out)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn create_swapchain_export(dev: usize, info: *const SwapchainInfo, alloc: usize, out: *mut u64) -> i32 {
        let Some(detour) = HOOKS.detours.create_swapchain.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        // SAFETY: Calling the saved `vkCreateSwapchainKHR` export detour trampoline.
        creating_swapchain(&|d, i, a, o| unsafe { detour.call(d, i, a, o) }, dev, info, alloc, out)
    }
}

/// The image usages `surface` supports for swap chains of `dev` (None when not known).
pub(super) fn surface_usage(dev: usize, surface: u64) -> Option<u32> {
    let phys = crate::sys::lock(&STATE.world).devices.get(&dev)?.phys;
    type Caps = unsafe extern "system" fn(usize, u64, *mut [u32; 13]) -> i32;
    // SAFETY: `vkGetPhysicalDeviceSurfaceCapabilitiesKHR` matches `Caps`.
    let caps: Caps = unsafe {
        std::mem::transmute(com::proc(
            module(),
            c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
        )?)
    };
    let mut c = [0u32; 13];
    // VkSurfaceCapabilitiesKHR: supportedUsageFlags is its last field.
    // SAFETY: `phys`, `surface`, and stack buffer `c` are valid for the call.
    (unsafe { caps(phys, surface, &mut c) } == 0).then_some(c[12])
}

/// Picks a non-blocking present mode (`MAILBOX` preferred, then `IMMEDIATE`) when the
/// compositor is pacing the copy on Windows, or in Linux pixel mode whenever PeerParty's
/// frame pacer (`pace_active`) is actively capping this copy, eliminating double-VSync stutter.
pub(super) fn preferred_present_mode(dev: usize, surface: u64, given_mode: u32) -> u32 {
    if given_mode != 2
        || !crate::video::capture::wanted()
        || (crate::video::capture::pixels() && !crate::video::capture::pace_active())
    {
        return given_mode;
    }
    let Some(phys) = crate::sys::lock(&STATE.world)
        .devices
        .get(&dev)
        .map(|d| d.phys)
    else {
        return given_mode;
    };
    type GetModes = unsafe extern "system" fn(usize, u64, *mut u32, *mut u32) -> i32;
    let Some(f) = com::proc(module(), c"vkGetPhysicalDeviceSurfacePresentModesKHR") else {
        return given_mode;
    };
    // SAFETY: `vkGetPhysicalDeviceSurfacePresentModesKHR` matches `GetModes`.
    let get_modes: GetModes = unsafe { std::mem::transmute(f) };
    let mut n = 0u32;
    // SAFETY: Querying present mode count with null output array.
    if unsafe { get_modes(phys, surface, &mut n, std::ptr::null_mut()) } != 0 || n == 0 {
        return given_mode;
    }
    let mut modes = [0u32; 8];
    let cap = (n as usize).min(modes.len());
    let mut count = cap as u32;
    // SAFETY: `modes` has capacity `cap >= count`.
    if unsafe { get_modes(phys, surface, &mut count, modes.as_mut_ptr()) } < 0 {
        return given_mode;
    }
    let Some(list) = modes.get(..(count as usize).min(cap)) else {
        return given_mode;
    };
    // MAILBOX (1) never blocks and never tears; IMMEDIATE (0) is the fallback.
    if list.contains(&1) {
        1
    } else if list.contains(&0) {
        0
    } else {
        given_mode
    }
}

/// Makes the swap chain with COLOR_ATTACHMENT (the overlay draws into its images) and,
/// for a copy whose frames the session draws, TRANSFER_SRC, as far as the surface
/// supports them. Tried once when the surface says what it supports, or when the game
/// hands an old swap chain over (a failed try retires it, and a retired one can't be
/// handed over again); else with less if the surface refuses, down to what the game
/// asked.
pub(in crate::video::vulkan) fn creating_swapchain(
    real: &dyn Fn(usize, *const SwapchainInfo, usize, *mut u64) -> i32,
    dev: usize,
    info: *const SwapchainInfo,
    alloc: usize,
    out: *mut u64,
) -> i32 {
    if info.is_null() {
        return real(dev, info, alloc, out);
    }
    // SAFETY: Caller checked `info` is non-null.
    let given = unsafe { *info };
    // Retire any virtual oldSwapchain up front; if we fall back to a real WSI swapchain,
    // clear `old` so the Vulkan driver never receives our synthetic handle.
    let old_was_virtual =
        if given.old != 0 && virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) {
            let mut w = crate::sys::lock(&STATE.world);
            if let Some(old_vsc) = w.virtual_swaps.get_mut(&given.old) {
                old_vsc.retire();
                true
            } else {
                false
            }
        } else {
            false
        };

    if !out.is_null() && virtual_swapchain::should_try() {
        let created = std::panic::catch_unwind(|| {
            let need_luid = {
                let w = crate::sys::lock(&STATE.world);
                virtual_swapchain::VirtualSwapchain::needs_private(&w, dev, &given)
            };
            let mut created_private = need_luid.and_then(|luid| {
                let (d, ctx) = crate::video::capture::private_device(luid)?;
                // SAFETY: `private_device` transfers newly created owned COM pointers.
                unsafe {
                    Some((
                        peerparty_base::com::ComPtr::from_raw(d)?,
                        peerparty_base::com::ComPtr::from_raw(ctx)?,
                    ))
                }
            });
            let res = {
                let mut w = crate::sys::lock(&STATE.world);
                virtual_swapchain::VirtualSwapchain::try_create(
                    &mut w,
                    dev,
                    &given,
                    &mut created_private,
                )
            };
            drop(created_private);
            res
        })
        .ok()
        .flatten();
        if let Some((handle, images, deferred_report)) = created {
            let _ = std::panic::catch_unwind(|| {
                if let Some(report) = deferred_report {
                    report.report("vulkan");
                }
                let hwnd = surface_window(given.surface);
                crate::video::report_viewport(given.width, given.height, hwnd, "vulkan");
                let mut s = Swap::new(
                    dev,
                    &SwapchainInfo {
                        usage: virtual_swapchain::virtual_image_usage(given.usage),
                        ..given
                    },
                );
                s.targets = vec![(0, 0); images.len()];
                s.images = images;
                s.capturable = true;
                crate::sys::lock(&STATE.world).swaps.insert(handle, s);
                note_window(handle, hwnd);
            });
            // SAFETY: Caller checked `out` is non-null.
            unsafe { *out = handle };
            return VK_SUCCESS;
        }
    }

    let fallback_given = SwapchainInfo {
        old: sanitize_old_swapchain_handle(given.old, old_was_virtual),
        ..given
    };
    let mode = std::panic::catch_unwind(|| {
        preferred_present_mode(dev, fallback_given.surface, fallback_given.mode)
    })
    .unwrap_or(fallback_given.mode);
    let wanted = if crate::video::capture::wanted() {
        0x10 | 0x1
    } else {
        0x10
    }; // COLOR_ATTACHMENT, TRANSFER_SRC
    let tries = match std::panic::catch_unwind(|| surface_usage(dev, fallback_given.surface))
        .ok()
        .flatten()
    {
        Some(supported) => vec![fallback_given.usage | wanted & supported],
        // Every surface supports COLOR_ATTACHMENT.
        None if fallback_given.old != 0 => vec![fallback_given.usage | 0x10],
        None if wanted != 0x10 => vec![
            fallback_given.usage | wanted,
            fallback_given.usage | 0x10,
            fallback_given.usage,
        ],
        None => vec![fallback_given.usage | 0x10, fallback_given.usage],
    };
    let mut r = 0;
    for usage in tries {
        let copy = SwapchainInfo {
            usage,
            mode,
            ..fallback_given
        };
        r = real(dev, &copy, alloc, out);
        if r == 0 {
            if !out.is_null() {
                // SAFETY: Caller checked `out` is non-null and `real` succeeded.
                let _ = std::panic::catch_unwind(|| note_swapchain(dev, unsafe { *out }, &copy));
            }
            return 0;
        }
        if fallback_given.old != 0 {
            log!(
                "video: the Vulkan swap chain couldn't be made with usage {usage:#x} ({r}); not tried again, its old one is retired"
            );
            return r;
        }
    }
    r
}

pub(super) fn note_swapchain(dev: usize, swap: u64, info: &SwapchainInfo) {
    let hwnd = surface_window(info.surface);
    crate::video::report_viewport(info.width, info.height, hwnd, "vulkan");
    let s = Swap::new(dev, info);
    if !s.drawable || crate::video::capture::wanted() && !s.capturable {
        log!(
            "video: a Vulkan swap chain made without {} (usage {:#x}): {}",
            if s.drawable {
                "TRANSFER_SRC"
            } else {
                "COLOR_ATTACHMENT"
            },
            info.usage,
            if s.drawable {
                "its frames aren't copied for the session"
            } else {
                "the overlay isn't drawn into it"
            }
        );
    }
    crate::sys::lock(&STATE.world).swaps.insert(swap, s);
    note_window(swap, hwnd);
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn destroy_swapchain(dev: usize, swap: u64, alloc: usize) {
        let was_virtual = std::panic::catch_unwind(|| forget_swapchain(dev, swap)).unwrap_or(false);
        if was_virtual {
            return;
        }
        let pfn = real_for(Some(dev), DispatchFn::DestroySwapchain);
        if pfn == 0 {
            return;
        }
        if let Some(detour) = HOOKS.detours.destroy_swapchain.detour_for(pfn) {
            // SAFETY: Calling the saved `vkDestroySwapchainKHR` export detour trampoline.
            return unsafe { detour.call(dev, swap, alloc) };
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkDestroySwapchainKHR`.
        let real: DestroySwapchain = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        unsafe { real(dev, swap, alloc) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn destroy_swapchain_export(dev: usize, swap: u64, alloc: usize) {
        let was_virtual = std::panic::catch_unwind(|| forget_swapchain(dev, swap)).unwrap_or(false);
        if was_virtual {
            return;
        }
        let Some(detour) = HOOKS.detours.destroy_swapchain.get() else {
            return;
        };
        // SAFETY: Calling the saved `vkDestroySwapchainKHR` export detour trampoline.
        unsafe { detour.call(dev, swap, alloc) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn get_swapchain_images(dev: usize, swap: u64, count: *mut u32, images: *mut u64) -> i32 {
        // SAFETY: Forwarding validated Vulkan FFI arguments to `virtual_swapchain::get_images`.
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::get_images(swap, count, images) }) {
            return r;
        }
        let pfn = real_for(Some(dev), DispatchFn::GetSwapchainImages);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.get_swapchain_images.detour_for(pfn) {
            // SAFETY: Calling the saved `vkGetSwapchainImagesKHR` export detour trampoline.
            return unsafe { detour.call(dev, swap, count, images) };
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkGetSwapchainImagesKHR`.
        let real: GetSwapchainImages = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        unsafe { real(dev, swap, count, images) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_swapchain_images_export(dev: usize, swap: u64, count: *mut u32, images: *mut u64) -> i32 {
        // SAFETY: Forwarding validated Vulkan FFI arguments to `virtual_swapchain::get_images`.
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::get_images(swap, count, images) }) {
            return r;
        }
        let Some(detour) = HOOKS.detours.get_swapchain_images.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        // SAFETY: Calling the saved `vkGetSwapchainImagesKHR` export detour trampoline.
        unsafe { detour.call(dev, swap, count, images) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn acquire_next_image(dev: usize, swap: u64, timeout: u64, semaphore: u64, fence: u64, index: *mut u32) -> i32 {
        // SAFETY: Forwarding original Vulkan arguments to `virtual_swapchain::acquire`.
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, swap, timeout, semaphore, fence, index) }) {
            return r;
        }
        let pfn = real_for(Some(dev), DispatchFn::AcquireNextImage);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.acquire_next_image.detour_for(pfn) {
            // SAFETY: Calling the saved `vkAcquireNextImageKHR` export detour trampoline.
            return unsafe { detour.call(dev, swap, timeout, semaphore, fence, index) };
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkAcquireNextImageKHR`.
        let real: AcquireNextImage = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        unsafe { real(dev, swap, timeout, semaphore, fence, index) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn acquire_next_image_export(dev: usize, swap: u64, timeout: u64, semaphore: u64, fence: u64, index: *mut u32) -> i32 {
        // SAFETY: Forwarding original Vulkan arguments to `virtual_swapchain::acquire`.
        if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, swap, timeout, semaphore, fence, index) }) {
            return r;
        }
        let Some(detour) = HOOKS.detours.acquire_next_image.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        // SAFETY: Calling the saved `vkAcquireNextImageKHR` export detour trampoline.
        unsafe { detour.call(dev, swap, timeout, semaphore, fence, index) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn acquire_next_image2(dev: usize, info: *const AcquireNextImageInfo, index: *mut u32) -> i32 {
        if !info.is_null() {
            // SAFETY: Caller checked `info` is non-null.
            let i = unsafe { *info };
            // SAFETY: Forwarding original Vulkan arguments to `virtual_swapchain::acquire`.
            if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, i.swapchain, i.timeout, i.semaphore, i.fence, index) }) {
                return r;
            }
        }
        let pfn = real_for(Some(dev), DispatchFn::AcquireNextImage2);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        if let Some(detour) = HOOKS.detours.acquire_next_image2.detour_for(pfn) {
            // SAFETY: Calling the saved `vkAcquireNextImage2KHR` export detour trampoline.
            return unsafe { detour.call(dev, info, index) };
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkAcquireNextImage2KHR`.
        let real: AcquireNextImage2 = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        unsafe { real(dev, info, index) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn acquire_next_image2_export(dev: usize, info: *const AcquireNextImageInfo, index: *mut u32) -> i32 {
        if !info.is_null() {
            // SAFETY: Caller checked `info` is non-null.
            let i = unsafe { *info };
            // SAFETY: Forwarding original Vulkan arguments to `virtual_swapchain::acquire`.
            if let Ok(Some(r)) = std::panic::catch_unwind(|| unsafe { virtual_swapchain::acquire(dev, i.swapchain, i.timeout, i.semaphore, i.fence, index) }) {
                return r;
            }
        }
        let Some(detour) = HOOKS.detours.acquire_next_image2.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        // SAFETY: Calling the saved `vkAcquireNextImage2KHR` export detour trampoline.
        unsafe { detour.call(dev, info, index) }
    }
}

#[inline]
fn with_submit_lock(queue: usize, call_real: impl FnOnce() -> i32) -> i32 {
    if virtual_swapchain::HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire)
        && !virtual_swapchain::in_internal_submit()
    {
        return virtual_swapchain::with_queue_submit_lock(queue, call_real);
    }
    call_real()
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn queue_submit(queue: usize, count: u32, submits: *const SubmitInfo, fence: u64) -> i32 {
        let dev = device_for_queue(queue);
        let pfn = real_for(dev, DispatchFn::QueueSubmit);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        with_submit_lock(queue, || {
            if let Some(detour) = HOOKS.detours.queue_submit.detour_for(pfn) {
                // SAFETY: Calling the saved `vkQueueSubmit` export detour trampoline.
                unsafe { detour.call(queue, count, submits, fence) }
            } else {
                // SAFETY: `pfn` was captured from Vulkan for `vkQueueSubmit`.
                let real: QueueSubmit = unsafe { std::mem::transmute(pfn) };
                // SAFETY: Forwarding original Vulkan arguments unchanged.
                unsafe { real(queue, count, submits, fence) }
            }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit_export(queue: usize, count: u32, submits: *const SubmitInfo, fence: u64) -> i32 {
        let Some(detour) = HOOKS.detours.queue_submit.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        // SAFETY: Calling the saved `vkQueueSubmit` export detour trampoline.
        with_submit_lock(queue, || unsafe { detour.call(queue, count, submits, fence) })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn queue_submit2(queue: usize, count: u32, submits: usize, fence: u64) -> i32 {
        let dev = device_for_queue(queue);
        let pfn = real_for(dev, DispatchFn::QueueSubmit2);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        with_submit_lock(queue, || {
            if let Some(detour) = HOOKS.detours.queue_submit2.detour_for(pfn) {
                // SAFETY: Calling the saved `vkQueueSubmit2` export detour trampoline.
                unsafe { detour.call(queue, count, submits, fence) }
            } else {
                // SAFETY: `pfn` was captured from Vulkan for `vkQueueSubmit2`.
                let real: QueueSubmit2 = unsafe { std::mem::transmute(pfn) };
                // SAFETY: Forwarding original Vulkan arguments unchanged.
                unsafe { real(queue, count, submits, fence) }
            }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn queue_submit2_khr(queue: usize, count: u32, submits: usize, fence: u64) -> i32 {
        let dev = device_for_queue(queue);
        let pfn = real_for(dev, DispatchFn::QueueSubmit2Khr);
        if pfn == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        with_submit_lock(queue, || {
            if let Some(detour) = HOOKS.detours.queue_submit2.detour_for(pfn) {
                // SAFETY: Calling the saved `vkQueueSubmit2` export detour trampoline.
                unsafe { detour.call(queue, count, submits, fence) }
            } else {
                // SAFETY: `pfn` was captured from Vulkan for `vkQueueSubmit2KHR`.
                let real: QueueSubmit2 = unsafe { std::mem::transmute(pfn) };
                // SAFETY: Forwarding original Vulkan arguments unchanged.
                unsafe { real(queue, count, submits, fence) }
            }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn queue_submit2_export(queue: usize, count: u32, submits: usize, fence: u64) -> i32 {
        let Some(detour) = HOOKS.detours.queue_submit2.get() else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        // SAFETY: Calling the saved `vkQueueSubmit2` export detour trampoline.
        with_submit_lock(queue, || unsafe { detour.call(queue, count, submits, fence) })
    }
}

/// PeerParty's views and framebuffers of a swap chain's images go before it does, once
/// the overlay's draws into them and the session's copies of them are done. Returns
/// `true` when `swap` was a PeerParty-owned virtual swapchain (so the caller must skip
/// the real driver's `vkDestroySwapchainKHR`).
pub(in crate::video::vulkan) fn forget_swapchain(dev: usize, swap: u64) -> bool {
    forget_window(&[swap]);
    // Acquire the per-device `fence_wait_lock` BEFORE snapshotting fence handles so no
    // concurrent `submit_res != 0` path can destroy a fence while `vkWaitForFences` runs.
    let wait_lock = fence_wait_lock(dev);
    let _wait_guard = wait_lock.as_ref().map(|lock| crate::sys::lock(lock));
    let (was_virtual, vsc, s, wait_fences_fn, cap_fences, cap_busy, pool_fences) = {
        let mut w = crate::sys::lock(&STATE.world);
        let world = &mut *w;
        let vsc = world.virtual_swaps.remove(&swap);
        let was_virtual = vsc.is_some();
        if was_virtual {
            virtual_swapchain::sync_has_virtual_swapchain(world);
        }
        let s = world.swaps.remove(&swap);
        let (wait_fences_fn, cap_fences, cap_busy, pool_fences) =
            if let Some(d) = world.devices.get(&dev) {
                let (cap_fences, cap_busy) = d
                    .capture
                    .as_ref()
                    .map(vkcapture::VkCapture::pending_for_idle)
                    .unwrap_or_default();
                let pool_fences: Vec<u64> = d
                    .pools
                    .values()
                    .flat_map(|p| p.1.iter().map(|r| r.1))
                    .collect();
                (
                    d.funcs.as_ref().map(|fx| fx.wait_fences),
                    cap_fences,
                    cap_busy,
                    pool_fences,
                )
            } else {
                (None, Vec::new(), Vec::new(), Vec::new())
            };
        (
            was_virtual,
            vsc,
            s,
            wait_fences_fn,
            cap_fences,
            cap_busy,
            pool_fences,
        )
    };
    let mut done_cap_fences = Vec::new();
    let mut all_fences_done = true;
    let start = std::time::Instant::now();
    if let Some(wait_fences) = wait_fences_fn {
        for fence in cap_fences {
            let rem_ns = 1_000_000_000u64.saturating_sub(start.elapsed().as_nanos() as u64);
            // SAFETY: `wait_fences` and `fence` were snapshotted from live `dev` before releasing `STATE.world`.
            let r = unsafe { wait_fences(dev, 1, &fence, 1, rem_ns) };
            if r == 0 {
                done_cap_fences.push(fence);
            } else {
                all_fences_done = false;
                break;
            }
        }
        if !pool_fences.is_empty() {
            let rem_ns = 1_000_000_000u64.saturating_sub(start.elapsed().as_nanos() as u64);
            // SAFETY: `wait_fences` is valid for `dev` and `pool_fences` is a valid slice.
            let r = unsafe {
                wait_fences(
                    dev,
                    pool_fences.len() as u32,
                    pool_fences.as_ptr(),
                    1,
                    rem_ns,
                )
            };
            if r != 0 {
                all_fences_done = false;
            }
        }
    }
    while cap_busy.iter().any(|b| b.load(Ordering::Acquire)) {
        if start.elapsed().as_millis() >= 1000 {
            all_fences_done = false;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    if !all_fences_done {
        let wait_idle_fn = {
            let w = crate::sys::lock(&STATE.world);
            w.devices
                .get(&dev)
                .and_then(|d| d.funcs.as_ref().map(|fx| fx.device_wait_idle))
        };
        if let Some(device_wait_idle) = wait_idle_fn {
            log!("vulkan: swapchain teardown fence wait did not finish; calling vkDeviceWaitIdle");
            // SAFETY: `dev` is the live `VkDevice` whose swapchain is being torn down,
            // and `STATE.world` is not held so queue submissions/presents cannot deadlock.
            unsafe { device_wait_idle(dev) };
        }
    }
    let mut w = crate::sys::lock(&STATE.world);
    if let Some(d) = w.devices.get_mut(&dev) {
        if let Some(c) = d.capture.as_mut()
            && !done_cap_fences.is_empty()
        {
            c.mark_idle_completed(&done_cap_fences);
        }
        if let Some(fx) = d.funcs.as_ref() {
            if let Some(s) = s {
                destroy_targets(fx, dev, s.targets);
            }
            if let Some(vsc) = vsc {
                vsc.destroy(fx, dev);
            }
        }
    }
    was_virtual
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::video::vulkan) unsafe extern "system" fn destroy_device(dev: usize, alloc: usize) {
        let pfn = real_for(Some(dev), DispatchFn::DestroyDevice);
        let _ = std::panic::catch_unwind(|| forget_device(dev));
        if pfn == 0 {
            return;
        }
        if let Some(detour) = HOOKS.detours.destroy_device.detour_for(pfn) {
            // SAFETY: Calling the saved `vkDestroyDevice` export detour trampoline.
            return unsafe { detour.call(dev, alloc) };
        }
        // SAFETY: `pfn` was captured from Vulkan for `vkDestroyDevice`.
        let real: DestroyDevice = unsafe { std::mem::transmute(pfn) };
        // SAFETY: Forwarding original Vulkan arguments unchanged.
        unsafe { real(dev, alloc) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn destroy_device_export(dev: usize, alloc: usize) {
        let _ = std::panic::catch_unwind(|| forget_device(dev));
        let Some(detour) = HOOKS.detours.destroy_device.get() else {
            return;
        };
        // SAFETY: Calling the saved `vkDestroyDevice` export detour trampoline.
        unsafe { detour.call(dev, alloc) }
    }
}

/// Everything PeerParty made on a device goes before it does (after it's idle), with
/// what it knew of its queues and swap chains.
pub(in crate::video::vulkan) fn forget_device(dev: usize) {
    let (d, swaps, vswaps, removed_queues) = {
        let mut w = crate::sys::lock(&STATE.world);
        let Some(d) = w.devices.remove(&dev) else {
            return;
        };
        let mut removed_queues = Vec::new();
        w.queues.retain(|&q, info| {
            if info.0 == dev {
                removed_queues.push(q);
                false
            } else {
                true
            }
        });
        let ids: Vec<u64> = w
            .swaps
            .iter()
            .filter(|(_, s)| s.dev == dev)
            .map(|(id, _)| *id)
            .collect();
        let swaps: Vec<Swap> = ids.iter().filter_map(|id| w.swaps.remove(id)).collect();
        let vids: Vec<u64> = w
            .virtual_swaps
            .iter()
            .filter(|(_, v)| v.dev == dev)
            .map(|(id, _)| *id)
            .collect();
        let vswaps: Vec<virtual_swapchain::VirtualSwapchain> = vids
            .iter()
            .filter_map(|id| w.virtual_swaps.remove(id))
            .collect();
        virtual_swapchain::sync_has_virtual_swapchain(&w);
        forget_window(&ids);
        (d, swaps, vswaps, removed_queues)
    };
    let drew = d.gfx.is_some();
    let copied = d.capture.as_ref().is_some_and(|c| c.made_anything()) || !vswaps.is_empty();
    d.destroy(dev, swaps, vswaps);
    HOOKS.queue_devs.retain_values(|d| d != dev);
    virtual_swapchain::forget_queue_submit_locks(&removed_queues);
    HOOKS.dispatch.remove_device(dev);
    if drew || copied {
        log!(
            "video: the game destroyed a Vulkan device; what PeerParty made on it (the overlay's objects, the frames' copies) went first"
        );
    }
}

pub(super) fn now_ms() -> u64 {
    HOOKS
        .present_clock
        .base
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
        + 1
}

pub(super) fn note_present() {
    HOOKS
        .present_clock
        .last_ms
        .store(now_ms(), Ordering::Relaxed);
}

/// Whether a Vulkan swap chain presented in the last second.
pub fn presented_recently() -> bool {
    let t = HOOKS.present_clock.last_ms.load(Ordering::Relaxed);
    t != 0 && now_ms().saturating_sub(t) < 1000
}
