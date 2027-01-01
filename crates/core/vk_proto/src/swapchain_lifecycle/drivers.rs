use super::*;

/// Platform-independent virtual Vulkan swapchain lifecycle and state machine shared
/// between `hook_video` (Windows) and `vk_layer` (Linux).
///
/// Manages swapchain image handles, status transitions (`Optimal` / `Suboptimal` /
/// `OutOfDate`), round-robin slot acquisition/release/retirement via [`VirtualSlotRing`],
/// per-queue-family command-pool lifecycle, present-slot preparation, and present
/// sequence tracking.
pub struct VirtualSwapchainCore<Q, P, E> {
    images: Vec<VkImage>,
    extent: SwapchainExtent,
    image_usage: VkFlags,
    is_concurrent: bool,
    suboptimal: bool,
    destroyed: bool,
    present_queue: Option<Q>,
    cmd_pool: Option<(u32, P)>,
    cmd_entries: Vec<E>,
    ring: VirtualSlotRing,
    present_seq: u32,
}

impl<Q: Copy, P, E: Copy> VirtualSwapchainCore<Q, P, E> {
    /// Creates a new active virtual swapchain state machine for `images`.
    pub fn new(images: Vec<VkImage>, image_usage: VkFlags, is_concurrent: bool) -> Self {
        Self::with_extent(
            images,
            SwapchainExtent::default(),
            image_usage,
            is_concurrent,
        )
    }

    /// Creates a new active virtual swapchain state machine with an explicit surface extent.
    pub fn with_extent(
        images: Vec<VkImage>,
        extent: SwapchainExtent,
        image_usage: VkFlags,
        is_concurrent: bool,
    ) -> Self {
        let slot_count = images.len();
        Self {
            images,
            extent,
            image_usage,
            is_concurrent,
            suboptimal: false,
            destroyed: false,
            present_queue: None,
            cmd_pool: None,
            cmd_entries: Vec::new(),
            ring: VirtualSlotRing::new(slot_count),
            present_seq: 0,
        }
    }

    /// Configured swapchain extent (`0x0` when created without an explicit extent).
    pub fn extent(&self) -> SwapchainExtent {
        self.extent
    }

    /// Returns `true` when `extent` matches the swapchain's configured extent.
    pub fn matches_extent(&self, extent: SwapchainExtent) -> bool {
        self.extent == extent
    }

    /// Retires the swapchain when a surface resize changes its extent away from a
    /// non-zero configured extent. Returns `true` if the resize triggered retirement.
    pub fn on_resize(&mut self, new_extent: SwapchainExtent) -> bool {
        if self.extent != SwapchainExtent::default() && self.extent != new_extent {
            self.retire();
            true
        } else {
            false
        }
    }

    /// Returns `true` after [`Self::destroy_with`] has torn down this swapchain.
    pub fn is_destroyed(&self) -> bool {
        self.destroyed
    }

    /// Counts of slots currently acquired, GPU-pending, and host-busy.
    pub fn in_flight_counts(&self) -> InFlightCounts {
        self.ring.in_flight_counts()
    }

    /// Folds a present submission outcome with the swapchain's current [`SwapchainStatus`].
    pub fn present_result(&self, submit_ok: bool) -> VkResult {
        self.status().present_result(submit_ok)
    }

    /// Backing `VkImage` handles owned by this virtual swapchain.
    pub fn images(&self) -> &[VkImage] {
        &self.images
    }

    /// Number of swapchain image slots.
    pub fn slot_count(&self) -> usize {
        self.ring.len()
    }

    /// Image usage flags configured on the backing images.
    pub fn image_usage(&self) -> VkFlags {
        self.image_usage
    }

    /// Whether backing images were created with `VK_SHARING_MODE_CONCURRENT`.
    pub fn is_concurrent(&self) -> bool {
        self.is_concurrent
    }

    /// Current health status (`OutOfDate` takes precedence over `Suboptimal`).
    pub fn status(&self) -> SwapchainStatus {
        if self.ring.is_retired() {
            SwapchainStatus::OutOfDate
        } else if self.suboptimal {
            SwapchainStatus::Suboptimal
        } else {
            SwapchainStatus::Optimal
        }
    }

