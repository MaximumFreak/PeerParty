//! Vulkan swapchain, queue submission, and presentation hooks.

use std::ffi::c_void;
use std::ptr;
use std::sync::MutexGuard;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use peerparty_vk_proto::dmabuf::{vk_color_space_to_dxgi, vk_format_to_dxgi};
use peerparty_vk_proto::swapchain_lifecycle::{
    AcquireAttempt, AcquireDriver, capped_poll_timeout_ms, drive_acquire, next_swapchain_generation,
};
use peerparty_vk_proto::vk_dispatch::FastQueueSlot;
use peerparty_vk_proto::vk_swapchain::{
    empty_signal_submit_info, next_virtual_swapchain_handle, sanitize_old_swapchain_handle,
};

use crate::capture::{CaptureFuncs, LocalModifierSupport, SwapchainMeta};
use crate::ffi::ffi_fn;
use crate::ipc::{DmabufClient, DmabufEvent};
use crate::virtual_swapchain::{
    DrainOutcome, VirtualSwapchain, VirtualSwapchainCreate, is_virtual_swapchain_eligible,
};
use crate::vk;

use super::{
    DeviceInner, DeviceState, QueueLock, RealSwapchainEntry, SwapchainEntry, devices, dispatch_key,
    fast_queue_slot, record_surface_force_linear,
};

#[path = "swapchain_ext.rs"]
mod ext;
pub(super) use ext::{
    get_calibrated_timestamps_ext, get_calibrated_timestamps_khr, get_latency_timings_nv,
    get_past_presentation_timing_ext, get_swapchain_time_domain_properties_ext,
    get_swapchain_timing_properties_ext, latency_sleep_nv, release_swapchain_images_ext,
    release_swapchain_images_khr, set_hdr_metadata_ext, set_latency_marker_nv,
    set_latency_sleep_mode_nv, set_swapchain_present_timing_queue_size_ext, wait_for_present_khr,
    wait_for_present2_khr,
};

