//! Vulkan swapchain, queue submission, and presentation hooks.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant};

use peerparty_vk_proto::dmabuf::{vk_color_space_to_dxgi, vk_format_to_dxgi};
use peerparty_vk_proto::swapchain_lifecycle::{
    AcquireAttempt, AcquireDriver, PresentBatchBackend, PresentBatchItem, PresentVirtualOutcome,
    capped_poll_timeout_ms, drive_acquire, drive_present_batch, next_swapchain_generation,
};
use peerparty_vk_proto::vk_dispatch::FastQueueSlot;
use peerparty_vk_proto::vk_swapchain::{
    PresentPNextSlice, PresentWaitStages, calibrated_timestamp_swapchain, empty_signal_submit_info,
    extract_present_fence, next_virtual_swapchain_handle, sanitize_old_swapchain_handle,
};

use crate::capture::{
    CaptureFuncs, LocalModifierSupport, PresentAction, SwapchainCapture, SwapchainMeta,
};
use crate::ffi::ffi_fn;
use crate::ipc::DmabufClient;
use crate::pace::PaceRing;

use crate::virtual_swapchain::{
    DrainOutcome, VirtualSwapchain, destroy_retired_cmd_pools, is_virtual_swapchain_eligible,
    record_and_submit_present,
};
use crate::vk;

use super::{
    DeviceInner, DeviceState, QueueLock, RealSwapchainEntry, SwapchainEntry, devices, dispatch_key,
    fast_queue_slot, record_surface_force_linear,
};

pub(super) fn refresh_has_virtual_swapchain(state: &DeviceState, inner: &DeviceInner) {
    let any_virtual = inner
        .swapchains
        .values()
        .any(|e| matches!(e, SwapchainEntry::Virtual(_)));
    state.set_has_virtual_swapchain(any_virtual);
}

/// Drains the shared device-level `DmabufClient` and dispatches `Release` and
/// `SurfaceReject` messages to every matching swapchain (virtual and real) so replies
/// for one swapchain are never silently dropped while another drains the socket.
/// Returns `false` if the client is absent or disconnected.
pub(super) fn drain_all_device_messages(inner: &mut DeviceInner) -> bool {
    let DeviceInner {
        swapchains,
        surface_force_linear,
        client,
        ..
    } = inner;
    let Some(client_ref) = client.as_mut() else {
        return false;
    };
    let mut releases = Vec::new();
    let mut rejects = Vec::new();
    if client_ref
        .try_recv_messages(|rel| releases.push(rel), |rej| rejects.push(rej))
        .is_err()
        || client_ref.is_dead()
    {
        *client = None;
        return false;
    }
    for rel in releases {
        for entry in swapchains.values_mut() {
            match entry {
                SwapchainEntry::Virtual(vsc) if vsc.generation() == rel.generation => {
                    vsc.on_release(rel.slot);
                }
                SwapchainEntry::Real(real) => {
                    if let Some(cap) = real.capture.as_mut()
                        && cap.generation() == rel.generation
                    {
                        cap.on_release(rel.slot);
                    }
                }
                _ => {}
            }
        }
    }
    for rej in rejects {
        for entry in swapchains.values_mut() {
            match entry {
                SwapchainEntry::Virtual(vsc) if vsc.generation() == rej.generation => {
                    vsc.on_surface_reject(rej.force_linear);
                    if rej.force_linear {
                        record_surface_force_linear(surface_force_linear, vsc.surface());
                    }
                }
                SwapchainEntry::Real(real) => {
                    if let Some(cap) = real.capture.as_mut()
                        && cap.generation() == rej.generation
                    {
                        cap.on_surface_reject(rej.force_linear);
                    }
                }
                _ => {}
            }
        }
    }
    true
}

/// Drains the shared device-level `DmabufClient` and evaluates `target_sc`'s virtual
/// swapchain status.
pub(super) fn drain_device_messages(
    inner: &mut DeviceInner,
    local_mods: Option<&LocalModifierSupport>,
    target_sc: vk::VkSwapchainKHR,
) -> DrainOutcome {
    if !drain_all_device_messages(inner) {
        return DrainOutcome::SocketDead;
    }
    let host_caps = inner.client.as_ref().and_then(DmabufClient::host_caps);
    let Some(SwapchainEntry::Virtual(vsc)) = inner.swapchains.get_mut(&target_sc) else {
        return DrainOutcome::OutOfDate {
            force_linear: false,
        };
    };
    vsc.evaluate_status(local_mods, host_caps)
}

/// Strips a virtual `old_swapchain` handle before forwarding to the ICD's
/// `vkCreateSwapchainKHR` so synthetic handles are never passed downstream.
pub(super) fn sanitize_old_swapchain(
    mut orig: vk::VkSwapchainCreateInfoKHR,
    old_is_virtual: bool,
) -> vk::VkSwapchainCreateInfoKHR {
    orig.old_swapchain = sanitize_old_swapchain_handle(orig.old_swapchain, old_is_virtual);
    orig
}

pub(super) fn prepare_connected_client(
    mut connected: Option<DmabufClient>,
    wait_for_caps: bool,
    wait_timeout: Duration,
) -> Option<DmabufClient> {
    if wait_for_caps && let Some(client) = connected.as_mut() {
        client.wait_for_host_caps(wait_timeout);
    }
    connected.filter(|client| !client.is_dead())
}

/// Connects the shared device-level `DmabufClient` outside `state.inner` when it has
/// not been attempted yet, then returns the locked `DeviceInner` without an extra
/// unlock/relock round-trip.
fn lock_inner_for_virtual_create(
    state: &DeviceState,
    client_attempted: bool,
    wait_for_caps: bool,
) -> MutexGuard<'_, DeviceInner> {
    if !client_attempted {
        let connect_guard = state.client_connect_lock.lock();
        if !state.inner.lock().client_attempted {
            let connected = prepare_connected_client(
                DmabufClient::connect(),
                wait_for_caps,
                Duration::from_millis(500),
            );
            let mut inner = state.inner.lock();
            if !inner.client_attempted {
                inner.client_attempted = true;
                inner.client = connected;
            }
            drop(connect_guard);
            return inner;
        }
    }
    state.inner.lock()
}

#[inline]
fn call_fast_slot<R>(slot: &FastQueueSlot, f: impl FnOnce() -> R) -> R {
    if slot.is_active() {
        let _guard = slot.lock();
        f()
    } else {
        f()
    }
}

#[inline]
fn with_optional_queue_lock<R>(
    state: &DeviceState,
    queue: vk::VkQueue,
    f: impl FnOnce() -> R,
) -> R {
    if state.has_virtual_swapchain.load(Ordering::Acquire) {
        let qlock = state.queue_lock(queue);
        let _guard = qlock.lock();
        f()
    } else {
        f()
    }
}

