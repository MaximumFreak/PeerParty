//! Acquire driver and presentability checks for virtual Vulkan swapchains.

use super::*;

struct WinSignalCtx {
    queue: Option<usize>,
    default_family: Option<u32>,
    submit_fn: unsafe extern "system" fn(usize, u32, *const SubmitInfo, u64) -> i32,
}

struct WinWaitCtx {
    wait_info: capture::SlotWaitInfo,
    release_sem: u64,
    wait_semaphores:
        Option<unsafe extern "system" fn(usize, *const vkcapture::SemaphoreWaitInfo, u64) -> i32>,
    allow_busy_fallback: bool,
}

struct WinAcquireDriver {
    dev: usize,
    swapchain: u64,
    cap_deadline: Instant,
    reading_yields: u32,
    /// Set once `swapchain` is confirmed virtual under `STATE.world`, avoiding a
    /// separate pre-check mutex acquisition on every acquire call.
    saw_virtual: bool,
}

impl AcquireDriver for WinAcquireDriver {
    type SignalCtx = WinSignalCtx;
    type WaitCtx = WinWaitCtx;

    fn try_acquire_step(
        &mut self,
        start: Instant,
        timeout_ns: u64,
    ) -> AcquireAttempt<Self::SignalCtx, Self::WaitCtx> {
        let mut w = crate::sys::lock(&STATE.world);
        let world = &mut *w;
        let Some(vsc) = world.virtual_swaps.get_mut(&self.swapchain) else {
            return AcquireAttempt::OutOfDate;
        };
        self.saw_virtual = true;
        if vsc.core.is_retired() || capture::pixels() {
            return AcquireAttempt::OutOfDate;
        }
        let Some(d) = world.devices.get_mut(&self.dev) else {
            return AcquireAttempt::OutOfDate;
        };
        if d.funcs.is_none() {
            d.funcs = super::super::funcs(self.dev);
        }
        let Some(fx) = d.funcs.as_ref() else {
            return AcquireAttempt::OutOfDate;
        };
        vsc.reclaim_gpu_slots(fx);

        let generation = vsc.ring.generation;
        let released = vsc.ring.released();
        let snap = capture::ring_slot_snapshot(generation, released);
        let live = snap.compositor_live;
        let allow_busy_fallback = should_allow_busy_fallback(timeout_ns, start.elapsed());
        if let Some(idx) = vsc.core.try_acquire(
            live && !allow_busy_fallback,
            |s| snap.is_slot_busy(s),
            |_| false,
        ) {
            let queue = vsc.core.present_queue().or_else(|| {
                world
                    .queues
                    .iter()
                    .find(|(_, (qdev, _))| *qdev == self.dev)
                    .map(|(&q, _)| q)
            });
            AcquireAttempt::Acquired {
                slot_idx: idx,
                status: vsc.core.status().vk_result(),
                signal_ctx: WinSignalCtx {
                    queue,
                    default_family: d.default_queue_family,
                    submit_fn: fx.submit,
                },
            }
        } else {
            let wait_info = if live && !allow_busy_fallback {
                let core = &vsc.core;
                capture::slot_wait_info_for(
                    generation,
                    core.images().len(),
                    |s| {
                        core.slot(s)
                            .is_some_and(|st| !st.acquired && !st.gpu_pending)
                    },
                    released,
                )
            } else {
                capture::SlotWaitInfo::default()
            };
            let wait_semaphores = d
                .capture
                .as_ref()
                .and_then(|c| c.more.as_ref())
                .and_then(|m| m.wait_semaphores);
            AcquireAttempt::Wait(WinWaitCtx {
                wait_info,
                release_sem: vsc.release_sem,
                wait_semaphores,
                allow_busy_fallback,
            })
        }
    }

