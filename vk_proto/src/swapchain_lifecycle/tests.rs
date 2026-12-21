use super::*;
use crate::vk_ffi::{
    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_IMAGE_USAGE_STORAGE_BIT, VK_QUEUE_FAMILY_IGNORED,
};
use peerparty_protocol::frame_ring::SLOTS;
use std::ptr;

#[test]
fn acquire_deadline_handles_zero_infinite_and_finite_timeouts() {
    let now = Instant::now();
    assert!(acquire_deadline(now, 0).is_none());
    assert!(acquire_deadline(now, u64::MAX).is_none());
    let d = acquire_deadline(now, 5_000_000).expect("finite timeout");
    assert!(d >= now + Duration::from_millis(5));
}

#[test]
fn pick_virtual_slot_rotates_and_respects_busy_and_fallback() {
    let mut slots = [SlotState::default(); 3];
    assert_eq!(
        pick_virtual_slot(&slots, 0, true, false, |_| false),
        Some(0)
    );
    assert_eq!(
        pick_virtual_slot(&slots, 1, true, false, |_| false),
        Some(1)
    );
    assert_eq!(
        pick_virtual_slot(&slots, 2, true, false, |_| false),
        Some(2)
    );
    assert_eq!(
        pick_virtual_slot(&slots, 5, true, false, |_| false),
        Some(2)
    );

    slots[0].acquired = true;
    slots[1].gpu_pending = true;
    assert_eq!(
        pick_virtual_slot(&slots, 0, true, false, |_| false),
        Some(2)
    );
    assert_eq!(pick_virtual_slot(&slots, 0, true, false, |s| s == 2), None);
    assert_eq!(
        pick_virtual_slot(&slots, 0, true, true, |s| s == 2),
        Some(2)
    );
    assert_eq!(
        pick_virtual_slot(&slots, 0, false, false, |s| s == 2),
        Some(2)
    );

    slots[2].host_busy = true;
    assert_eq!(pick_virtual_slot(&slots, 0, true, true, |_| false), None);

    slots[2].host_busy = false;
    slots[2].acquired = true;
    assert_eq!(pick_virtual_slot(&slots, 0, true, true, |_| false), None);
    assert_eq!(pick_virtual_slot(&[], 0, false, true, |_| false), None);
}

#[test]
fn virtual_slot_ring_lifecycle_linux_host_busy_and_gpu_reclaim() {
    let mut ring = VirtualSlotRing::new(3);
    assert_eq!(ring.len(), 3);
    assert!(!ring.is_empty());
    assert_eq!(ring.phase(0), Some(SlotPhase::Free));
    assert_eq!(ring.phase(3), None);

    // Acquire -> Submitted (gpu_pending + host_busy) across all 3 slots.
    for expected in 0..3 {
        let idx = ring
            .try_acquire(false, |_| false, |_| false)
            .expect("free slot");
        assert_eq!(idx, expected);
        assert_eq!(ring.phase(idx), Some(SlotPhase::Acquired));
        assert!(ring.check_presentable(idx, false));
        ring.finish_present(idx, true, true, true);
        assert_eq!(ring.phase(idx), Some(SlotPhase::Submitted));
    }

    // All slots pending -> cannot acquire.
    assert_eq!(ring.try_acquire(false, |_| false, |_| true), None);

    // Reclaim GPU on slot 1 -> transitions Submitted -> Presented (still host_busy).
    ring.reclaim_gpu_slots(|i| i == 1);
    assert_eq!(ring.phase(1), Some(SlotPhase::Presented));
    assert_eq!(ring.try_acquire(false, |_| false, |_| false), None);

    // Host releases slot 1 -> Free and acquirable.
    ring.mark_host_released(1);
    assert_eq!(ring.phase(1), Some(SlotPhase::Free));
    assert_eq!(ring.try_acquire(false, |_| false, |_| false), Some(1));
    assert_eq!(ring.next_idx(), 2);

    // Cancel acquired returns slot 1 to Free.
    ring.cancel_acquired(1);
    assert_eq!(ring.phase(1), Some(SlotPhase::Free));

    // Lazy GPU reclaim inside try_acquire works once host_busy is cleared.
    ring.mark_host_released(2);
    assert_eq!(ring.phase(2), Some(SlotPhase::Submitted));
    assert_eq!(ring.try_acquire(false, |_| false, |i| i == 2), Some(2));
    assert_eq!(ring.phase(2), Some(SlotPhase::Acquired));

    // Already-signaled sync_fd (-1 on Linux): submitted with gpu_pending=false, host_busy=true.
    ring.finish_present(2, true, false, true);
    assert_eq!(ring.phase(2), Some(SlotPhase::Presented));
}