#[inline]
fn pace_if_present(state: &DeviceState, pace_ring: Option<Arc<PaceRing>>) {
    if let Some(ring) = pace_ring {
        state.pacer.lock().pace(&ring);
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn create_swapchain_khr(
        device: vk::VkDevice,
        p_create_info: *const vk::VkSwapchainCreateInfoKHR,
        p_allocator: *const c_void,
        p_swapchain: *mut vk::VkSwapchainKHR,
    ) -> vk::VkResult {
        unsafe {
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            let Some(next_create) = state.create_swapchain else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if p_create_info.is_null() || p_swapchain.is_null() || !state.capture_enabled {
                return next_create(device, p_create_info, p_allocator, p_swapchain);
            }

            let orig = *p_create_info;
            let (old_is_virtual, inherited_force_linear, client_attempted) = {
                let inner = state.inner.lock();
                let (is_v, old_fl) = match inner.swapchains.get(&orig.old_swapchain) {
                    Some(SwapchainEntry::Virtual(v)) => (true, v.force_linear()),
                    _ => (false, false),
                };
                let surf_fl = inner
                    .surface_force_linear
                    .get(&orig.surface)
                    .copied()
                    .unwrap_or(false);
                (is_v, old_fl || surf_fl, inner.client_attempted)
            };

            // Try zero-copy virtual DMA-BUF swapchain first; seamlessly fall back to real WSI
            // swapchain + vkCmdCopyImage if unavailable or rejected by the driver.
            if state.virtual_swapchain_enabled
                && state.has_external_fence_fd
                && is_virtual_swapchain_eligible(&orig)
                && let Some(funcs) = state.capture_funcs.as_ref()
            {
                let can_drm_mod = state.has_drm_modifier
                    && funcs.get_image_drm_format_modifier_properties.is_some();
                let mut inner = lock_inner_for_virtual_create(
                    &state,
                    client_attempted,
                    can_drm_mod && !inherited_force_linear,
                );
                let mut socket_dead = false;
                let created = {
                    let DeviceInner { client, next_generation, .. } = &mut *inner;
                    if let Some(client) = client.as_mut() {
                        if client.is_dead() {
                            socket_dead = true;
                            None
                        } else {
                            let generation = next_swapchain_generation(next_generation);
                            let vsc = VirtualSwapchain::new(
                                device,
                                funcs,
                                &state.mem_props,
                                &orig,
                                generation,
                                state.has_drm_modifier,
                                state.has_external_fence_fd,
                                state.local_mods.as_ref(),
                                inherited_force_linear,
                                client,
                            );
                            socket_dead = client.is_dead();
                            vsc
                        }
                    } else {
                        None
                    }
                };
                if socket_dead {
                    inner.client = None;
                }
                if let Some(vsc) = created {
                    if old_is_virtual
                        && let Some(SwapchainEntry::Virtual(old_vsc)) =
                            inner.swapchains.get_mut(&orig.old_swapchain)
                    {
                        old_vsc.retire();
                    }
                    let handle = next_virtual_swapchain_handle(&mut inner.next_virtual_handle);
                    if inner.swapchains.insert(handle, SwapchainEntry::Virtual(vsc)).is_none() {
                        crate::inc_vk_capture_swapchains();
                    }
                    state.set_has_virtual_swapchain(true);
                    *p_swapchain = handle;
                    return vk::VK_SUCCESS;
                }
            }

            let sanitized = sanitize_old_swapchain(orig, old_is_virtual);
            let base_ptr = if old_is_virtual { &sanitized as *const _ } else { p_create_info };

            let format_ok = vk_format_to_dxgi(sanitized.image_format).is_some();
            let mut added_transfer_src = false;
            let res = if format_ok
                && (sanitized.image_usage & vk::VK_IMAGE_USAGE_TRANSFER_SRC_BIT) == 0
            {
                let mut modified = sanitized;
                modified.image_usage |= vk::VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
                added_transfer_src = true;
                let r = next_create(device, &modified, p_allocator, p_swapchain);
                if r != vk::VK_SUCCESS {
                    added_transfer_src = false;
                    next_create(device, base_ptr, p_allocator, p_swapchain)
                } else {
                    r
                }
            } else {
                next_create(device, base_ptr, p_allocator, p_swapchain)
            };

            let can_copy = format_ok
                && ((sanitized.image_usage & vk::VK_IMAGE_USAGE_TRANSFER_SRC_BIT) != 0
                    || added_transfer_src);
            let mut images = Vec::new();
            if res == vk::VK_SUCCESS
                && can_copy
                && *p_swapchain != 0
                && let Some(get_imgs) = state.get_swapchain_images
            {
                let swapchain = *p_swapchain;
                let mut count = 0u32;
                if get_imgs(device, swapchain, &mut count, ptr::null_mut()) == vk::VK_SUCCESS
                    && count > 0
                {
                    images.resize(count as usize, 0);
                    if get_imgs(device, swapchain, &mut count, images.as_mut_ptr())
                        != vk::VK_SUCCESS
                    {
                        images.clear();
                    } else {
                        images.truncate(count as usize);
                    }
                }
            }
            if res == vk::VK_SUCCESS && (old_is_virtual || !images.is_empty()) {
                let mut inner = state.inner.lock();
                if old_is_virtual
                    && let Some(SwapchainEntry::Virtual(old_vsc)) =
                        inner.swapchains.get_mut(&orig.old_swapchain)
                {
                    old_vsc.retire();
                }
                if !images.is_empty() {
                    let meta = SwapchainMeta {
                        width: sanitized.image_extent.width,
                        height: sanitized.image_extent.height,
                        vk_format: sanitized.image_format,
                        color_space: vk_color_space_to_dxgi(sanitized.image_color_space),
                        images,
                    };
                    if inner
                        .swapchains
                        .insert(
                            *p_swapchain,
                            SwapchainEntry::Real(RealSwapchainEntry {
                                meta,
                                capture: None,
                                capture_failed: false,
                                force_linear: inherited_force_linear,
                            }),
                        )
                        .is_none()
                    {
                        crate::inc_vk_capture_swapchains();
                    }
                }
            }
            res
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn destroy_swapchain_khr(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_allocator: *const c_void,
    ) {
        unsafe {
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return;
            };
            let removed = {
                let mut inner = state.inner.lock();
                let entry = inner.swapchains.remove(&swapchain);
                refresh_has_virtual_swapchain(&state, &inner);
                entry
            };
            if removed.is_some() {
                crate::dec_vk_capture_swapchains(1);
            }
            match removed {
                Some(SwapchainEntry::Virtual(mut vsc)) => {
                    if let Some(funcs) = state.capture_funcs.as_ref() {
                        state.with_all_queues_locked(|| vsc.destroy(device, funcs));
                    }
                }
                Some(SwapchainEntry::Real(mut real)) => {
                    if let Some(mut cap) = real.capture.take()
                        && let Some(funcs) = state.capture_funcs.as_ref()
                    {
                        state.with_all_queues_locked(|| cap.destroy(device, funcs));
                    }
                    if let Some(destroy) = state.destroy_swapchain {
                        destroy(device, swapchain, p_allocator);
                    }
                }
                None => {
                    if let Some(destroy) = state.destroy_swapchain {
                        destroy(device, swapchain, p_allocator);
                    }
                }
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn get_swapchain_images_khr(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_swapchain_image_count: *mut u32,
        p_swapchain_images: *mut vk::VkImage,
    ) -> vk::VkResult {
        unsafe {
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if state.has_virtual_swapchain.load(Ordering::Acquire) {
                let inner = state.inner.lock();
                if let Some(SwapchainEntry::Virtual(vsc)) = inner.swapchains.get(&swapchain) {
                    return vsc.get_swapchain_images(p_swapchain_image_count, p_swapchain_images);
                }
            }
            let Some(next_get) = state.get_swapchain_images else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            next_get(device, swapchain, p_swapchain_image_count, p_swapchain_images)
        }
    }
}

pub(super) unsafe fn signal_acquire_sync(
    state: &DeviceState,
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    signal_queue: Option<vk::VkQueue>,
    semaphore: vk::VkSemaphore,
    fence: vk::VkFence,
) -> vk::VkResult {
    if semaphore == 0 && fence == 0 {
        return vk::VK_SUCCESS;
    }
    let queue = match signal_queue {
        Some(q) if !q.is_null() => q,
        _ => {
            let mut q: vk::VkQueue = ptr::null_mut();
            if let Some(get_q) = state.get_device_queue {
                unsafe { get_q(device, 0, 0, &mut q) };
            }
            if q.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            q
        }
    };
    let submit_info = empty_signal_submit_info(&semaphore);
    let qlock = state.queue_lock(queue);
    let _qguard = qlock.lock();
    if semaphore != 0 {
        unsafe { (funcs.queue_submit)(queue, 1, &submit_info, fence) }
    } else {
        unsafe { (funcs.queue_submit)(queue, 0, ptr::null(), fence) }
    }
}

struct LinuxAcquireDriver<'a> {
    state: &'a DeviceState,
    device: vk::VkDevice,
    funcs: &'a CaptureFuncs,
    swapchain: vk::VkSwapchainKHR,
    /// Set once `swapchain` is confirmed to be a virtual swapchain under `state.inner`,
    /// avoiding a separate pre-check mutex acquisition on every acquire call.
    saw_virtual: bool,
}

impl AcquireDriver for LinuxAcquireDriver<'_> {
    type SignalCtx = Option<vk::VkQueue>;
    type WaitCtx = ([libc::pollfd; 8], usize);

    fn try_acquire_step(
        &mut self,
        _start: Instant,
        _timeout_ns: u64,
    ) -> AcquireAttempt<Self::SignalCtx, Self::WaitCtx> {
        let mut inner = self.state.inner.lock();
        if !matches!(
            inner.swapchains.get(&self.swapchain),
            Some(SwapchainEntry::Virtual(_))
        ) {
            return AcquireAttempt::OutOfDate;
        }
        self.saw_virtual = true;
        match drain_device_messages(&mut inner, self.state.local_mods.as_ref(), self.swapchain) {
            DrainOutcome::Ok => {}
            DrainOutcome::OutOfDate { force_linear } => {
                if force_linear
                    && let Some(SwapchainEntry::Virtual(vsc)) =
                        inner.swapchains.get(&self.swapchain)
                {
                    let surf = vsc.surface();
                    record_surface_force_linear(&mut inner.surface_force_linear, surf);
                }
                return AcquireAttempt::OutOfDate;
            }
            DrainOutcome::SocketDead => return AcquireAttempt::OutOfDate,
        }
        let DeviceInner {
            swapchains,
            client,
            default_queue,
            ..
        } = &mut *inner;
        let Some(SwapchainEntry::Virtual(vsc)) = swapchains.get_mut(&self.swapchain) else {
            return AcquireAttempt::OutOfDate;
        };
        if let Some(slot_idx) = vsc.try_acquire_slot(self.device, self.funcs) {
            let status = vsc.status().vk_result();
            let signal_queue = vsc
                .present_queue()
                .or_else(|| default_queue.map(|(q, _)| q));
            AcquireAttempt::Acquired {
                slot_idx,
                status,
                signal_ctx: signal_queue,
            }
        } else {
            let mut poll_fds = [libc::pollfd {
                fd: -1,
                events: 0,
                revents: 0,
            }; 8];
            let mut poll_fd_len = 0usize;
            if let Some(client_ref) = client.as_ref()
                && poll_fd_len < poll_fds.len()
            {
                poll_fds[poll_fd_len] = libc::pollfd {
                    fd: client_ref.raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                poll_fd_len += 1;
            }
            for fd in vsc.collect_wait_fds() {
                if poll_fd_len >= poll_fds.len() {
                    break;
                }
                poll_fds[poll_fd_len] = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                poll_fd_len += 1;
            }
            AcquireAttempt::Wait((poll_fds, poll_fd_len))
        }
    }

    fn wait_for_slot(&mut self, wait_ctx: Self::WaitCtx, deadline: Option<Instant>) -> bool {
        let (mut poll_fds, poll_fd_len) = wait_ctx;
        let Some(wait_ms) = capped_poll_timeout_ms(deadline, Instant::now(), 5) else {
            return false;
        };
        if poll_fd_len > 0 {
            unsafe {
                libc::poll(poll_fds.as_mut_ptr(), poll_fd_len as libc::nfds_t, wait_ms);
            }
        }
        true
    }

    fn signal_acquire_sync(
        &mut self,
        signal_queue: Self::SignalCtx,
        semaphore: u64,
        fence: u64,
    ) -> vk::VkResult {
        unsafe {
            signal_acquire_sync(
                self.state,
                self.device,
                self.funcs,
                signal_queue,
                semaphore,
                fence,
            )
        }
    }

    fn cancel_acquired(&mut self, slot_idx: usize) {
        let mut inner = self.state.inner.lock();
        if let Some(SwapchainEntry::Virtual(vsc)) = inner.swapchains.get_mut(&self.swapchain) {
            vsc.cancel_acquired(slot_idx);
        }
    }
}

pub(super) unsafe fn acquire_virtual_swapchain(
    state: &DeviceState,
    device: vk::VkDevice,
    swapchain: vk::VkSwapchainKHR,
    timeout: u64,
    semaphore: vk::VkSemaphore,
    fence: vk::VkFence,
    p_image_index: *mut u32,
) -> Option<vk::VkResult> {
    if !state.has_virtual_swapchain.load(Ordering::Acquire) {
        return None;
    }
    if p_image_index.is_null() {
        let is_virtual = matches!(
            state.inner.lock().swapchains.get(&swapchain),
            Some(SwapchainEntry::Virtual(_))
        );
        return is_virtual.then_some(vk::VK_ERROR_INITIALIZATION_FAILED);
    }
    let Some(funcs) = state.capture_funcs.as_ref() else {
        let is_virtual = matches!(
            state.inner.lock().swapchains.get(&swapchain),
            Some(SwapchainEntry::Virtual(_))
        );
        return is_virtual.then_some(vk::VK_ERROR_OUT_OF_DATE_KHR);
    };
    let mut driver = LinuxAcquireDriver {
        state,
        device,
        funcs,
        swapchain,
        saw_virtual: false,
    };
    let res = unsafe { drive_acquire(&mut driver, timeout, semaphore, fence, p_image_index) };
    driver.saw_virtual.then_some(res)
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn acquire_next_image_khr(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        timeout: u64,
        semaphore: vk::VkSemaphore,
        fence: vk::VkFence,
        p_image_index: *mut u32,
    ) -> vk::VkResult {
        unsafe {
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if let Some(res) = acquire_virtual_swapchain(
                &state,
                device,
                swapchain,
                timeout,
                semaphore,
                fence,
                p_image_index,
            ) {
                return res;
            }
            let Some(next_acquire) = state.acquire_next_image else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            next_acquire(device, swapchain, timeout, semaphore, fence, p_image_index)
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn acquire_next_image2_khr(
        device: vk::VkDevice,
        p_acquire_info: *const vk::VkAcquireNextImageInfoKHR,
        p_image_index: *mut u32,
    ) -> vk::VkResult {
        unsafe {
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if !p_acquire_info.is_null() {
                let info = *p_acquire_info;
                if let Some(res) = acquire_virtual_swapchain(
                    &state,
                    device,
                    info.swapchain,
                    info.timeout,
                    info.semaphore,
                    info.fence,
                    p_image_index,
                ) {
                    return res;
                }
            }
            let Some(next_acquire2) = state.acquire_next_image2 else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            next_acquire2(device, p_acquire_info, p_image_index)
        }
    }
}

#[cold]
unsafe fn queue_submit_slow(
    queue: vk::VkQueue,
    submit_count: u32,
    p_submits: *const vk::VkSubmitInfo,
    fence: vk::VkFence,
) -> vk::VkResult {
    unsafe {
        let Some(state) = devices().read().get(&dispatch_key(queue)).cloned() else {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        };
        let Some(next_submit) = state.queue_submit else {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        };
        with_optional_queue_lock(&state, queue, || {
            next_submit(queue, submit_count, p_submits, fence)
        })
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn queue_submit(
        queue: vk::VkQueue,
        submit_count: u32,
        p_submits: *const vk::VkSubmitInfo,
        fence: vk::VkFence,
    ) -> vk::VkResult {
        unsafe {
            if let Some(slot) = fast_queue_slot(queue as usize) {
                let raw = slot.fn_submit_ptr();
                if !raw.is_null() {
                    let next_submit =
                        std::mem::transmute::<*const (), vk::PfnVkQueueSubmit>(raw);
                    return call_fast_slot(slot, || {
                        next_submit(queue, submit_count, p_submits, fence)
                    });
                }
            }
            queue_submit_slow(queue, submit_count, p_submits, fence)
        }
    }
}

#[cold]
unsafe fn queue_submit2_slow(
    queue: vk::VkQueue,
    submit_count: u32,
    p_submits: *const c_void,
    fence: vk::VkFence,
) -> vk::VkResult {
    unsafe {
        let Some(state) = devices().read().get(&dispatch_key(queue)).cloned() else {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        };
        let Some(next_submit2) = state.queue_submit2 else {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        };
        with_optional_queue_lock(&state, queue, || {
            next_submit2(queue, submit_count, p_submits, fence)
        })
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn queue_submit2(
        queue: vk::VkQueue,
        submit_count: u32,
        p_submits: *const c_void,
        fence: vk::VkFence,
    ) -> vk::VkResult {
        unsafe {
            if let Some(slot) = fast_queue_slot(queue as usize) {
                let raw = slot.fn_submit2_ptr();
                if !raw.is_null() {
                    let next_submit2 =
                        std::mem::transmute::<*const (), vk::PfnVkQueueSubmit2>(raw);
                    return call_fast_slot(slot, || {
                        next_submit2(queue, submit_count, p_submits, fence)
                    });
                }
            }
            queue_submit2_slow(queue, submit_count, p_submits, fence)
        }
    }
}

#[cold]
unsafe fn queue_submit2_khr_slow(
    queue: vk::VkQueue,
    submit_count: u32,
    p_submits: *const c_void,
    fence: vk::VkFence,
) -> vk::VkResult {
    unsafe {
        let Some(state) = devices().read().get(&dispatch_key(queue)).cloned() else {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        };
        let Some(next_submit2) = state.queue_submit2_khr else {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        };
        with_optional_queue_lock(&state, queue, || {
            next_submit2(queue, submit_count, p_submits, fence)
        })
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn queue_submit2_khr(
        queue: vk::VkQueue,
        submit_count: u32,
        p_submits: *const c_void,
        fence: vk::VkFence,
    ) -> vk::VkResult {
        unsafe {
            if let Some(slot) = fast_queue_slot(queue as usize) {
                let raw = slot.fn_submit2_khr_ptr();
                if !raw.is_null() {
                    let next_submit2 =
                        std::mem::transmute::<*const (), vk::PfnVkQueueSubmit2>(raw);
                    return call_fast_slot(slot, || {
                        next_submit2(queue, submit_count, p_submits, fence)
                    });
                }
            }
            queue_submit2_khr_slow(queue, submit_count, p_submits, fence)
        }
    }
}

struct RealCaptureResult {
    done_semaphore: Option<vk::VkSemaphore>,
    dead_captures: Vec<SwapchainCapture>,
    retired_pools: Vec<vk::VkCommandPool>,
    pace_ring: Option<Arc<PaceRing>>,
}

impl RealCaptureResult {
    const fn empty() -> Self {
        Self {
            done_semaphore: None,
            dead_captures: Vec::new(),
            retired_pools: Vec::new(),
            pace_ring: None,
        }
    }
}

unsafe fn finish_virtual_present(
    state: &DeviceState,
    sc: vk::VkSwapchainKHR,
    img_idx: usize,
    submit_res: Option<(libc::c_int, bool)>,
) -> (vk::VkResult, Option<Arc<PaceRing>>) {
    let mut item_res = if submit_res.is_some() {
        vk::VK_SUCCESS
    } else {
        vk::VK_ERROR_OUT_OF_DATE_KHR
    };
    let mut inner = state.inner.lock();
    let mut had_client = false;
    {
        let DeviceInner {
            swapchains, client, ..
        } = &mut *inner;
        if let Some(SwapchainEntry::Virtual(vsc)) = swapchains.get_mut(&sc) {
            if let Some(client_ref) = client.as_mut() {
                had_client = true;
                vsc.finish_present(img_idx, submit_res, client_ref);
            } else {
                vsc.cancel_acquired(img_idx);
                if let Some((fd, _)) = submit_res
                    && fd >= 0
                {
                    unsafe { libc::close(fd) };
                }
                item_res = vk::VK_ERROR_OUT_OF_DATE_KHR;
            }
        } else if let Some((fd, _)) = submit_res
            && fd >= 0
        {
            unsafe { libc::close(fd) };
        }
    }
    if had_client {
        match drain_device_messages(&mut inner, state.local_mods.as_ref(), sc) {
            DrainOutcome::Ok => {
                if let Some(SwapchainEntry::Virtual(vsc)) = inner.swapchains.get(&sc) {
                    item_res = vsc.status().present_result(item_res >= 0);
                }
            }
            DrainOutcome::OutOfDate { .. } | DrainOutcome::SocketDead => {
                item_res = vk::VK_ERROR_OUT_OF_DATE_KHR;
            }
        }
    }
    let pace_ring = inner.client.as_ref().and_then(DmabufClient::pace_ring);
    (item_res, pace_ring)
}

unsafe fn capture_real_swapchain_locked(
    state: &DeviceState,
    inner: &mut DeviceInner,
    funcs: &CaptureFuncs,
    queue_ctx: (vk::VkQueue, u32, Option<&QueueLock<'_>>),
    target: (vk::VkSwapchainKHR, usize),
    present_info: &vk::VkPresentInfoKHR,
) -> RealCaptureResult {
    let (queue, queue_family, submit_qlock) = queue_ctx;
    let (sc, img_idx) = target;
    let mut result = RealCaptureResult::empty();
    if !inner.client_attempted {
        inner.client_attempted = true;
        inner.client = DmabufClient::connect();
    }
    let mut socket_dead = false;
    if inner.client.is_some() && !drain_all_device_messages(inner) {
        socket_dead = true;
    }
    if !socket_dead {
        let DeviceInner {
            swapchains,
            client,
            next_generation,
            ..
        } = &mut *inner;
        if let (Some(client), Some(SwapchainEntry::Real(entry))) =
            (client.as_mut(), swapchains.get_mut(&sc))
        {
            if entry.capture.is_none() && !entry.capture_failed {
                let generation = next_swapchain_generation(next_generation);
                match unsafe {
                    SwapchainCapture::new(
                        state.device(),
                        funcs,
                        &state.mem_props,
                        &entry.meta,
                        queue_family,
                        generation,
                        state.has_drm_modifier,
                        state.has_external_fence_fd,
                        state.local_mods.as_ref(),
                        entry.force_linear,
                        client,
                    )
                } {
                    Some(cap) => entry.capture = Some(cap),
                    None => entry.capture_failed = true,
                }
            }
            let mut action = PresentAction::Keep;
            if let Some(cap) = entry.capture.as_mut()
                && let Some(&swap_img) = entry.meta.images.get(img_idx)
            {
                let (sem, act, retired_pool) = unsafe {
                    cap.on_present(
                        state.device(),
                        funcs,
                        (swap_img, queue_family),
                        present_info,
                        state.local_mods.as_ref(),
                        client,
                        |submit_info, fence| {
                            let _qguard = submit_qlock.map(QueueLock::lock);
                            (funcs.queue_submit)(queue, 1, submit_info, fence)
                        },
                    )
                };
                result.done_semaphore = sem;
                action = act;
                if let Some(pool) = retired_pool {
                    result.retired_pools.push(pool);
                }
            }
            match action {
                PresentAction::Keep => {}
                PresentAction::RebuildLinear => {
                    entry.force_linear = true;
                    if let Some(cap) = entry.capture.take() {
                        result.dead_captures.push(cap);
                    }
                }
                PresentAction::UpgradeTiled => {
                    if let Some(cap) = entry.capture.take() {
                        result.dead_captures.push(cap);
                    }
                }
            }
            socket_dead = client.is_dead();
        }
    }
    if socket_dead {
        inner.client = None;
        for entry in inner.swapchains.values_mut() {
            if let SwapchainEntry::Real(real) = entry {
                if let Some(cap) = real.capture.take() {
                    result.dead_captures.push(cap);
                }
                real.capture_failed = true;
            }
        }
    } else {
        result.pace_ring = inner.client.as_ref().and_then(DmabufClient::pace_ring);
    }
    result
}

unsafe fn finish_real_present(
    state: &DeviceState,
    next_present: vk::PfnVkQueuePresentKHR,
    funcs: &CaptureFuncs,
    queue: vk::VkQueue,
    present_ctx: (
        *const vk::VkPresentInfoKHR,
        &vk::VkPresentInfoKHR,
        Option<&QueueLock<'_>>,
    ),
    capture: RealCaptureResult,
) -> vk::VkResult {
    let (p_present_info, present_info, submit_qlock) = present_ctx;
    let call_next_present = |info: *const vk::VkPresentInfoKHR| unsafe {
        if let Some(qlock) = submit_qlock {
            let _qguard = qlock.lock();
            next_present(queue, info)
        } else {
            with_optional_queue_lock(state, queue, || next_present(queue, info))
        }
    };
    let res = if let Some(sem) = capture.done_semaphore {
        let mut modified = *present_info;
        modified.wait_semaphore_count = 1;
        modified.p_wait_semaphores = &sem;
        call_next_present(&modified)
    } else {
        call_next_present(p_present_info)
    };
    if !capture.dead_captures.is_empty() || !capture.retired_pools.is_empty() {
        state.with_all_queues_locked(|| {
            if !capture.retired_pools.is_empty() {
                unsafe {
                    destroy_retired_cmd_pools(state.device(), funcs, &capture.retired_pools);
                }
            }
            for mut cap in capture.dead_captures {
                unsafe { cap.destroy(state.device(), funcs) };
            }
        });
    }
    pace_if_present(state, capture.pace_ring);
    res
}

/// Consumes wait semaphores (when `consume_waits`) and/or signals `present_fence`
/// via an empty `vkQueueSubmit` so a refused virtual present never leaks unsignaled
/// `VkSwapchainPresentFenceInfoEXT` fences or unconsumed wait semaphores.
///
/// Caller must hold the per-queue submit lock for `queue`.
unsafe fn submit_refused_present_sync(
    queue: vk::VkQueue,
    funcs: &CaptureFuncs,
    consume_waits: bool,
    wait_count: u32,
    wait_semaphores: *const vk::VkSemaphore,
    present_fence: Option<vk::VkFence>,
) -> bool {
    let has_waits = consume_waits && wait_count > 0 && !wait_semaphores.is_null();
    let fence = present_fence.unwrap_or(0);
    if !has_waits && fence == 0 {
        return false;
    }
    if has_waits {
        let stages =
            PresentWaitStages::new(wait_count, true, vk::VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT);
        let submit = vk::VkSubmitInfo {
            s_type: vk::VK_STRUCTURE_TYPE_SUBMIT_INFO,
            p_next: ptr::null(),
            wait_semaphore_count: stages.count(),
            p_wait_semaphores: wait_semaphores,
            p_wait_dst_stage_mask: stages.as_ptr(),
            command_buffer_count: 0,
            p_command_buffers: ptr::null(),
            signal_semaphore_count: 0,
            p_signal_semaphores: ptr::null(),
        };
        unsafe { (funcs.queue_submit)(queue, 1, &submit, fence) == vk::VK_SUCCESS }
    } else {
        unsafe {
            let _ = (funcs.queue_submit)(queue, 0, ptr::null(), fence);
        }
        false
    }
}

unsafe fn release_swapchain_images_impl(
    device: vk::VkDevice,
    p_release_info: *const vk::VkReleaseSwapchainImagesInfoEXT,
    is_khr: bool,
) -> vk::VkResult {
    unsafe {
        if device.is_null() || p_release_info.is_null() {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        }
        let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        };
        let info = *p_release_info;
        {
            let mut inner = state.inner.lock();
            if let Some(SwapchainEntry::Virtual(vsc)) = inner.swapchains.get_mut(&info.swapchain) {
                if !info.p_image_indices.is_null() {
                    for i in 0..info.image_index_count as usize {
                        let idx = *info.p_image_indices.add(i) as usize;
                        vsc.cancel_acquired(idx);
                    }
                }
                return vk::VK_SUCCESS;
            }
        }
        let next = if is_khr {
            state
                .release_swapchain_images_khr
                .or(state.release_swapchain_images_ext)
        } else {
            state
                .release_swapchain_images_ext
                .or(state.release_swapchain_images_khr)
        };
        match next {
            Some(f) => f(device, p_release_info),
            None => vk::VK_ERROR_INITIALIZATION_FAILED,
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn release_swapchain_images_ext(
        device: vk::VkDevice,
        p_release_info: *const vk::VkReleaseSwapchainImagesInfoEXT,
    ) -> vk::VkResult {
        unsafe { release_swapchain_images_impl(device, p_release_info, false) }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn release_swapchain_images_khr(
        device: vk::VkDevice,
        p_release_info: *const vk::VkReleaseSwapchainImagesInfoEXT,
    ) -> vk::VkResult {
        unsafe { release_swapchain_images_impl(device, p_release_info, true) }
    }
}

fn is_virtual_swapchain(state: &DeviceState, swapchain: vk::VkSwapchainKHR) -> bool {
    let inner = state.inner.lock();
    matches!(
        inner.swapchains.get(&swapchain),
        Some(SwapchainEntry::Virtual(_))
    )
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn wait_for_present_khr(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        present_id: u64,
        timeout: u64,
    ) -> vk::VkResult {
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if is_virtual_swapchain(&state, swapchain) {
                return vk::VK_SUCCESS;
            }
            match state.wait_for_present_khr {
                Some(f) => f(device, swapchain, present_id, timeout),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn wait_for_present2_khr(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_present_wait2_info: *const c_void,
    ) -> vk::VkResult {
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if is_virtual_swapchain(&state, swapchain) {
                return vk::VK_SUCCESS;
            }
            match state.wait_for_present2_khr {
                Some(f) => f(device, swapchain, p_present_wait2_info),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn set_swapchain_present_timing_queue_size_ext(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        size: u32,
    ) -> vk::VkResult {
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if is_virtual_swapchain(&state, swapchain) {
                return vk::VK_SUCCESS;
            }
            match state.set_swapchain_present_timing_queue_size_ext {
                Some(f) => f(device, swapchain, size),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn get_swapchain_timing_properties_ext(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_timing_properties: *mut vk::VkSwapchainTimingPropertiesEXT,
        p_timing_properties_counter: *mut u64,
    ) -> vk::VkResult {
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if is_virtual_swapchain(&state, swapchain) {
                if !p_timing_properties.is_null() {
                    (*p_timing_properties).refresh_duration = 0;
                    (*p_timing_properties).refresh_interval = 0;
                }
                if !p_timing_properties_counter.is_null() {
                    *p_timing_properties_counter = 1;
                }
                return vk::VK_SUCCESS;
            }
            match state.get_swapchain_timing_properties_ext {
                Some(f) => f(
                    device,
                    swapchain,
                    p_timing_properties,
                    p_timing_properties_counter,
                ),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn get_swapchain_time_domain_properties_ext(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_time_domain_properties: *mut vk::VkSwapchainTimeDomainPropertiesEXT,
        p_time_domains_counter: *mut u64,
    ) -> vk::VkResult {
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if is_virtual_swapchain(&state, swapchain) {
                if !p_time_domain_properties.is_null() {
                    (*p_time_domain_properties).time_domain_count = 0;
                }
                if !p_time_domains_counter.is_null() {
                    *p_time_domains_counter = 1;
                }
                return vk::VK_SUCCESS;
            }
            match state.get_swapchain_time_domain_properties_ext {
                Some(f) => f(
                    device,
                    swapchain,
                    p_time_domain_properties,
                    p_time_domains_counter,
                ),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn get_past_presentation_timing_ext(
        device: vk::VkDevice,
        p_past_timing_info: *const vk::VkPastPresentationTimingInfoEXT,
        p_past_timing_properties: *mut vk::VkPastPresentationTimingPropertiesEXT,
    ) -> vk::VkResult {
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if !p_past_timing_info.is_null()
                && is_virtual_swapchain(&state, (*p_past_timing_info).swapchain)
            {
                if !p_past_timing_properties.is_null() {
                    (*p_past_timing_properties).timing_properties_counter = 1;
                    (*p_past_timing_properties).time_domains_counter = 1;
                    (*p_past_timing_properties).presentation_timing_count = 0;
                }
                return vk::VK_SUCCESS;
            }
            match state.get_past_presentation_timing_ext {
                Some(f) => f(device, p_past_timing_info, p_past_timing_properties),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

unsafe fn get_calibrated_timestamps_common(
    device: vk::VkDevice,
    timestamp_count: u32,
    p_timestamp_infos: *const vk::VkCalibratedTimestampInfoKHR,
    p_timestamps: *mut u64,
    p_max_deviation: *mut u64,
    is_khr: bool,
) -> vk::VkResult {
    unsafe {
        if device.is_null() {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        }
        let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
            return vk::VK_ERROR_INITIALIZATION_FAILED;
        };
        if !p_timestamp_infos.is_null() && timestamp_count > 0 {
            let mut has_virtual = false;
            for i in 0..timestamp_count as usize {
                if let Some(sc) = calibrated_timestamp_swapchain((*p_timestamp_infos.add(i)).p_next)
                    && is_virtual_swapchain(&state, sc)
                {
                    has_virtual = true;
                    break;
                }
            }
            if has_virtual {
                if !p_timestamps.is_null() {
                    for i in 0..timestamp_count as usize {
                        *p_timestamps.add(i) = 0;
                    }
                }
                if !p_max_deviation.is_null() {
                    *p_max_deviation = 1;
                }
                return vk::VK_SUCCESS;
            }
        }
        let next_fn = if is_khr {
            state.get_calibrated_timestamps_khr
        } else {
            state.get_calibrated_timestamps_ext
        };
        match next_fn {
            Some(f) => f(
                device,
                timestamp_count,
                p_timestamp_infos,
                p_timestamps,
                p_max_deviation,
            ),
            None => vk::VK_ERROR_INITIALIZATION_FAILED,
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn get_calibrated_timestamps_khr(
        device: vk::VkDevice,
        timestamp_count: u32,
        p_timestamp_infos: *const vk::VkCalibratedTimestampInfoKHR,
        p_timestamps: *mut u64,
        p_max_deviation: *mut u64,
    ) -> vk::VkResult {
        unsafe {
            get_calibrated_timestamps_common(
                device,
                timestamp_count,
                p_timestamp_infos,
                p_timestamps,
                p_max_deviation,
                true,
            )
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn get_calibrated_timestamps_ext(
        device: vk::VkDevice,
        timestamp_count: u32,
        p_timestamp_infos: *const vk::VkCalibratedTimestampInfoKHR,
        p_timestamps: *mut u64,
        p_max_deviation: *mut u64,
    ) -> vk::VkResult {
        unsafe {
            get_calibrated_timestamps_common(
                device,
                timestamp_count,
                p_timestamp_infos,
                p_timestamps,
                p_max_deviation,
                false,
            )
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn set_hdr_metadata_ext(
        device: vk::VkDevice,
        swapchain_count: u32,
        p_swapchains: *const vk::VkSwapchainKHR,
        p_metadata: *const vk::VkHdrMetadataEXT,
    ) {
        unsafe {
            if device.is_null() || swapchain_count == 0 || p_swapchains.is_null() {
                return;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return;
            };
            let count = swapchain_count as usize;
            let mut real_scs: Option<Vec<vk::VkSwapchainKHR>> = None;
            let mut real_meta: Option<Vec<vk::VkHdrMetadataEXT>> = None;
            let mut saw_virtual = false;
            {
                let inner = state.inner.lock();
                for i in 0..count {
                    let sc = *p_swapchains.add(i);
                    let is_virtual =
                        matches!(inner.swapchains.get(&sc), Some(SwapchainEntry::Virtual(_)));
                    if is_virtual {
                        if !saw_virtual {
                            saw_virtual = true;
                            if i > 0 && !p_metadata.is_null() {
                                let mut scs = Vec::with_capacity(count - 1);
                                let mut meta = Vec::with_capacity(count - 1);
                                for j in 0..i {
                                    scs.push(*p_swapchains.add(j));
                                    meta.push(*p_metadata.add(j));
                                }
                                real_scs = Some(scs);
                                real_meta = Some(meta);
                            }
                        }
                    } else if saw_virtual && !p_metadata.is_null() {
                        real_scs
                            .get_or_insert_with(|| Vec::with_capacity(count - i))
                            .push(sc);
                        real_meta
                            .get_or_insert_with(|| Vec::with_capacity(count - i))
                            .push(*p_metadata.add(i));
                    }
                }
            }
            let Some(f) = state.set_hdr_metadata_ext else {
                return;
            };
            if !saw_virtual {
                f(device, swapchain_count, p_swapchains, p_metadata);
                return;
            }
            if let (Some(scs), Some(meta)) = (real_scs, real_meta)
                && !scs.is_empty()
            {
                f(device, scs.len() as u32, scs.as_ptr(), meta.as_ptr());
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn set_latency_sleep_mode_nv(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_sleep_mode_info: *const c_void,
    ) -> vk::VkResult {
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if is_virtual_swapchain(&state, swapchain) {
                return vk::VK_SUCCESS;
            }
            match state.set_latency_sleep_mode_nv {
                Some(f) => f(device, swapchain, p_sleep_mode_info),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn set_latency_marker_nv(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_latency_marker_info: *const c_void,
    ) {
        unsafe {
            if device.is_null() {
                return;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return;
            };
            if is_virtual_swapchain(&state, swapchain) {
                return;
            }
            if let Some(f) = state.set_latency_marker_nv {
                f(device, swapchain, p_latency_marker_info);
            }
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn latency_sleep_nv(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_sleep_info: *mut vk::VkLatencySleepInfoNV,
    ) -> vk::VkResult {
        unsafe {
            if device.is_null() {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if is_virtual_swapchain(&state, swapchain) {
                if !p_sleep_info.is_null() {
                    let sleep_info = *p_sleep_info;
                    if sleep_info.signal_semaphore != 0
                        && let Some(signal_sem) = state.signal_semaphore
                    {
                        let sig = vk::VkSemaphoreSignalInfo {
                            s_type: vk::VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
                            p_next: ptr::null(),
                            semaphore: sleep_info.signal_semaphore,
                            value: sleep_info.value,
                        };
                        return signal_sem(device, &sig);
                    }
                }
                return vk::VK_SUCCESS;
            }
            match state.latency_sleep_nv {
                Some(f) => f(device, swapchain, p_sleep_info),
                None => vk::VK_ERROR_INITIALIZATION_FAILED,
            }
        }
    }
}

ffi_fn! {
    pub(super) unsafe extern "C" fn get_latency_timings_nv(
        device: vk::VkDevice,
        swapchain: vk::VkSwapchainKHR,
        p_latency_marker_info: *mut vk::VkGetLatencyMarkerInfoNV,
    ) {
        unsafe {
            if device.is_null() {
                return;
            }
            let Some(state) = devices().read().get(&dispatch_key(device)).cloned() else {
                return;
            };
            if is_virtual_swapchain(&state, swapchain) {
                if !p_latency_marker_info.is_null() {
                    (*p_latency_marker_info).timing_count = 0;
                }
                return;
            }
            if let Some(f) = state.get_latency_timings_nv {
                f(device, swapchain, p_latency_marker_info);
            }
        }
    }
}

/// Zero-allocation stack fast path for the common `swapchain_count == 1` present.
/// Consolidates classification and `prepare_present` (virtual) or real capture into
/// a single `state.inner` lock while never holding `state.inner` across blocking
/// driver/queue calls.
unsafe fn queue_present_single(
    state: &DeviceState,
    next_present: vk::PfnVkQueuePresentKHR,
    funcs: &CaptureFuncs,
    queue: vk::VkQueue,
    p_present_info: *const vk::VkPresentInfoKHR,
    present_info: &vk::VkPresentInfoKHR,
) -> vk::VkResult {
    unsafe {
        let sc = *present_info.p_swapchains;
        let img_idx = *present_info.p_image_indices as usize;
        let submit_qlock = state
            .has_virtual_swapchain
            .load(Ordering::Acquire)
            .then(|| state.queue_lock(queue));

        enum SingleOutcome {
            Virtual {
                prep: Option<crate::virtual_swapchain::PresentPrep>,
                retired_pools: Vec<vk::VkCommandPool>,
            },
            Real(RealCaptureResult),
        }

        let outcome = {
            let mut inner = state.inner.lock();
            let queue_family = inner
                .queue_families
                .get(&(queue as usize))
                .copied()
                .unwrap_or(0);
            match inner.swapchains.get_mut(&sc) {
                Some(SwapchainEntry::Virtual(vsc)) => {
                    let (prep, retired_pools) =
                        vsc.prepare_present(state.device(), funcs, img_idx, queue_family, queue);
                    SingleOutcome::Virtual {
                        prep,
                        retired_pools,
                    }
                }
                Some(SwapchainEntry::Real(_)) => {
                    SingleOutcome::Real(capture_real_swapchain_locked(
                        state,
                        &mut inner,
                        funcs,
                        (queue, queue_family, submit_qlock.as_ref()),
                        (sc, img_idx),
                        present_info,
                    ))
                }
                None => SingleOutcome::Real(RealCaptureResult::empty()),
            }
        };

        match outcome {
            SingleOutcome::Virtual {
                prep,
                retired_pools,
            } => {
                if !retired_pools.is_empty() {
                    state.with_all_queues_locked(|| {
                        destroy_retired_cmd_pools(state.device(), funcs, &retired_pools);
                    });
                }
                let present_fence = extract_present_fence(present_info.p_next, 0);
                let qlock = submit_qlock.unwrap_or_else(|| state.queue_lock(queue));
                let (item_res, pace_ring) = if let Some(prep) = prep {
                    let submit_res = {
                        let _qguard = qlock.lock();
                        let res = record_and_submit_present(
                            state.device(),
                            queue,
                            funcs,
                            &prep,
                            present_info.p_wait_semaphores,
                            present_info.wait_semaphore_count,
                            false,
                        );
                        if res.is_some() {
                            if let Some(fence) = present_fence {
                                let _ = (funcs.queue_submit)(queue, 0, ptr::null(), fence);
                            }
                        } else {
                            submit_refused_present_sync(
                                queue,
                                funcs,
                                true,
                                present_info.wait_semaphore_count,
                                present_info.p_wait_semaphores,
                                present_fence,
                            );
                        }
                        res
                    };
                    finish_virtual_present(state, sc, img_idx, submit_res)
                } else {
                    {
                        let _qguard = qlock.lock();
                        submit_refused_present_sync(
                            queue,
                            funcs,
                            true,
                            present_info.wait_semaphore_count,
                            present_info.p_wait_semaphores,
                            present_fence,
                        );
                    }
                    (vk::VK_ERROR_OUT_OF_DATE_KHR, None)
                };
                if !present_info.p_results.is_null() {
                    *present_info.p_results = item_res;
                }
                pace_if_present(state, pace_ring);
                item_res
            }
            SingleOutcome::Real(capture) => finish_real_present(
                state,
                next_present,
                funcs,
                queue,
                (p_present_info, present_info, submit_qlock.as_ref()),
                capture,
            ),
        }
    }
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(super) unsafe extern "C" fn queue_present_khr(
        queue: vk::VkQueue,
        p_present_info: *const vk::VkPresentInfoKHR,
    ) -> vk::VkResult {
        unsafe {
            let Some(state) = devices().read().get(&dispatch_key(queue)).cloned() else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            let Some(next_present) = state.queue_present else {
                return vk::VK_ERROR_INITIALIZATION_FAILED;
            };
            if !state.capture_enabled || p_present_info.is_null() {
                return next_present(queue, p_present_info);
            }
            let Some(funcs) = state.capture_funcs.as_ref() else {
                return next_present(queue, p_present_info);
            };

            let present_info = *p_present_info;
            if present_info.swapchain_count == 0
                || present_info.p_swapchains.is_null()
                || present_info.p_image_indices.is_null()
            {
                return next_present(queue, p_present_info);
            }

            if present_info.swapchain_count == 1 {
                return queue_present_single(
                    &state,
                    next_present,
                    funcs,
                    queue,
                    p_present_info,
                    &present_info,
                );
            }

            // Multi-swapchain batch: partition into virtual vs real swapchains.
            let count = present_info.swapchain_count as usize;
            let submit_qlock = state
                .has_virtual_swapchain
                .load(Ordering::Acquire)
                .then(|| state.queue_lock(queue));
            let mut virtual_items: Vec<PresentBatchItem> = Vec::new();
            let mut real_indices: Vec<usize> = Vec::new();
            let (queue_family, real_capture) = {
                let mut inner = state.inner.lock();
                let mut first_real: Option<(vk::VkSwapchainKHR, usize)> = None;
                for i in 0..count {
                    let sc = *present_info.p_swapchains.add(i);
                    let img_idx = *present_info.p_image_indices.add(i) as usize;
                    match inner.swapchains.get(&sc) {
                        Some(SwapchainEntry::Virtual(_)) => {
                            virtual_items.push(PresentBatchItem {
                                batch_index: i,
                                swapchain: sc,
                                image_index: img_idx,
                            });
                        }
                        Some(SwapchainEntry::Real(_)) => {
                            if first_real.is_none() {
                                first_real = Some((sc, img_idx));
                            }
                            real_indices.push(i);
                        }
                        None => {
                            real_indices.push(i);
                        }
                    }
                }
                let qf = inner.queue_families.get(&(queue as usize)).copied().unwrap_or(0);
                let capture = if virtual_items.is_empty() {
                    if let Some(target) = first_real {
                        Some(capture_real_swapchain_locked(
                            &state,
                            &mut inner,
                            funcs,
                            (queue, qf, submit_qlock.as_ref()),
                            target,
                            &present_info,
                        ))
                    } else {
                        Some(RealCaptureResult::empty())
                    }
                } else {
                    None
                };
                (qf, capture)
            };

            if let Some(capture) = real_capture {
                return finish_real_present(
                    &state,
                    next_present,
                    funcs,
                    queue,
                    (p_present_info, &present_info, submit_qlock.as_ref()),
                    capture,
                );
            }

            let qlock = submit_qlock.unwrap_or_else(|| state.queue_lock(queue));
            struct LinuxPresentBatchBackend<'a> {
                state: &'a DeviceState,
                next_present: vk::PfnVkQueuePresentKHR,
                funcs: &'a CaptureFuncs,
                queue: vk::VkQueue,
                queue_family: u32,
                qlock: &'a QueueLock<'a>,
                present_info: vk::VkPresentInfoKHR,
                real_indices: &'a [usize],
                pace_ring: Option<Arc<PaceRing>>,
            }

            impl PresentBatchBackend for LinuxPresentBatchBackend<'_> {
                fn present_virtual(
                    &mut self,
                    item: PresentBatchItem,
                    wait_count: u32,
                    wait_semaphores: *const vk::VkSemaphore,
                    need_signal_sem: bool,
                ) -> PresentVirtualOutcome {
                    let present_fence = unsafe {
                        extract_present_fence(self.present_info.p_next, item.batch_index)
                    };
                    let (prep, retired_pools) = {
                        let mut inner = self.state.inner.lock();
                        if let Some(SwapchainEntry::Virtual(vsc)) =
                            inner.swapchains.get_mut(&item.swapchain)
                        {
                            unsafe {
                                vsc.prepare_present(
                                    self.state.device(),
                                    self.funcs,
                                    item.image_index,
                                    self.queue_family,
                                    self.queue,
                                )
                            }
                        } else {
                            (None, Vec::new())
                        }
                    };
                    if !retired_pools.is_empty() {
                        self.state.with_all_queues_locked(|| unsafe {
                            destroy_retired_cmd_pools(
                                self.state.device(),
                                self.funcs,
                                &retired_pools,
                            );
                        });
                    }
                    if let Some(prep) = prep {
                        let (submit_res, consumed_waits) = {
                            let _qguard = self.qlock.lock();
                            let res = unsafe {
                                record_and_submit_present(
                                    self.state.device(),
                                    self.queue,
                                    self.funcs,
                                    &prep,
                                    wait_semaphores,
                                    wait_count,
                                    need_signal_sem,
                                )
                            };
                            let consumed = if res.is_some() {
                                if let Some(fence) = present_fence {
                                    unsafe {
                                        let _ = (self.funcs.queue_submit)(
                                            self.queue,
                                            0,
                                            ptr::null(),
                                            fence,
                                        );
                                    }
                                }
                                true
                            } else {
                                unsafe {
                                    submit_refused_present_sync(
                                        self.queue,
                                        self.funcs,
                                        !need_signal_sem,
                                        wait_count,
                                        wait_semaphores,
                                        present_fence,
                                    )
                                }
                            };
                            (res, consumed)
                        };
                        let submitted = submit_res.is_some();
                        let (res, ring) = unsafe {
                            finish_virtual_present(
                                self.state,
                                item.swapchain,
                                item.image_index,
                                submit_res,
                            )
                        };
                        if self.pace_ring.is_none() {
                            self.pace_ring = ring;
                        }
                        PresentVirtualOutcome {
                            result: res,
                            consumed_waits,
                            next_semaphore: (submitted && need_signal_sem)
                                .then_some(prep.done_semaphore),
                        }
                    } else {
                        let consumed_waits = {
                            let _qguard = self.qlock.lock();
                            unsafe {
                                submit_refused_present_sync(
                                    self.queue,
                                    self.funcs,
                                    !need_signal_sem,
                                    wait_count,
                                    wait_semaphores,
                                    present_fence,
                                )
                            }
                        };
                        PresentVirtualOutcome {
                            result: vk::VK_ERROR_OUT_OF_DATE_KHR,
                            consumed_waits,
                            next_semaphore: None,
                        }
                    }
                }

                fn present_real(
                    &mut self,
                    swapchains: &[vk::VkSwapchainKHR],
                    image_indices: &[u32],
                    results_out: *mut vk::VkResult,
                    wait_count: u32,
                    wait_semaphores: *const vk::VkSemaphore,
                ) -> vk::VkResult {
                    let p_next_slice = unsafe {
                        PresentPNextSlice::new(self.present_info.p_next, self.real_indices)
                    };
                    let mut sub_present = self.present_info;
                    sub_present.p_next = p_next_slice.as_ptr();
                    sub_present.swapchain_count = swapchains.len() as u32;
                    sub_present.p_swapchains = swapchains.as_ptr();
                    sub_present.p_image_indices = image_indices.as_ptr();
                    sub_present.p_results = results_out;
                    sub_present.wait_semaphore_count = wait_count;
                    sub_present.p_wait_semaphores = wait_semaphores;
                    let _qguard = self.qlock.lock();
                    unsafe { (self.next_present)(self.queue, &sub_present) }
                }
            }

            let mut backend = LinuxPresentBatchBackend {
                state: &state,
                next_present,
                funcs,
                queue,
                queue_family,
                qlock: &qlock,
                present_info,
                real_indices: &real_indices,
                pace_ring: None,
            };
            let overall_res = drive_present_batch(
                &virtual_items,
                &real_indices,
                present_info.p_swapchains,
                present_info.p_image_indices,
                present_info.p_results,
                present_info.wait_semaphore_count,
                present_info.p_wait_semaphores,
                &mut backend,
            );
            pace_if_present(&state, backend.pace_ring);
            overall_res
        }
    }
}