    fn wait_for_slot(&mut self, wait_ctx: Self::WaitCtx, deadline: Option<Instant>) -> bool {
        const SEM_WAIT_SLICE_NS: u64 = 10_000_000;
        if !wait_ctx.allow_busy_fallback
            && let Some(target_val) = wait_ctx.wait_info.min_release_fence
            && wait_ctx.release_sem != 0
            && let Some(wait_fn) = wait_ctx.wait_semaphores
            && let Some(wait_lock) = fence_wait_lock(self.dev)
        {
            let mut rem_ns = capped_wait_timeout_ns(deadline, self.cap_deadline, Instant::now());
            if rem_ns > 0 {
                self.reading_yields = 0;
                let info = vkcapture::SemaphoreWaitInfo {
                    s_type: VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
                    next: 0,
                    flags: VK_SEMAPHORE_WAIT_ANY_BIT,
                    semaphore_count: 1,
                    semaphores: &wait_ctx.release_sem,
                    values: &target_val,
                };
                while rem_ns > 0 {
                    let slice_ns = rem_ns.min(SEM_WAIT_SLICE_NS);
                    // Acquire `fence_wait_lock` BEFORE `STATE.world` (matching `forget_swapchain`)
                    // so `vsc.destroy` cannot destroy `release_sem` during `vkWaitSemaphores`.
                    let _wait_guard = crate::sys::lock(&wait_lock);
                    let still_live = {
                        let w = crate::sys::lock(&STATE.world);
                        w.virtual_swaps.get(&self.swapchain).is_some_and(|vsc| {
                            !vsc.core.is_retired() && vsc.release_sem == wait_ctx.release_sem
                        })
                    };
                    if !still_live {
                        return true;
                    }
                    // SAFETY: `self.dev` and `info` are valid for `vkWaitSemaphores`, and
                    // `_wait_guard` prevents concurrent destruction of `release_sem`.
                    let res = unsafe { wait_fn(self.dev, &info, slice_ns) };
                    drop(_wait_guard);
                    if res == VK_SUCCESS {
                        return true;
                    }
                    if res != VK_TIMEOUT {
                        break;
                    }
                    rem_ns = capped_wait_timeout_ns(deadline, self.cap_deadline, Instant::now());
                }
                if rem_ns == 0 {
                    return true;
                }
            }
        }
        if wait_ctx.wait_info.has_reading_only && self.reading_yields < 4 {
            self.reading_yields += 1;
            std::thread::yield_now();
        } else {
            let max_sleep = Duration::from_millis(1);
            let sleep_dur = deadline.map_or(max_sleep, |d| {
                max_sleep.min(d.saturating_duration_since(Instant::now()))
            });
            if !sleep_dur.is_zero() {
                std::thread::sleep(sleep_dur);
            }
        }
        true
    }

    fn signal_acquire_sync(&mut self, ctx: Self::SignalCtx, semaphore: u64, fence: u64) -> i32 {
        let queue = match ctx.queue {
            Some(q) if q != 0 => q,
            _ => {
                let mut q = 0usize;
                if let Some(fam) = ctx.default_family {
                    let get_q_pfn = real_for(Some(self.dev), DispatchFn::GetQueue);
                    if get_q_pfn != 0 {
                        // SAFETY: `vkGetDeviceQueue` entry point matches `GetQueue`.
                        let get_q: GetQueue = unsafe { std::mem::transmute(get_q_pfn) };
                        // SAFETY: `self.dev`, `fam`, and `q` are valid for `vkGetDeviceQueue`.
                        unsafe { get_q(self.dev, fam, 0, &mut q) };
                        if q != 0 {
                            crate::video::vulkan::hooks::note_queue(&mut q, self.dev, fam);
                        }
                    }
                }
                q
            }
        };
        if queue == 0 {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        let submit_info = empty_signal_raw_submit_info(&semaphore);
        with_queue_submit_lock(queue, || {
            if semaphore != 0 {
                // SAFETY: Queue submit lock is held and `submit_info` references the caller's semaphore.
                unsafe { (ctx.submit_fn)(queue, 1, &submit_info, fence) }
            } else {
                // SAFETY: Queue submit lock is held; empty submit signals `fence`.
                unsafe { (ctx.submit_fn)(queue, 0, std::ptr::null(), fence) }
            }
        })
    }

    fn cancel_acquired(&mut self, slot_idx: usize) {
        let mut w = crate::sys::lock(&STATE.world);
        if let Some(vsc) = w.virtual_swaps.get_mut(&self.swapchain) {
            vsc.core.cancel_acquired(slot_idx);
        }
    }
}

/// Handles `vkAcquireNextImageKHR` / `vkAcquireNextImage2KHR` when `swapchain` is virtual.
/// Returns `None` if `swapchain` is a real WSI swapchain.
///
/// # Safety
/// `out_index` must be a valid writable pointer for a `u32` (or null only if unsupported).
pub(in crate::video::vulkan) unsafe fn acquire(
    dev: usize,
    swapchain: u64,
    timeout: u64,
    semaphore: u64,
    fence: u64,
    out_index: *mut u32,
) -> Option<i32> {
    if !HAS_VIRTUAL_SWAPCHAIN.load(Ordering::Acquire) {
        return None;
    }
    let mut driver = WinAcquireDriver {
        dev,
        swapchain,
        cap_deadline: Instant::now() + Duration::from_millis(SLOT_WAIT_CAP_MS),
        reading_yields: 0,
        saw_virtual: false,
    };
    // SAFETY: Caller guarantees `out_index` is valid writable storage for `drive_acquire`.
    let res = unsafe { drive_acquire(&mut driver, timeout, semaphore, fence, out_index) };
    driver.saw_virtual.then_some(res)
}

/// Pre-checks whether `swapchain`/`slot_idx` is still active and eligible for virtual
/// presentation before the overlay draws into it. When retired or pixel mode toggled on,
/// clears `acquired` so the caller can return `VK_ERROR_OUT_OF_DATE_KHR` without drawing
/// or consuming the game's wait semaphores.
pub(in crate::video::vulkan) fn check_presentable(swapchain: u64, slot_idx: usize) -> bool {
    let mut w = crate::sys::lock(&STATE.world);
    let Some(vsc) = w.virtual_swaps.get_mut(&swapchain) else {
        return false;
    };
    vsc.core.check_presentable(slot_idx, capture::pixels())
}