#[test]
fn virtual_slot_ring_lifecycle_windows_external_busy_cancel_and_retire() {
    let mut ring = VirtualSlotRing::new(3);

    // Acquire slot 0, then fail submit -> acquired cleared without marking gpu_pending.
    let s0 = ring
        .try_acquire(true, |_| false, |_| false)
        .expect("slot 0");
    assert_eq!(s0, 0);
    ring.finish_present(s0, false, true, false);
    assert_eq!(ring.phase(0), Some(SlotPhase::Free));

    // External compositor holds slot 1 -> skipped when check_external_busy=true.
    let s2 = ring
        .try_acquire(true, |i| i == 1, |_| false)
        .expect("slot 2");
    assert_eq!(s2, 2);
    ring.finish_present(s2, true, true, false);
    assert_eq!(ring.pending_gpu_indices().collect::<Vec<_>>(), vec![2]);

    // Slot 0 acquired, slot 2 gpu_pending, slot 1 externally busy -> None without fallback.
    let s0_again = ring
        .try_acquire(true, |i| i == 1, |_| false)
        .expect("slot 0");
    assert_eq!(s0_again, 0);
    assert_eq!(ring.try_acquire(true, |i| i == 1, |_| false), None);

    // Busy fallback (check_external_busy=false) acquires slot 1.
    assert_eq!(ring.try_acquire(false, |i| i == 1, |_| false), Some(1));

    // Extra-invalid (e.g. pixel mode) clears acquired and returns false.
    assert!(!ring.check_presentable(1, true));
    assert_eq!(ring.phase(1), Some(SlotPhase::Free));

    // Clearing all GPU pending empties pending_gpu_indices.
    ring.clear_all_gpu_pending();
    assert!(ring.pending_gpu_indices().next().is_none());

    // Retiring blocks further acquires and presentability and marks all phases Retired.
    ring.retire();
    assert!(ring.is_retired());
    assert_eq!(ring.phase(0), Some(SlotPhase::Retired));
    assert!(!ring.check_presentable(0, false));
    assert_eq!(ring.slot(0).map(|s| s.acquired), Some(false));
    assert_eq!(ring.try_acquire(false, |_| false, |_| true), None);

    // Out-of-bounds indices are safe no-ops.
    assert!(!ring.check_presentable(99, false));
    ring.cancel_acquired(99);
    ring.mark_host_released(99);
    ring.finish_present(99, true, true, true);
}

#[test]
fn virtual_slot_ring_resize_retire_recreate_transition() {
    let mut old_ring = VirtualSlotRing::new(SLOTS);
    let s0 = old_ring
        .try_acquire(false, |_| false, |_| false)
        .expect("old slot 0");
    assert_eq!(s0, 0);
    old_ring.finish_present(s0, true, true, true);
    let s1 = old_ring
        .try_acquire(false, |_| false, |_| false)
        .expect("old slot 1");
    assert_eq!(s1, 1);

    // Swapchain resize retires old_ring while s1 is acquired and s0 is in-flight.
    old_ring.retire();
    assert!(old_ring.is_retired());
    assert!(!old_ring.check_presentable(s1, false));
    assert_eq!(old_ring.slot(s1).map(|s| s.acquired), Some(false));
    assert_eq!(old_ring.try_acquire(false, |_| false, |_| true), None);

    // Replacement swapchain starts cleanly at slot 0.
    let mut new_ring = VirtualSlotRing::new(SLOTS);
    assert_eq!(new_ring.next_idx(), 0);
    assert_eq!(new_ring.try_acquire(false, |_| false, |_| false), Some(0));
}