    /// Returns `true` once the swapchain has been retired / marked out-of-date.
    pub fn is_retired(&self) -> bool {
        self.ring.is_retired()
    }

    /// Returns `true` when the swapchain is marked suboptimal (and not retired).
    pub fn is_suboptimal(&self) -> bool {
        self.suboptimal && !self.ring.is_retired()
    }

    /// Marks the swapchain retired so further acquires and presents fail with out-of-date.
    pub fn retire(&mut self) {
        self.ring.retire();
    }

    /// Marks the swapchain suboptimal (no-op if already retired).
    pub fn mark_suboptimal(&mut self) {
        if !self.ring.is_retired() {
            self.suboptimal = true;
        }
    }

    /// Last queue observed presenting this swapchain, if any.
    pub fn present_queue(&self) -> Option<Q> {
        self.present_queue
    }

    /// Monotonic count of submitted presents (wraps on overflow).
    pub fn present_seq(&self) -> u32 {
        self.present_seq
    }

    /// Queue family index of the active command pool, if allocated.
    pub fn cmd_pool_family(&self) -> Option<u32> {
        self.cmd_pool.as_ref().map(|(f, _)| *f)
    }

    /// Slice of per-slot command entries for the active command pool (empty before first present).
    pub fn cmd_entries(&self) -> &[E] {
        &self.cmd_entries
    }

    /// Direct read-only access to per-slot states.
    pub fn slots(&self) -> &[SlotState] {
        self.ring.slots()
    }

    /// State of slot `idx`, or `None` if out of bounds.
    pub fn slot(&self, idx: usize) -> Option<SlotState> {
        self.ring.slot(idx)
    }

    /// High-level lifecycle phase of slot `idx`, or `None` if out of bounds.
    pub fn phase(&self, idx: usize) -> Option<SlotPhase> {
        self.ring.phase(idx)
    }

    /// Implements `vkGetSwapchainImagesKHR` count/array/`VK_INCOMPLETE` semantics.
    ///
    /// # Safety
    /// Same pointer validity requirements as [`copy_swapchain_images`].
    pub unsafe fn get_swapchain_images(
        &self,
        p_count: *mut u32,
        p_images: *mut VkImage,
    ) -> VkResult {
        // SAFETY: Caller guarantees `p_count` and `p_images` follow `vkGetSwapchainImagesKHR` pointer contracts.
        unsafe { copy_swapchain_images(&self.images, p_count, p_images) }
    }

    /// Marks `idx` as released by the host compositor (`host_busy = false`).
    pub fn mark_host_released(&mut self, idx: usize) {
        self.ring.mark_host_released(idx);
    }

    /// Reclaims any `gpu_pending` slots whose fence/sync has signaled.
    pub fn reclaim_gpu_slots(&mut self, mut is_signaled: impl FnMut(usize, Option<E>) -> bool) {
        let cmd_entries = &self.cmd_entries;
        self.ring
            .reclaim_gpu_slots(|i| is_signaled(i, cmd_entries.get(i).copied()));
    }

    /// Acquires the next available slot round-robin, marking it `acquired`.
    pub fn try_acquire(
        &mut self,
        check_external_busy: bool,
        is_external_busy: impl FnMut(usize) -> bool,
        try_reclaim_gpu: impl FnMut(usize) -> bool,
    ) -> Option<usize> {
        self.ring
            .try_acquire(check_external_busy, is_external_busy, try_reclaim_gpu)
    }

    /// Clears `acquired` on `idx` when an acquire sync submit or pre-present check fails.
    pub fn cancel_acquired(&mut self, idx: usize) {
        self.ring.cancel_acquired(idx);
    }

    /// Checks whether `idx` is valid and presentable; clears `acquired` when retired or
    /// `extra_invalid` is `true`.
    pub fn check_presentable(&mut self, idx: usize, extra_invalid: bool) -> bool {
        self.ring.check_presentable(idx, extra_invalid)
    }

