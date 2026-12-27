//! Presentation path helpers and `vkQueuePresentKHR` hook for Linux swapchains.

use std::ptr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use peerparty_vk_proto::swapchain_lifecycle::{
    PresentBatchBackend, PresentBatchItem, PresentVirtualOutcome, drive_present_batch,
    next_swapchain_generation,
};
use peerparty_vk_proto::vk_swapchain::{
    PresentPNextSlice, PresentWaitStages, extract_present_fence,
};

use crate::capture::{
    CaptureFuncs, CaptureInit, CaptureInitError, PresentAction, PresentCaptureParams,
    SwapchainCapture,
};
use crate::ffi::ffi_fn;
use crate::ipc::DmabufClient;
use crate::pace::PaceRing;
use crate::virtual_swapchain::{
    DrainOutcome, destroy_retired_cmd_pools, record_and_submit_present,
};
use crate::vk;

use super::{
    DeviceInner, DeviceState, QueueLock, SwapchainEntry, devices, dispatch_key,
    drain_all_device_messages, drain_device_messages, lock_inner_with_client, pace_if_present,
    with_optional_queue_lock,
};

const MAX_TRANSIENT_CAPTURE_FAILURES: u8 = 3;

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
                    // SAFETY: Closing an unconsumed sync fd when the IPC client disconnected.
                    unsafe { libc::close(fd) };
                }
                item_res = vk::VK_ERROR_OUT_OF_DATE_KHR;
            }
        } else if let Some((fd, _)) = submit_res
            && fd >= 0
        {
            // SAFETY: Closing an unconsumed sync fd when the swapchain entry was removed.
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
                // SAFETY: `state.device()`, `funcs`, and `state.mem_props` match the live device.
                match unsafe {
                    SwapchainCapture::new(
                        CaptureInit {
                            device: state.device(),
                            funcs,
                            mem_props: &state.mem_props,
                            meta: &entry.meta,
                            queue_family,
                            generation,
                            has_drm_modifier: state.has_drm_modifier,
                            has_external_fence_fd: state.has_external_fence_fd,
                            local_mods: state.local_mods.as_ref(),
                            force_linear: entry.force_linear,
                        },
                        client,
                    )
                } {
                    Ok(cap) => {
                        entry.capture_failures = 0;
                        entry.capture = Some(cap);
                    }
                    Err(CaptureInitError::Permanent) => entry.capture_failed = true,
                    Err(CaptureInitError::Transient) => {
                        entry.capture_failures = entry.capture_failures.saturating_add(1);
                        if entry.capture_failures >= MAX_TRANSIENT_CAPTURE_FAILURES {
                            entry.capture_failed = true;
                        }
                    }
                }
            }
            let mut action = PresentAction::Keep;
            if let Some(cap) = entry.capture.as_mut()
                && let Some(&swap_img) = entry.meta.images.get(img_idx)
            {
                // SAFETY: `swap_img` belongs to `sc` on `state.device()` and `present_info` is valid.
                let (sem, act, retired_pool) = unsafe {
                    cap.on_present(
                        PresentCaptureParams {
                            device: state.device(),
                            funcs,
                            swapchain_image: swap_img,
                            queue_family,
                            present_info,
                            local_mods: state.local_mods.as_ref(),
                        },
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
    let call_next_present = |info: *const vk::VkPresentInfoKHR| {
        // SAFETY: Caller guarantees `queue` and `info` are valid for `next_present`.
        unsafe {
            if let Some(qlock) = submit_qlock {
                let _qguard = qlock.lock();
                next_present(queue, info)
            } else {
                with_optional_queue_lock(state, queue, || next_present(queue, info))
            }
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
                // SAFETY: All queue locks are held and `state.inner` is not held.
                unsafe {
                    destroy_retired_cmd_pools(state.device(), funcs, &capture.retired_pools);
                }
            }
            for mut cap in capture.dead_captures {
                // SAFETY: All queue locks are held and `cap` belongs to `state.device()`.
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
        // SAFETY: Caller holds the queue lock and guarantees wait semaphores/fence are valid.
        unsafe { (funcs.queue_submit)(queue, 1, &submit, fence) == vk::VK_SUCCESS }
    } else {
        // SAFETY: Caller holds the queue lock and guarantees `fence` is valid.
        let res = unsafe { (funcs.queue_submit)(queue, 0, ptr::null(), fence) };
        if res != vk::VK_SUCCESS {
            eprintln!(
                "peerparty_vk_layer: empty vkQueueSubmit for refused present fence failed (VkResult={res})"
            );
        }
        false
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
    // SAFETY: Caller validates `present_info` has at least one swapchain and image index.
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
            if matches!(inner.swapchains.get(&sc), Some(SwapchainEntry::Real(_)))
                && !inner.client_attempted
            {
                drop(inner);
                inner = lock_inner_with_client(state, false, false);
            }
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
                                let fence_res = (funcs.queue_submit)(queue, 0, ptr::null(), fence);
                                if fence_res != vk::VK_SUCCESS {
                                    eprintln!(
                                        "peerparty_vk_layer: empty vkQueueSubmit for virtual present fence failed (VkResult={fence_res})"
                                    );
                                }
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
        // SAFETY: `self.present_info.p_next` remains valid for the duration of `queue_present_khr`.
        let present_fence =
            unsafe { extract_present_fence(self.present_info.p_next, item.batch_index) };
        let (prep, retired_pools) = {
            let mut inner = self.state.inner.lock();
            if let Some(SwapchainEntry::Virtual(vsc)) = inner.swapchains.get_mut(&item.swapchain) {
                // SAFETY: `self.state.device()`, `self.funcs`, and `self.queue` are valid.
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
            // SAFETY: Holding all queue locks and not holding `state.inner`.
            self.state.with_all_queues_locked(|| unsafe {
                destroy_retired_cmd_pools(self.state.device(), self.funcs, &retired_pools);
            });
        }
        if let Some(prep) = prep {
            let (submit_res, consumed_waits) = {
                let _qguard = self.qlock.lock();
                // SAFETY: Holding `self.qlock` and all referenced Vulkan handles are valid.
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
                        // SAFETY: Holding `self.qlock` and `fence` is valid.
                        let fence_res =
                            unsafe { (self.funcs.queue_submit)(self.queue, 0, ptr::null(), fence) };
                        if fence_res != vk::VK_SUCCESS {
                            eprintln!(
                                "peerparty_vk_layer: empty vkQueueSubmit for virtual present fence failed (VkResult={fence_res})"
                            );
                        }
                    }
                    true
                } else {
                    // SAFETY: Holding `self.qlock` and wait semaphores/fence are valid.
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
            // SAFETY: Completing the virtual present just submitted above.
            let (res, ring) = unsafe {
                finish_virtual_present(self.state, item.swapchain, item.image_index, submit_res)
            };
            if self.pace_ring.is_none() {
                self.pace_ring = ring;
            }
            PresentVirtualOutcome {
                result: res,
                consumed_waits,
                next_semaphore: (submitted && need_signal_sem).then_some(prep.done_semaphore),
            }
        } else {
            let consumed_waits = {
                let _qguard = self.qlock.lock();
                // SAFETY: Holding `self.qlock` and wait semaphores/fence are valid.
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
        // SAFETY: `self.present_info.p_next` and `self.real_indices` remain valid for this call.
        let p_next_slice =
            unsafe { PresentPNextSlice::new(self.present_info.p_next, self.real_indices) };
        let mut sub_present = self.present_info;
        sub_present.p_next = p_next_slice.as_ptr();
        sub_present.swapchain_count = swapchains.len() as u32;
        sub_present.p_swapchains = swapchains.as_ptr();
        sub_present.p_image_indices = image_indices.as_ptr();
        sub_present.p_results = results_out;
        sub_present.wait_semaphore_count = wait_count;
        sub_present.p_wait_semaphores = wait_semaphores;
        let _qguard = self.qlock.lock();
        // SAFETY: Holding `self.qlock` and `sub_present` references live local slices.
        unsafe { (self.next_present)(self.queue, &sub_present) }
    }
}

unsafe fn queue_present_batch(
    state: &DeviceState,
    next_present: vk::PfnVkQueuePresentKHR,
    funcs: &CaptureFuncs,
    queue: vk::VkQueue,
    p_present_info: *const vk::VkPresentInfoKHR,
    present_info: vk::VkPresentInfoKHR,
) -> vk::VkResult {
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
            // SAFETY: Caller guarantees `p_swapchains` and `p_image_indices` have `count` elements.
            let (sc, img_idx) = unsafe {
                (
                    *present_info.p_swapchains.add(i),
                    *present_info.p_image_indices.add(i) as usize,
                )
            };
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
        let mut qf = inner
            .queue_families
            .get(&(queue as usize))
            .copied()
            .unwrap_or(0);
        let capture = if virtual_items.is_empty() {
            if let Some(target) = first_real {
                if !inner.client_attempted {
                    drop(inner);
                    inner = lock_inner_with_client(state, false, false);
                    qf = inner
                        .queue_families
                        .get(&(queue as usize))
                        .copied()
                        .unwrap_or(0);
                }
                if matches!(
                    inner.swapchains.get(&target.0),
                    Some(SwapchainEntry::Real(_))
                ) {
                    // SAFETY: `state`, `inner`, `funcs`, and `present_info` are valid.
                    Some(unsafe {
                        capture_real_swapchain_locked(
                            state,
                            &mut inner,
                            funcs,
                            (queue, qf, submit_qlock.as_ref()),
                            target,
                            &present_info,
                        )
                    })
                } else {
                    Some(RealCaptureResult::empty())
                }
            } else {
                Some(RealCaptureResult::empty())
            }
        } else {
            None
        };
        (qf, capture)
    };

    if let Some(capture) = real_capture {
        // SAFETY: Forwarding the real-only batch to `finish_real_present`.
        return unsafe {
            finish_real_present(
                state,
                next_present,
                funcs,
                queue,
                (p_present_info, &present_info, submit_qlock.as_ref()),
                capture,
            )
        };
    }

    let qlock = submit_qlock.unwrap_or_else(|| state.queue_lock(queue));
    let mut backend = LinuxPresentBatchBackend {
        state,
        next_present,
        funcs,
        queue,
        queue_family,
        qlock: &qlock,
        present_info,
        real_indices: &real_indices,
        pace_ring: None,
    };
    // SAFETY: `present_info` pointers were validated non-null and remain valid for `swapchain_count` entries.
    let overall_res = unsafe {
        drive_present_batch(
            &virtual_items,
            &real_indices,
            present_info.p_swapchains,
            present_info.p_image_indices,
            present_info.p_results,
            present_info.wait_semaphore_count,
            present_info.p_wait_semaphores,
            &mut backend,
        )
    };
    pace_if_present(state, backend.pace_ring);
    overall_res
}

ffi_fn! {
    on_panic = vk::VK_ERROR_INITIALIZATION_FAILED;
    pub(in crate::linux) unsafe extern "C" fn queue_present_khr(
        queue: vk::VkQueue,
        p_present_info: *const vk::VkPresentInfoKHR,
    ) -> vk::VkResult {
        // SAFETY: Caller supplies valid Vulkan queue and present info pointers.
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

            queue_present_batch(
                &state,
                next_present,
                funcs,
                queue,
                p_present_info,
                present_info,
            )
        }
    }
}