pub(super) struct MockPoolBackend {
    pub(super) next_pool_id: u64,
    pub(super) fail_create: bool,
    pub(super) short_entries: bool,
    pub(super) created: Vec<(u32, u64)>,
    pub(super) destroyed: Vec<(u64, Vec<usize>)>,
}

impl MockPoolBackend {
    pub(super) fn new() -> Self {
        Self {
            next_pool_id: 1,
            fail_create: false,
            short_entries: false,
            created: Vec::new(),
            destroyed: Vec::new(),
        }
    }
}

impl CommandPoolBackend for MockPoolBackend {
    type Pool = u64;
    type Entry = u64;

    fn create_pool(
        &mut self,
        queue_family: u32,
        slot_count: usize,
    ) -> Option<(Self::Pool, Vec<Self::Entry>)> {
        if self.fail_create {
            return None;
        }
        let id = self.next_pool_id;
        self.next_pool_id += 1;
        self.created.push((queue_family, id));
        let count = if self.short_entries {
            slot_count.saturating_sub(1)
        } else {
            slot_count
        };
        let entries = (0..count).map(|i| id * 100 + i as u64).collect();
        Some((id, entries))
    }

    fn destroy_pool(
        &mut self,
        pool: Self::Pool,
        _entries: Vec<Self::Entry>,
        pending_gpu_slots: &[usize],
    ) {
        self.destroyed.push((pool, pending_gpu_slots.to_vec()));
    }
}