    /// Ensures a command pool and per-slot command entries exist for `queue_family`,
    /// tearing down and recreating any pool previously bound to a different queue family.
    pub fn ensure_cmd_pool<B>(&mut self, backend: &mut B, queue_family: u32) -> bool
    where
        B: CommandPoolBackend<Pool = P, Entry = E>,
    {
        if self
            .cmd_pool
            .as_ref()
            .is_some_and(|(f, _)| *f == queue_family)
        {
            return true;
        }
        self.destroy_cmd_pool(backend);
        let slot_count = self.ring.len();
        let Some((pool, entries)) = backend.create_pool(queue_family, slot_count) else {
            return false;
        };
        if entries.len() != slot_count {
            backend.destroy_pool(pool, entries, &[]);
            return false;
        }
        self.cmd_pool = Some((queue_family, pool));
        self.cmd_entries = entries;
        true
    }

    /// Waits for any in-flight GPU submissions and destroys the active command pool, if any.
    pub fn destroy_cmd_pool<B>(&mut self, backend: &mut B)
    where
        B: CommandPoolBackend<Pool = P, Entry = E>,
    {
        if let Some((_, old_pool)) = self.cmd_pool.take() {
            let pending: Vec<usize> = self.ring.pending_gpu_indices().collect();
            let old_entries = std::mem::take(&mut self.cmd_entries);
            backend.destroy_pool(old_pool, old_entries, &pending);
            self.ring.clear_all_gpu_pending();
        }
    }

    /// Retires the swapchain, drains/destroys its command pool via `pool_backend`, invokes
    /// `destroy_resources` with the owned backing `VkImage` slice, and clears `images` and
    /// per-slot state. Idempotent: subsequent calls are no-ops.
    pub fn destroy_with<B>(
        &mut self,
        pool_backend: &mut B,
        destroy_resources: impl FnOnce(&[VkImage]),
    ) where
        B: CommandPoolBackend<Pool = P, Entry = E>,
    {
        if self.destroyed {
            return;
        }
        self.retire();
        self.destroy_cmd_pool(pool_backend);
        destroy_resources(&self.images);
        self.images.clear();
        self.ring.clear_all_states();
        self.destroyed = true;
    }

    /// Validates that `slot_idx` is presentable, records `queue` as the presenting queue,
    /// ensures a command pool exists for `queue_family`, and returns a [`PresentSlotPlan`]
    /// for unlocked barrier recording and queue submission.
    ///
    /// On failure (retired, `extra_invalid`, out-of-bounds, or pool creation failure),
    /// clears `acquired` on `slot_idx` and returns `None`.
    pub fn prepare_present<B>(
        &mut self,
        backend: &mut B,
        slot_idx: usize,
        queue_family: u32,
        queue: Q,
        extra_invalid: bool,
    ) -> Option<PresentSlotPlan<E>>
    where
        B: CommandPoolBackend<Pool = P, Entry = E>,
    {
        if !self.ring.check_presentable(slot_idx, extra_invalid) {
            return None;
        }
        self.present_queue = Some(queue);
        if !self.ensure_cmd_pool(backend, queue_family) {
            self.ring.cancel_acquired(slot_idx);
            return None;
        }
        let (Some(image), Some(cmd_entry)) = (
            self.images.get(slot_idx).copied(),
            self.cmd_entries.get(slot_idx).copied(),
        ) else {
            self.ring.cancel_acquired(slot_idx);
            return None;
        };
        let gpu_pending = self.ring.slot(slot_idx).is_some_and(|s| s.gpu_pending);
        Some(PresentSlotPlan {
            slot_idx,
            image,
            cmd_entry,
            queue_family,
            image_usage: self.image_usage,
            is_concurrent: self.is_concurrent,
            gpu_pending,
        })
    }

    /// Completes a present on `slot_idx`: always clears `acquired`; when `submitted` is
    /// `true` and `slot_idx` is in bounds, updates `gpu_pending`/`host_busy` and
    /// increments `present_seq`.
    pub fn complete_present(
        &mut self,
        slot_idx: usize,
        submitted: bool,
        gpu_pending: bool,
        host_busy: bool,
    ) {
        if slot_idx >= self.ring.len() {
            return;
        }
        self.ring
            .finish_present(slot_idx, submitted, gpu_pending, host_busy);
        if submitted {
            self.present_seq = self.present_seq.wrapping_add(1);
        }
    }
}

/// Platform backend for recording and submitting a virtual swapchain's
/// `PRESENT_SRC_KHR -> GENERAL` + external release barrier outside the swapchain lock.
pub trait PresentBarrierBackend {
    /// Platform-specific payload returned on successful submission.
    type Output;