#[path = "swapchain_present.rs"]
mod present;
pub(super) use present::queue_present_khr;
#[cfg(test)]
pub(super) use present::{
    RealCheckout, checkout_real_swapchain_locked, commit_frame_submit_locked,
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
    let res = client_ref.try_recv_events(|ev| match ev {
        DmabufEvent::Release(rel) => {
            for entry in swapchains.values_mut() {
                match entry {
                    SwapchainEntry::Virtual(vsc) if vsc.generation() == rel.generation => {
                        vsc.on_release(rel.slot);
                        break;
                    }
                    SwapchainEntry::Real(real) => {
                        if let Some(cap) = real.capture.as_mut()
                            && cap.generation() == rel.generation
                        {
                            cap.on_release(rel.slot);
                            break;
                        } else if real.in_flight_generation == Some(rel.generation) {
                            real.record_pending_release(rel.slot);
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        DmabufEvent::SurfaceReject(rej) => {
            for entry in swapchains.values_mut() {
                match entry {
                    SwapchainEntry::Virtual(vsc) if vsc.generation() == rej.generation => {
                        vsc.on_surface_reject(rej.force_linear);
                        if rej.force_linear {
                            record_surface_force_linear(surface_force_linear, vsc.surface());
                        }
                        break;
                    }
                    SwapchainEntry::Real(real) => {
                        if let Some(cap) = real.capture.as_mut()
                            && cap.generation() == rej.generation
                        {
                            cap.on_surface_reject(rej.force_linear);
                            break;
                        } else if real.in_flight_generation == Some(rej.generation)
                            && rej.force_linear
                        {
                            real.pending_force_linear = true;
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    });
    if res.is_err() || client_ref.is_dead() {
        *client = None;
        return false;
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
/// not been attempted yet. Serializes concurrent connection attempts with
/// `state.client_connect_lock` so blocking socket I/O never runs under `state.inner`,
/// then returns the locked `DeviceInner` without an extra unlock/relock round-trip.
pub(super) fn lock_inner_with_client(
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
fn pace_if_present(state: &DeviceState) {
    if !state.pace_active.load(Ordering::Acquire) {
        return;
    }
    if let Some(ring) = state.pace_ring.get() {
        state.pacer.lock().pace(ring);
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
        // SAFETY: Caller supplies valid Vulkan device, create info, and output swapchain pointers.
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
                let mut inner = lock_inner_with_client(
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
                                VirtualSwapchainCreate {
                                    device,
                                    funcs,
                                    mem_props: &state.mem_props,
                                    orig: &orig,
                                    generation,
                                    has_drm_modifier: state.has_drm_modifier,
                                    has_external_fence_fd: state.has_external_fence_fd,
                                    local_mods: state.local_mods.as_ref(),
                                    force_linear: inherited_force_linear,
                                },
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
                    state.pace_active.store(false, Ordering::Release);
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
                            SwapchainEntry::Real(RealSwapchainEntry::new(
                                meta,
                                inherited_force_linear,
                            )),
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
        // SAFETY: Caller supplies valid Vulkan device and swapchain handles.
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
        // SAFETY: Caller supplies valid Vulkan device, swapchain, and output pointers.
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
                // SAFETY: `device` is live and `get_q` belongs to `device`.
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
        // SAFETY: Holding `qlock`; `semaphore` and `fence` belong to `device`.
        unsafe { (funcs.queue_submit)(queue, 1, &submit_info, fence) }
    } else {
        // SAFETY: Holding `qlock`; `fence` belongs to `device`.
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
        if !drain_all_device_messages(&mut inner) {
            if matches!(
                inner.swapchains.get(&self.swapchain),
                Some(SwapchainEntry::Virtual(_))
            ) {
                self.saw_virtual = true;
            }
            return AcquireAttempt::OutOfDate;
        }
        let DeviceInner {
            swapchains,
            client,
            default_queue,
            surface_force_linear,
            ..
        } = &mut *inner;
        let host_caps = client.as_ref().and_then(DmabufClient::host_caps);
        let Some(SwapchainEntry::Virtual(vsc)) = swapchains.get_mut(&self.swapchain) else {
            return AcquireAttempt::OutOfDate;
        };
        self.saw_virtual = true;
        match vsc.evaluate_status(self.state.local_mods.as_ref(), host_caps) {
            DrainOutcome::Ok => {}
            DrainOutcome::OutOfDate { force_linear } => {
                if force_linear {
                    let surf = vsc.surface();
                    record_surface_force_linear(surface_force_linear, surf);
                }
                return AcquireAttempt::OutOfDate;
            }
            DrainOutcome::SocketDead => return AcquireAttempt::OutOfDate,
        }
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
                && let Some(slot) = poll_fds.get_mut(poll_fd_len)
            {
                *slot = libc::pollfd {
                    fd: client_ref.raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                poll_fd_len += 1;
            }
            for fd in vsc.collect_wait_fds() {
                let Some(slot) = poll_fds.get_mut(poll_fd_len) else {
                    break;
                };
                *slot = libc::pollfd {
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
        let Some(wait_ms) = acquire_poll_timeout_ms(deadline, Instant::now(), poll_fd_len) else {
            return false;
        };
        if poll_fd_len > 0 {
            // SAFETY: `poll_fds` contains `poll_fd_len` valid initialized descriptors.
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
        // SAFETY: `self.state`, `self.device`, and `self.funcs` are live and matching.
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
    let is_virtual = || {
        matches!(
            state.inner.lock().swapchains.get(&swapchain),
            Some(SwapchainEntry::Virtual(_))
        )
    };
    if p_image_index.is_null() {
        return is_virtual().then_some(vk::VK_ERROR_INITIALIZATION_FAILED);
    }
    let Some(funcs) = state.capture_funcs.as_ref() else {
        return is_virtual().then_some(vk::VK_ERROR_OUT_OF_DATE_KHR);
    };
    let mut driver = LinuxAcquireDriver {
        state,
        device,
        funcs,
        swapchain,
        saw_virtual: false,
    };
    // SAFETY: Caller guarantees `device` is live and `p_image_index` is writable.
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
        // SAFETY: Caller supplies valid Vulkan arguments for `vkAcquireNextImageKHR`.
        unsafe {
            let key = dispatch_key(device);
            if let Some(slot) = super::fast_device::FAST_DEVICE_TABLE.fast_slot(key)
                && !slot.has_virtual_swapchain()
            {
                let raw = slot.acquire_next_image_ptr();
                if !raw.is_null() {
                    let next_acquire =
                        std::mem::transmute::<*const (), vk::PfnVkAcquireNextImageKHR>(raw);
                    return next_acquire(device, swapchain, timeout, semaphore, fence, p_image_index);
                }
            }
            let Some(state) = devices().read().get(&key).cloned() else {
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
        // SAFETY: Caller supplies valid Vulkan arguments for `vkAcquireNextImage2KHR`.
        unsafe {
            let key = dispatch_key(device);
            if let Some(slot) = super::fast_device::FAST_DEVICE_TABLE.fast_slot(key)
                && !slot.has_virtual_swapchain()
            {
                let raw = slot.acquire_next_image2_ptr();
                if !raw.is_null() {
                    let next_acquire2 =
                        std::mem::transmute::<*const (), vk::PfnVkAcquireNextImage2KHR>(raw);
                    return next_acquire2(device, p_acquire_info, p_image_index);
                }
            }
            let Some(state) = devices().read().get(&key).cloned() else {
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
unsafe fn queue_submit_slow_with<F: Copy>(
    queue: vk::VkQueue,
    pick: impl FnOnce(&DeviceState) -> Option<F>,
    call: impl FnOnce(F) -> vk::VkResult,
) -> vk::VkResult {
    // SAFETY: Caller supplies a valid dispatchable Vulkan queue handle.
    let key = unsafe { dispatch_key(queue) };
    let Some(state) = devices().read().get(&key).cloned() else {
        return vk::VK_ERROR_INITIALIZATION_FAILED;
    };
    let Some(next) = pick(&state) else {
        return vk::VK_ERROR_INITIALIZATION_FAILED;
    };
    with_optional_queue_lock(&state, queue, || call(next))
}

unsafe fn dispatch_queue_submit<F: Copy>(
    queue: vk::VkQueue,
    fast_fn: impl FnOnce(&FastQueueSlot) -> *const (),
    slow_fn: impl FnOnce(&DeviceState) -> Option<F>,
    call_fast: impl FnOnce(&FastQueueSlot, *const ()) -> vk::VkResult,
    call_slow: impl FnOnce(F) -> vk::VkResult,
) -> vk::VkResult {
    // SAFETY: Caller supplies valid Vulkan arguments for the corresponding submit function.
    unsafe {
        if let Some(slot) = fast_queue_slot(queue as usize) {
            let raw = fast_fn(slot);
            if !raw.is_null() {
                return call_fast(slot, raw);
            }
        }
        queue_submit_slow_with(queue, slow_fn, call_slow)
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
        // SAFETY: Caller supplies valid Vulkan arguments for `vkQueueSubmit`.
        unsafe {
            dispatch_queue_submit(
                queue,
                FastQueueSlot::fn_submit_ptr,
                |state| state.queue_submit,
                |slot, raw| {
                    let next_submit = std::mem::transmute::<*const (), vk::PfnVkQueueSubmit>(raw);
                    call_fast_slot(slot, || {
                        next_submit(queue, submit_count, p_submits, fence)
                    })
                },
                |f| f(queue, submit_count, p_submits, fence),
            )
        }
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
        // SAFETY: Caller supplies valid Vulkan arguments for `vkQueueSubmit2`.
        unsafe {
            dispatch_queue_submit(
                queue,
                FastQueueSlot::fn_submit2_ptr,
                |state| state.queue_submit2,
                |slot, raw| {
                    let next_submit2 = std::mem::transmute::<*const (), vk::PfnVkQueueSubmit2>(raw);
                    call_fast_slot(slot, || {
                        next_submit2(queue, submit_count, p_submits, fence)
                    })
                },
                |f| f(queue, submit_count, p_submits, fence),
            )
        }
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
        // SAFETY: Caller supplies valid Vulkan arguments for `vkQueueSubmit2KHR`.
        unsafe {
            dispatch_queue_submit(
                queue,
                FastQueueSlot::fn_submit2_khr_ptr,
                |state| state.queue_submit2_khr,
                |slot, raw| {
                    let next_submit2 = std::mem::transmute::<*const (), vk::PfnVkQueueSubmit2>(raw);
                    call_fast_slot(slot, || {
                        next_submit2(queue, submit_count, p_submits, fence)
                    })
                },
                |f| f(queue, submit_count, p_submits, fence),
            )
        }
    }
}

const ACQUIRE_POLL_CAP_WITH_FDS_MS: u32 = 50;
const ACQUIRE_POLL_CAP_NO_FDS_MS: u32 = 5;

/// Computes the `poll(2)` timeout cap for `vkAcquireNextImageKHR`: when wait fds
/// (socket and/or sync fds) are registered they wake `poll` immediately on release
/// or rejection, so use a longer cap to avoid redundant lock/`recvmsg` wakeups.
pub(in crate::linux) fn acquire_poll_timeout_ms(
    deadline: Option<Instant>,
    now: Instant,
    poll_fd_len: usize,
) -> Option<i32> {
    let cap_ms = if poll_fd_len > 0 {
        ACQUIRE_POLL_CAP_WITH_FDS_MS
    } else {
        ACQUIRE_POLL_CAP_NO_FDS_MS
    };
    capped_poll_timeout_ms(deadline, now, cap_ms)
}

/// Preserves `fence_res` when the empty `vkQueueSubmit` used to signal
/// `VkSwapchainPresentFenceInfoEXT` fails, so callers do not hang waiting on an
/// unsignaled fence.
pub(in crate::linux) fn merge_present_fence_result(
    item_res: vk::VkResult,
    fence_res: vk::VkResult,
) -> vk::VkResult {
    if fence_res != vk::VK_SUCCESS {
        fence_res
    } else {
        item_res
    }
}