#[test]
fn virtual_swapchain_core_status_pool_and_present_lifecycle() {
    let mut core: VirtualSwapchainCore<usize, u64, u64> = VirtualSwapchainCore::new(
        vec![0x100, 0x200, 0x300],
        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_STORAGE_BIT,
        false,
    );
    let mut backend = MockPoolBackend::new();

    assert_eq!(core.slot_count(), 3);
    assert_eq!(core.images(), &[0x100, 0x200, 0x300]);
    assert_eq!(core.status(), SwapchainStatus::Optimal);
    assert_eq!(core.status().vk_result(), VK_SUCCESS);
    assert!(!core.is_suboptimal());
    assert!(!core.is_retired());
    assert_eq!(core.present_queue(), None);
    assert_eq!(core.cmd_pool_family(), None);
    assert_eq!(core.present_seq(), 0);

    // get_swapchain_images works directly from core.images.
    let mut img_out = [0u64; 3];
    let mut count = 3u32;
    assert_eq!(
        // SAFETY: Test passes valid writable `count` and `img_out` buffers.
        unsafe { core.get_swapchain_images(&mut count, img_out.as_mut_ptr()) },
        VK_SUCCESS
    );
    assert_eq!(img_out, [0x100, 0x200, 0x300]);

    // Acquire slot 0 and prepare present on family 2 -> creates pool 1 lazily.
    let s0 = core
        .try_acquire(false, |_| false, |_| false)
        .expect("slot 0");
    assert_eq!(s0, 0);
    let plan0 = core
        .prepare_present(&mut backend, s0, 2, 0xAAA, false)
        .expect("plan 0");
    assert_eq!(plan0.slot_idx, 0);
    assert_eq!(plan0.image, 0x100);
    assert_eq!(plan0.cmd_entry, 100);
    assert_eq!(plan0.queue_family, 2);
    assert!(!plan0.gpu_pending);
    assert_eq!(core.present_queue(), Some(0xAAA));
    assert_eq!(core.cmd_pool_family(), Some(2));
    assert_eq!(backend.created, vec![(2, 1)]);

    // Complete present on slot 0 -> gpu_pending=true, host_busy=true, seq=1.
    core.complete_present(s0, true, true, true);
    assert_eq!(core.present_seq(), 1);
    assert_eq!(core.phase(0), Some(SlotPhase::Submitted));

    // Failed present on slot 1 clears acquired without incrementing seq.
    let s1 = core
        .try_acquire(false, |_| false, |_| false)
        .expect("slot 1");
    assert_eq!(s1, 1);
    let plan1 = core
        .prepare_present(&mut backend, s1, 2, 0xAAA, false)
        .expect("plan 1");
    assert_eq!(plan1.cmd_entry, 101);
    // Same queue family reuses pool 1.
    assert_eq!(backend.created.len(), 1);
    core.complete_present(s1, false, true, true);
    assert_eq!(core.present_seq(), 1);
    assert_eq!(core.phase(1), Some(SlotPhase::Free));

    // Queue family switch (2 -> 5) destroys pool 1 with pending_gpu_slots=[0],
    // clears gpu_pending, and creates pool 2.
    let s2 = core
        .try_acquire(false, |_| false, |_| false)
        .expect("slot 2");
    assert_eq!(s2, 2);
    let plan2 = core
        .prepare_present(&mut backend, s2, 5, 0xBBB, false)
        .expect("plan 2");
    assert_eq!(plan2.cmd_entry, 202);
    assert_eq!(core.cmd_pool_family(), Some(5));
    assert_eq!(backend.destroyed, vec![(1, vec![0])]);
    assert_eq!(backend.created, vec![(2, 1), (5, 2)]);
    assert_eq!(core.phase(0), Some(SlotPhase::Presented));
    core.mark_host_released(0);
    assert_eq!(core.phase(0), Some(SlotPhase::Free));

    // Suboptimal -> OutOfDate precedence.
    core.mark_suboptimal();
    assert_eq!(core.status(), SwapchainStatus::Suboptimal);
    assert_eq!(core.status().vk_result(), VK_SUBOPTIMAL_KHR);
    assert!(core.is_suboptimal());

    // Pool creation failure on family switch cancels acquired and leaves no active pool.
    backend.fail_create = true;
    assert!(
        core.prepare_present(&mut backend, s2, 7, 0xCCC, false)
            .is_none()
    );
    assert_eq!(core.phase(s2), Some(SlotPhase::Free));
    assert_eq!(core.cmd_pool_family(), None);

    // Short entry allocation destroys malformed pool and cancels acquired.
    backend.fail_create = false;
    backend.short_entries = true;
    let s_retry = core.try_acquire(false, |_| false, |_| false).expect("slot");
    assert!(
        core.prepare_present(&mut backend, s_retry, 7, 0xCCC, false)
            .is_none()
    );
    assert_eq!(core.phase(s_retry), Some(SlotPhase::Free));
    assert_eq!(core.cmd_pool_family(), None);
    assert_eq!(backend.destroyed.last().map(|&(id, _)| id), Some(3));

    // Retiring overrides suboptimal and blocks acquire & present.
    core.retire();
    assert_eq!(core.status(), SwapchainStatus::OutOfDate);
    assert_eq!(core.status().vk_result(), VK_ERROR_OUT_OF_DATE_KHR);
    assert!(!core.is_suboptimal());
    core.mark_suboptimal();
    assert_eq!(core.status(), SwapchainStatus::OutOfDate);
    assert_eq!(core.try_acquire(false, |_| false, |_| true), None);

    // destroy_cmd_pool is idempotent.
    let destroyed_before = backend.destroyed.len();
    core.destroy_cmd_pool(&mut backend);
    assert_eq!(backend.destroyed.len(), destroyed_before);
}

struct MockBarrierBackend {
    wait_ok: bool,
    begin_ok: bool,
    submit_ok: bool,
    events: Vec<&'static str>,
    seen_src_family: Option<u32>,
    seen_wait_count: Option<u32>,
}