    /// Waits for the previous GPU submission on this slot when `plan.gpu_pending` is
    /// `true`. Called before entering the queue submit lock. Returns `false` if waiting
    /// failed or timed out.
    fn wait_previous_gpu(&mut self) -> bool {
        true
    }

    /// Runs `f` while holding the per-queue submit lock (or directly if the caller
    /// already holds it).
    fn with_submit_lock<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        f(self)
    }

    /// Resets the slot's fence and command buffer and begins one-time-submit recording.
    fn reset_and_begin(&mut self) -> bool;

    /// Records the `PRESENT_SRC_KHR -> GENERAL` + external release barrier.
    fn record_barrier(&mut self, barrier: &PresentReleaseBarrier);

    /// Ends the command buffer, submits it to the presenting queue with `wait_stages`,
    /// and performs any post-submit export (e.g. `vkGetFenceFdKHR`).
    fn end_and_submit(&mut self, wait_stages: &PresentWaitStages) -> Option<Self::Output>;
}

/// Executes the shared virtual swapchain present-barrier sequence for `plan`:
/// 1. Waits on the previous GPU fence if `plan.gpu_pending` is set.
/// 2. Builds the narrowed [`PresentReleaseBarrier`] and [`PresentWaitStages`].
/// 3. Under `backend.with_submit_lock`, resets/begins the command buffer, records the
///    release barrier, ends recording, and submits to the presenting queue.
pub fn submit_present_release<E, B: PresentBarrierBackend>(
    plan: &PresentSlotPlan<E>,
    wait_count: u32,
    has_waits: bool,
    backend: &mut B,
) -> Option<B::Output> {
    if plan.gpu_pending && !backend.wait_previous_gpu() {
        return None;
    }
    let rel = plan.release_barrier();
    let wait_stages = PresentWaitStages::new(wait_count, has_waits, rel.src_stage_mask);
    backend.with_submit_lock(|b| {
        if !b.reset_and_begin() {
            return None;
        }
        b.record_barrier(&rel);
        b.end_and_submit(&wait_stages)
    })
}

/// Result of a single locked acquire attempt inside [`drive_acquire`].
pub enum AcquireAttempt<S, W> {
    /// A slot was acquired; `status` is `VK_SUCCESS` or `VK_SUBOPTIMAL_KHR`.
    Acquired {
        /// Index of the newly acquired swapchain slot.
        slot_idx: usize,
        /// Acquire status (`VK_SUCCESS` or `VK_SUBOPTIMAL_KHR`).
        status: VkResult,
        /// Platform-specific context forwarded to [`AcquireDriver::signal_acquire_sync`].
        signal_ctx: S,
    },
    /// No slot is currently free; caller may wait using `wait_ctx` and retry.
    Wait(W),
    /// Swapchain is retired, rejected, or disconnected; return `VK_ERROR_OUT_OF_DATE_KHR`.
    OutOfDate,
}

/// Platform driver for the shared `vkAcquireNextImage*KHR` retry, timeout, and
/// semaphore/fence signaling loop in [`drive_acquire`].
pub trait AcquireDriver {
    /// Context returned by [`Self::try_acquire_step`] and consumed by [`Self::signal_acquire_sync`].
    type SignalCtx;
    /// Context returned by [`Self::try_acquire_step`] and consumed by [`Self::wait_for_slot`].
    type WaitCtx;

    /// Attempts to acquire a free slot (typically under the swapchain state lock).
    fn try_acquire_step(
        &mut self,
        start: Instant,
        timeout_ns: u64,
    ) -> AcquireAttempt<Self::SignalCtx, Self::WaitCtx>;

    /// Waits for a slot to become available up to `deadline`. Returns `false` if the
    /// deadline expired before waiting could start.
    fn wait_for_slot(&mut self, wait_ctx: Self::WaitCtx, deadline: Option<Instant>) -> bool;

    /// Submits an empty queue sync to signal `semaphore` and/or `fence` (called only
    /// when `semaphore != 0 || fence != 0`).
    fn signal_acquire_sync(
        &mut self,
        signal_ctx: Self::SignalCtx,
        semaphore: u64,
        fence: u64,
    ) -> VkResult;