impl MockBarrierBackend {
    fn new() -> Self {
        Self {
            wait_ok: true,
            begin_ok: true,
            submit_ok: true,
            events: Vec::new(),
            seen_src_family: None,
            seen_wait_count: None,
        }
    }
}

impl PresentBarrierBackend for MockBarrierBackend {
    type Output = u64;

    fn wait_previous_gpu(&mut self) -> bool {
        self.events.push("wait");
        self.wait_ok
    }

    fn with_submit_lock<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.events.push("lock_enter");
        let out = f(self);
        self.events.push("lock_exit");
        out
    }

    fn reset_and_begin(&mut self) -> bool {
        self.events.push("begin");
        self.begin_ok
    }

    fn record_barrier(&mut self, barrier: &PresentReleaseBarrier) {
        self.events.push("barrier");
        self.seen_src_family = Some(barrier.barrier.src_queue_family_index);
    }

    fn end_and_submit(&mut self, wait_stages: &PresentWaitStages) -> Option<Self::Output> {
        self.events.push("submit");
        self.seen_wait_count = Some(wait_stages.count());
        self.submit_ok.then_some(0xF00D)
    }
}

#[test]
fn submit_present_release_orders_wait_lock_barrier_and_early_aborts() {
    let plan = PresentSlotPlan {
        slot_idx: 1,
        image: 0xABCD,
        cmd_entry: 42u64,
        queue_family: 3,
        image_usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        is_concurrent: false,
        gpu_pending: true,
    };

    // Full happy path with gpu_pending=true.
    let mut ok_backend = MockBarrierBackend::new();
    assert_eq!(
        submit_present_release(&plan, 2, true, &mut ok_backend),
        Some(0xF00D)
    );
    assert_eq!(
        ok_backend.events,
        vec![
            "wait",
            "lock_enter",
            "begin",
            "barrier",
            "submit",
            "lock_exit"
        ]
    );
    assert_eq!(ok_backend.seen_src_family, Some(3));
    assert_eq!(ok_backend.seen_wait_count, Some(2));

    // gpu_pending=false skips wait_previous_gpu; concurrent uses QUEUE_FAMILY_IGNORED.
    let conc_plan = PresentSlotPlan {
        is_concurrent: true,
        gpu_pending: false,
        ..plan
    };
    let mut conc_backend = MockBarrierBackend::new();
    assert_eq!(
        submit_present_release(&conc_plan, 0, false, &mut conc_backend),
        Some(0xF00D)
    );
    assert_eq!(
        conc_backend.events,
        vec!["lock_enter", "begin", "barrier", "submit", "lock_exit"]
    );
    assert_eq!(conc_backend.seen_src_family, Some(VK_QUEUE_FAMILY_IGNORED));
    assert_eq!(conc_backend.seen_wait_count, Some(0));

    // wait_previous_gpu failure aborts before taking submit lock.
    let mut wait_fail = MockBarrierBackend::new();
    wait_fail.wait_ok = false;
    assert_eq!(submit_present_release(&plan, 1, true, &mut wait_fail), None);
    assert_eq!(wait_fail.events, vec!["wait"]);

    // reset_and_begin failure aborts before barrier and submit.
    let mut begin_fail = MockBarrierBackend::new();
    begin_fail.begin_ok = false;
    assert_eq!(
        submit_present_release(&plan, 1, true, &mut begin_fail),
        None
    );
    assert_eq!(
        begin_fail.events,
        vec!["wait", "lock_enter", "begin", "lock_exit"]
    );
}

pub(super) struct MockAcquireDriver {
    pub(super) steps: Vec<AcquireAttempt<u32, u32>>,
    pub(super) wait_ok: bool,
    pub(super) wait_calls: Vec<u32>,
    pub(super) sync_result: VkResult,
    pub(super) sync_calls: Vec<(u32, u64, u64)>,
    pub(super) cancelled: Vec<usize>,
}

impl MockAcquireDriver {
    pub(super) fn new(steps: Vec<AcquireAttempt<u32, u32>>) -> Self {
        Self {
            steps,
            wait_ok: true,
            wait_calls: Vec::new(),
            sync_result: VK_SUCCESS,
            sync_calls: Vec::new(),
            cancelled: Vec::new(),
        }
    }
}

impl AcquireDriver for MockAcquireDriver {
    type SignalCtx = u32;
    type WaitCtx = u32;

    fn try_acquire_step(
        &mut self,
        _start: Instant,
        _timeout_ns: u64,
    ) -> AcquireAttempt<Self::SignalCtx, Self::WaitCtx> {
        if self.steps.is_empty() {
            AcquireAttempt::Wait(99)
        } else {
            self.steps.remove(0)
        }
    }

    fn wait_for_slot(&mut self, wait_ctx: Self::WaitCtx, _deadline: Option<Instant>) -> bool {
        self.wait_calls.push(wait_ctx);
        self.wait_ok
    }

    fn signal_acquire_sync(
        &mut self,
        signal_ctx: Self::SignalCtx,
        semaphore: u64,
        fence: u64,
    ) -> VkResult {
        self.sync_calls.push((signal_ctx, semaphore, fence));
        self.sync_result
    }

    fn cancel_acquired(&mut self, slot_idx: usize) {
        self.cancelled.push(slot_idx);
    }
}

#[test]
fn drive_acquire_handles_null_not_ready_timeout_retry_suboptimal_and_rollback() {
    // Null out_index fails immediately without invoking driver.
    let mut d_null = MockAcquireDriver::new(vec![AcquireAttempt::Acquired {
        slot_idx: 0,
        status: VK_SUCCESS,
        signal_ctx: 1,
    }]);
    assert_eq!(
        // SAFETY: Test passes valid writable `&mut out` or null when testing null handling.
        unsafe { drive_acquire(&mut d_null, 0, 0, 0, ptr::null_mut()) },
        VK_ERROR_INITIALIZATION_FAILED
    );
    assert_eq!(d_null.steps.len(), 1);

    // timeout == 0 when busy returns VK_NOT_READY without waiting.
    let mut out = 99u32;
    let mut d_busy = MockAcquireDriver::new(vec![AcquireAttempt::Wait(1)]);
    assert_eq!(
        // SAFETY: Test passes valid writable `&mut out` or null when testing null handling.
        unsafe { drive_acquire(&mut d_busy, 0, 0, 0, &mut out) },
        VK_NOT_READY
    );
    assert!(d_busy.wait_calls.is_empty());
    assert_eq!(out, 99);

    // OutOfDate stops immediately.
    let mut d_ood = MockAcquireDriver::new(vec![AcquireAttempt::OutOfDate]);
    assert_eq!(
        // SAFETY: Test passes valid writable `&mut out` or null when testing null handling.
        unsafe { drive_acquire(&mut d_ood, u64::MAX, 0, 0, &mut out) },
        VK_ERROR_OUT_OF_DATE_KHR
    );

    // Wait returning false yields VK_TIMEOUT.
    let mut d_to = MockAcquireDriver::new(vec![AcquireAttempt::Wait(7)]);
    d_to.wait_ok = false;
    assert_eq!(
        // SAFETY: Test passes valid writable `&mut out` or null when testing null handling.
        unsafe { drive_acquire(&mut d_to, 50_000_000, 0, 0, &mut out) },
        VK_TIMEOUT
    );
    assert_eq!(d_to.wait_calls, vec![7]);

    // Retry then succeed with VK_SUBOPTIMAL_KHR and skip signal when sem==0 && fence==0.
    let mut d_sub = MockAcquireDriver::new(vec![
        AcquireAttempt::Wait(3),
        AcquireAttempt::Acquired {
            slot_idx: 2,
            status: VK_SUBOPTIMAL_KHR,
            signal_ctx: 11,
        },
    ]);
    assert_eq!(
        // SAFETY: Test passes valid writable `&mut out` or null when testing null handling.
        unsafe { drive_acquire(&mut d_sub, u64::MAX, 0, 0, &mut out) },
        VK_SUBOPTIMAL_KHR
    );
    assert_eq!(out, 2);
    assert_eq!(d_sub.wait_calls, vec![3]);
    assert!(d_sub.sync_calls.is_empty());

    // Non-zero semaphore invokes signal_acquire_sync; failure rolls back acquired slot
    // without clobbering out_index.
    out = 77;
    let mut d_fail_sync = MockAcquireDriver::new(vec![AcquireAttempt::Acquired {
        slot_idx: 1,
        status: VK_SUCCESS,
        signal_ctx: 5,
    }]);
    d_fail_sync.sync_result = VK_ERROR_INITIALIZATION_FAILED;
    assert_eq!(
        // SAFETY: Test passes valid writable `&mut out` or null when testing null handling.
        unsafe { drive_acquire(&mut d_fail_sync, u64::MAX, 0xBEEF, 0, &mut out) },
        VK_ERROR_INITIALIZATION_FAILED
    );
    assert_eq!(d_fail_sync.sync_calls, vec![(5, 0xBEEF, 0)]);
    assert_eq!(d_fail_sync.cancelled, vec![1]);
    assert_eq!(out, 77);
}