    /// Rolls back `acquired` on `slot_idx` when `signal_acquire_sync` fails.
    fn cancel_acquired(&mut self, slot_idx: usize);
}

/// Drives the shared `vkAcquireNextImage*KHR` state machine: validates `out_index`,
/// loops `try_acquire_step` / `wait_for_slot` with `VK_NOT_READY` and `VK_TIMEOUT`
/// semantics, signals `semaphore`/`fence` with rollback on failure, and writes
/// `*out_index`.
///
/// # Safety
/// If `out_index` is non-null, it must be valid for a single `u32` write.
pub unsafe fn drive_acquire<D: AcquireDriver>(
    driver: &mut D,
    timeout_ns: u64,
    semaphore: u64,
    fence: u64,
    out_index: *mut u32,
) -> VkResult {
    if out_index.is_null() {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    let start = Instant::now();
    let deadline = acquire_deadline(start, timeout_ns);

    let (slot_idx, status, signal_ctx) = loop {
        match driver.try_acquire_step(start, timeout_ns) {
            AcquireAttempt::Acquired {
                slot_idx,
                status,
                signal_ctx,
            } => break (slot_idx, status, signal_ctx),
            AcquireAttempt::OutOfDate => return VK_ERROR_OUT_OF_DATE_KHR,
            AcquireAttempt::Wait(wait_ctx) => {
                if timeout_ns == 0 {
                    return VK_NOT_READY;
                }
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    return VK_TIMEOUT;
                }
                if !driver.wait_for_slot(wait_ctx, deadline) {
                    return VK_TIMEOUT;
                }
            }
        }
    };

    if semaphore != 0 || fence != 0 {
        let sync_res = driver.signal_acquire_sync(signal_ctx, semaphore, fence);
        if sync_res != VK_SUCCESS {
            driver.cancel_acquired(slot_idx);
            return sync_res;
        }
    }

    // SAFETY: Caller guarantees `out_index` is valid and writable when non-null.
    unsafe { *out_index = slot_idx as u32 };
    status
}

/// One virtual swapchain entry inside a multi-swapchain `vkQueuePresentKHR` batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentBatchItem {
    /// Original index inside the caller's `pSwapchains` / `pImageIndices` / `pResults` arrays.
    pub batch_index: usize,
    /// Virtual swapchain handle being presented.
    pub swapchain: VkSwapchainKHR,
    /// Image slot index being presented.
    pub image_index: usize,
}

/// Outcome of presenting one virtual swapchain item inside [`drive_present_batch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentVirtualOutcome {
    /// Vulkan `VkResult` produced for this virtual swapchain.
    pub result: VkResult,
    /// Whether this step consumed the batch's pending wait semaphores.
    pub consumed_waits: bool,
    /// Optional completion semaphore carried forward to the next batch item.
    pub next_semaphore: Option<VkSemaphore>,
}

/// Platform backend for orchestrating a mixed virtual + real `vkQueuePresentKHR` batch
/// via [`drive_present_batch`].
pub trait PresentBatchBackend {
    /// Presents one virtual swapchain item with the current step's wait semaphores.
    fn present_virtual(
        &mut self,
        item: PresentBatchItem,
        wait_count: u32,
        wait_semaphores: *const VkSemaphore,
        need_signal_sem: bool,
    ) -> PresentVirtualOutcome;

    /// Forwards all non-virtual swapchains in the batch to the real ICD `vkQueuePresentKHR`.
    fn present_real(
        &mut self,
        swapchains: &[VkSwapchainKHR],
        image_indices: &[u32],
        results_out: *mut VkResult,
        wait_count: u32,
        wait_semaphores: *const VkSemaphore,
    ) -> VkResult;
}