#[test]
fn resize_recreation_suboptimal_monotonicity_and_queue_family_migration() {
    // Old swapchain starts Optimal on queue family 0, goes Suboptimal, then migrates
    // to queue family 1, then retires on resize while a slot is still acquired.
    let mut old_sc: VirtualSwapchainCore<u64, u64, u64> = VirtualSwapchainCore::new(
        vec![100, 101, 102],
        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        false,
    );
    let mut pool_backend = MockPoolBackend::new();

    // Acquire & present slot 0 on queue family 0.
    let s0 = old_sc.try_acquire(false, |_| false, |_| false).unwrap();
    assert_eq!(s0, 0);
    let plan0 = old_sc
        .prepare_present(&mut pool_backend, s0, 0, 0xA0, false)
        .unwrap();
    assert_eq!(old_sc.cmd_pool_family(), Some(0));
    assert_eq!(plan0.image, 100);
    old_sc.complete_present(s0, true, true, false);
    assert_eq!(old_sc.present_seq(), 1);

    // Mark suboptimal (e.g., late HostCaps or surface resize hint) -> VK_SUBOPTIMAL_KHR.
    old_sc.mark_suboptimal();
    assert!(old_sc.is_suboptimal());
    assert_eq!(old_sc.status(), SwapchainStatus::Suboptimal);
    assert_eq!(old_sc.status().vk_result(), VK_SUBOPTIMAL_KHR);

    // Acquire slot 1 and migrate present to queue family 1: old pool on family 0 must be
    // destroyed with slot 0 listed in pending_gpu_slots, and gpu_pending cleared.
    let s1 = old_sc.try_acquire(false, |_| false, |_| false).unwrap();
    assert_eq!(s1, 1);
    let plan1 = old_sc
        .prepare_present(&mut pool_backend, s1, 1, 0xB1, false)
        .unwrap();
    assert_eq!(old_sc.cmd_pool_family(), Some(1));
    assert_eq!(plan1.queue_family, 1);
    assert_eq!(pool_backend.destroyed.len(), 1);
    assert_eq!(pool_backend.destroyed[0].1, vec![0]);
    assert!(!old_sc.slot(0).unwrap().gpu_pending);
    old_sc.complete_present(s1, true, true, true);

    // Acquire slot 2, then resize retires old_sc before slot 2 is presented.
    let s2 = old_sc.try_acquire(false, |_| false, |_| false).unwrap();
    assert_eq!(s2, 2);
    old_sc.retire();
    assert!(old_sc.is_retired());
    assert!(!old_sc.is_suboptimal());
    assert_eq!(old_sc.status(), SwapchainStatus::OutOfDate);
    // mark_suboptimal after retire must remain OutOfDate.
    old_sc.mark_suboptimal();
    assert_eq!(old_sc.status(), SwapchainStatus::OutOfDate);
    // check_presentable clears acquired on s2 and returns false.
    assert!(!old_sc.check_presentable(s2, false));
    assert!(!old_sc.slot(s2).unwrap().acquired);
    assert!(old_sc.try_acquire(false, |_| false, |_| false).is_none());

    // New swapchain created for resized extent starts cleanly at slot 0, seq 0, Optimal.
    let mut new_sc: VirtualSwapchainCore<u64, u64, u64> = VirtualSwapchainCore::new(
        vec![200, 201, 202],
        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        false,
    );
    assert_eq!(new_sc.status(), SwapchainStatus::Optimal);
    assert_eq!(new_sc.present_seq(), 0);
    let ns0 = new_sc.try_acquire(false, |_| false, |_| false).unwrap();
    assert_eq!(ns0, 0);

    // Pool creation failure during prepare_present cancels acquired cleanly.
    pool_backend.fail_create = true;
    assert!(
        new_sc
            .prepare_present(&mut pool_backend, ns0, 0, 0xA0, false)
            .is_none()
    );
    assert!(!new_sc.slot(ns0).unwrap().acquired);
    assert_eq!(new_sc.present_seq(), 0);
}