/// Drives a mixed virtual + real `vkQueuePresentKHR` batch:
/// 1. Presents every virtual swapchain in `virtual_items`, chaining wait/done semaphores
///    via [`PresentWaitChain`] so the game's wait semaphores are consumed exactly once.
/// 2. If `real_indices` is non-empty, gathers the real swapchains/image indices and
///    forwards them to `backend.present_real`, scattering per-swapchain results back into
///    `p_results`.
/// 3. Folds all results with [`merge_present_result`].
///
/// # Safety
/// For every index `i` in `virtual_items` (via `batch_index`) and `real_indices`,
/// `p_swapchains.add(i)` and `p_image_indices.add(i)` must be valid for reads, and if
/// `p_results` is non-null, `p_results.add(i)` must be valid for writes. If `orig_waits`
/// is non-null, it must be valid for `orig_wait_count` reads for the duration of this call.
#[expect(
    clippy::too_many_arguments,
    reason = "FFI Vulkan present batch pointers forwarded directly to backend"
)]
pub unsafe fn drive_present_batch<B: PresentBatchBackend>(
    virtual_items: &[PresentBatchItem],
    real_indices: &[usize],
    p_swapchains: *const VkSwapchainKHR,
    p_image_indices: *const u32,
    p_results: *mut VkResult,
    orig_wait_count: u32,
    orig_waits: *const VkSemaphore,
    backend: &mut B,
) -> VkResult {
    let mut overall_res = VK_SUCCESS;
    let mut wait_chain = PresentWaitChain::new(orig_wait_count, orig_waits);
    let has_real = !real_indices.is_empty();

    for (v_pos, &item) in virtual_items.iter().enumerate() {
        let need_signal_sem =
            PresentWaitChain::needs_signal_sem(v_pos, virtual_items.len(), has_real);
        let step = wait_chain.begin_step();
        let (wait_cnt, wait_ptr) = step.waits();
        let outcome = backend.present_virtual(item, wait_cnt, wait_ptr, need_signal_sem);
        wait_chain.finish_step(step, outcome.consumed_waits, outcome.next_semaphore);
        if !p_results.is_null() {
            // SAFETY: Caller guarantees `p_results` has `items.len()` writable entries when non-null.
            unsafe { *p_results.add(item.batch_index) = outcome.result };
        }
        overall_res = merge_present_result(overall_res, outcome.result);
    }

    if has_real {
        const STACK_REAL: usize = 8;
        let count = real_indices.len();
        let need_results = !p_results.is_null();

        let mut stack_scs = [0 as VkSwapchainKHR; STACK_REAL];
        let mut stack_imgs = [0u32; STACK_REAL];
        let mut stack_results = [VK_SUCCESS; STACK_REAL];
        let mut heap_scs = Vec::new();
        let mut heap_imgs = Vec::new();
        let mut heap_results = Vec::new();

        let (real_scs, real_imgs): (&mut [VkSwapchainKHR], &mut [u32]) = if count <= STACK_REAL {
            let scs = stack_scs.get_mut(..count).unwrap_or(&mut []);
            let imgs = stack_imgs.get_mut(..count).unwrap_or(&mut []);
            (scs, imgs)
        } else {
            heap_scs.resize(count, 0);
            heap_imgs.resize(count, 0);
            (heap_scs.as_mut_slice(), heap_imgs.as_mut_slice())
        };
        for (dst_sc, &i) in real_scs.iter_mut().zip(real_indices.iter()) {
            // SAFETY: Caller guarantees `p_swapchains` has `count` readable entries.
            *dst_sc = unsafe { *p_swapchains.add(i) };
        }
        for (dst_img, &i) in real_imgs.iter_mut().zip(real_indices.iter()) {
            // SAFETY: Caller guarantees `p_image_indices` has `count` readable entries.
            *dst_img = unsafe { *p_image_indices.add(i) };
        }
        let real_results: &mut [VkResult] = if !need_results {
            &mut []
        } else if count <= STACK_REAL {
            stack_results.get_mut(..count).unwrap_or(&mut [])
        } else {
            heap_results.resize(count, VK_SUCCESS);
            heap_results.as_mut_slice()
        };
        let real_step = wait_chain.begin_step();
        let (wait_cnt, wait_ptr) = real_step.waits();
        let results_ptr = if need_results {
            real_results.as_mut_ptr()
        } else {
            std::ptr::null_mut()
        };
        let real_res = backend.present_real(real_scs, real_imgs, results_ptr, wait_cnt, wait_ptr);
        if need_results {
            for (&orig_i, &r) in real_indices.iter().zip(real_results.iter()) {
                // SAFETY: Caller guarantees `p_results` has `items.len()` writable entries when non-null.
                unsafe { *p_results.add(orig_i) = r };
            }
        }
        overall_res = merge_present_result(overall_res, real_res);
    }

    overall_res
}