#[test]
fn destroy_with_drains_pool_and_invokes_resource_cleanup() {
    let mut sc: VirtualSwapchainCore<u64, u64, u64> =
        VirtualSwapchainCore::new(vec![10, 11], VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, false);
    let mut pool_backend = MockPoolBackend::new();
    let s0 = sc.try_acquire(false, |_| false, |_| false).unwrap();
    let _plan = sc
        .prepare_present(&mut pool_backend, s0, 2, 0x99, false)
        .unwrap();
    sc.complete_present(s0, true, true, false);

    let mut cleaned_images = Vec::new();
    sc.destroy_with(&mut pool_backend, |images| {
        cleaned_images = images.to_vec();
    });

    assert_eq!(pool_backend.destroyed.len(), 1);
    assert_eq!(pool_backend.destroyed[0].1, vec![0]);
    assert_eq!(cleaned_images, vec![10, 11]);
    assert!(sc.is_retired());
    assert_eq!(sc.cmd_pool_family(), None);
    assert!(!sc.slot(0).unwrap().gpu_pending);
}

pub(super) struct MockPresentBackend {
    pub(super) virtual_outcomes: Vec<(u64, PresentVirtualOutcome)>,
    pub(super) virtual_calls: Vec<(PresentBatchItem, u32, bool)>,
    pub(super) real_calls: Vec<(Vec<u64>, Vec<u32>, u32)>,
    pub(super) real_result: VkResult,
}

impl PresentBatchBackend for MockPresentBackend {
    fn present_virtual(
        &mut self,
        item: PresentBatchItem,
        wait_count: u32,
        _wait_semaphores: *const VkSemaphore,
        need_signal_sem: bool,
    ) -> PresentVirtualOutcome {
        self.virtual_calls.push((item, wait_count, need_signal_sem));
        self.virtual_outcomes
            .iter()
            .find(|(sc, _)| *sc == item.swapchain)
            .map(|(_, o)| *o)
            .unwrap()
    }

    fn present_real(
        &mut self,
        swapchains: &[VkSwapchainKHR],
        image_indices: &[u32],
        results_out: *mut VkResult,
        wait_count: u32,
        _wait_semaphores: *const VkSemaphore,
    ) -> VkResult {
        self.real_calls
            .push((swapchains.to_vec(), image_indices.to_vec(), wait_count));
        if !results_out.is_null() {
            for i in 0..swapchains.len() {
                // SAFETY: Mock test array has `real_indices.len()` writable entries.
                unsafe { *results_out.add(i) = self.real_result };
            }
        }
        self.real_result
    }
}
