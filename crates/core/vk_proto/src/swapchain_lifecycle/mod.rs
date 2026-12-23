//! Platform-independent virtual Vulkan swapchain lifecycle state machine shared
//! between `vk_layer` (Linux DMA-BUF) and `hook_video` (Windows D3D11 interop).
//!
//! Encapsulates:
//! - Surface extent & image-count validation/clamping (`SwapchainExtent`,
//!   `clamp_virtual_image_count`) and monotonic non-zero generation allocation.
//! - Slot ownership ring (`VirtualSlotRing`, `SlotState`, `SlotPhase`) with round-robin
//!   rotation, GPU-fence reclamation, host-compositor release tracking, double-present /
//!   invalid-index guards, and retirement invariants.
//! - Swapchain health transitions (`SwapchainStatus`: `Optimal` -> `Suboptimal` ->
//!   `OutOfDate`), resize retirement, per-queue-family command-pool lifecycle, present
//!   preparation/completion, and idempotent teardown (`VirtualSwapchainCore`).
//! - Shared `vkAcquireNextImage*KHR` retry/timeout loop (`drive_acquire`), wait-timeout
//!   clamping, present-barrier submission (`submit_present_release`), and mixed
//!   virtual+real `vkQueuePresentKHR` batch orchestration (`drive_present_batch`).

use std::time::{Duration, Instant};

use crate::vk_ffi::{
    VK_ERROR_INITIALIZATION_FAILED, VK_ERROR_OUT_OF_DATE_KHR, VK_NOT_READY, VK_SUBOPTIMAL_KHR,
    VK_SUCCESS, VK_TIMEOUT, VkFlags, VkImage, VkResult, VkSemaphore, VkSwapchainKHR,
};
use crate::vk_swapchain::{
    MAX_VIRTUAL_SWAPCHAIN_DIMENSION, PresentReleaseBarrier, PresentWaitChain, PresentWaitStages,
    copy_swapchain_images, merge_present_result,
};

/// Maximum time (ms) a virtual swapchain acquire waits for a compositor-held slot before
/// falling back to reusing a busy slot so a stalled host can never deadlock a game.
pub const SLOT_WAIT_CAP_MS: u64 = 20;

/// Surface extent (in pixels) associated with a virtual swapchain.
///
/// ```
/// use peerparty_vk_proto::swapchain_lifecycle::SwapchainExtent;
///
/// let ext = SwapchainExtent::new(1920, 1080);
/// assert!(ext.is_valid());
/// assert_eq!(
///     SwapchainExtent::new(0, 99999).clamped_to_virtual_bounds(),
///     SwapchainExtent::new(1, 16_384)
/// );
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SwapchainExtent {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl SwapchainExtent {
    /// Creates a new extent from `(width, height)`.
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// Returns `true` when both dimensions are within `1..=MAX_VIRTUAL_SWAPCHAIN_DIMENSION`.
    pub const fn is_valid(self) -> bool {
        self.width >= 1
            && self.width <= MAX_VIRTUAL_SWAPCHAIN_DIMENSION
            && self.height >= 1
            && self.height <= MAX_VIRTUAL_SWAPCHAIN_DIMENSION
    }

    /// Clamps both dimensions into `[min, max]`. If `max < min` on an axis, clamps to `min`.
    pub const fn clamp(self, min: Self, max: Self) -> Self {
        let max_w = if max.width < min.width {
            min.width
        } else {
            max.width
        };
        let max_h = if max.height < min.height {
            min.height
        } else {
            max.height
        };
        let width = if self.width < min.width {
            min.width
        } else if self.width > max_w {
            max_w
        } else {
            self.width
        };
        let height = if self.height < min.height {
            min.height
        } else if self.height > max_h {
            max_h
        } else {
            self.height
        };
        Self { width, height }
    }

    /// Clamps both dimensions into `1..=MAX_VIRTUAL_SWAPCHAIN_DIMENSION`.
    pub const fn clamped_to_virtual_bounds(self) -> Self {
        self.clamp(
            Self::new(1, 1),
            Self::new(
                MAX_VIRTUAL_SWAPCHAIN_DIMENSION,
                MAX_VIRTUAL_SWAPCHAIN_DIMENSION,
            ),
        )
    }
}

/// Validates that a requested `min_image_count` fits within `max_slots` (non-zero) and
/// returns the backing slot count (`max_slots`) to allocate for the virtual swapchain ring.
pub const fn clamp_virtual_image_count(min_image_count: u32, max_slots: usize) -> Option<usize> {
    if max_slots == 0 || (min_image_count as usize) > max_slots {
        None
    } else {
        Some(max_slots)
    }
}

/// Allocates the next non-zero monotonic swapchain generation ID from a caller-locked
/// counter, wrapping past `0` to `1`.
pub fn next_swapchain_generation(next: &mut u32) -> u32 {
    let gen_id = (*next).max(1);
    *next = gen_id.wrapping_add(1).max(1);
    gen_id
}

/// Computes the acquire deadline for `vkAcquireNextImage*KHR` from `start` and `timeout_ns`.
/// Returns `None` for non-blocking (`0`), infinite (`u64::MAX`), or overflowing timeouts.
pub fn acquire_deadline(start: Instant, timeout_ns: u64) -> Option<Instant> {
    if timeout_ns == 0 || timeout_ns == u64::MAX {
        None
    } else {
        start.checked_add(Duration::from_nanos(timeout_ns))
    }
}

/// Returns `true` when a blocking acquire has waited at least [`SLOT_WAIT_CAP_MS`] and may
/// fall back to reusing a compositor-held slot so a stalled host never deadlocks a game.
pub fn should_allow_busy_fallback(timeout_ns: u64, elapsed: Duration) -> bool {
    timeout_ns > 0 && elapsed >= Duration::from_millis(SLOT_WAIT_CAP_MS)
}

/// Computes a bounded `poll(2)` timeout in milliseconds (`1..=max_wait_ms`) from an
/// optional acquire `deadline`, returning `None` when `deadline` has already passed.
pub fn capped_poll_timeout_ms(
    deadline: Option<Instant>,
    now: Instant,
    max_wait_ms: u32,
) -> Option<i32> {
    let cap = max_wait_ms.clamp(1, i32::MAX as u32);
    match deadline {
        Some(d) => d
            .checked_duration_since(now)
            .filter(|rem| !rem.is_zero())
            .map(|rem| (rem.as_millis().min(u128::from(cap)) as i32).max(1)),
        None => Some(cap as i32),
    }
}

/// Computes the remaining wait timeout in nanoseconds up to the earlier of `deadline`
/// (if any) and `cap_deadline`, saturating at `0`.
pub fn capped_wait_timeout_ns(
    deadline: Option<Instant>,
    cap_deadline: Instant,
    now: Instant,
) -> u64 {
    let wait_until = deadline.map_or(cap_deadline, |d| d.min(cap_deadline));
    wait_until
        .saturating_duration_since(now)
        .as_nanos()
        .min(u128::from(u64::MAX)) as u64
}

/// Summary of in-flight slot ownership inside a [`VirtualSlotRing`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InFlightCounts {
    /// Number of slots currently acquired by the game.
    pub acquired: usize,
    /// Number of slots with un-signaled GPU present work.
    pub gpu_pending: usize,
    /// Number of slots still held by the host compositor.
    pub host_busy: usize,
}

impl InFlightCounts {
    /// Returns `true` if any slot is currently acquired, GPU-pending, or host-busy.
    pub const fn any(&self) -> bool {
        self.acquired > 0 || self.gpu_pending > 0 || self.host_busy > 0
    }
}

/// Picks the first available slot index in `0..slot_count` starting round-robin from
/// `next_idx % slot_count`.
pub fn pick_round_robin_slot(
    slot_count: usize,
    next_idx: usize,
    mut is_available: impl FnMut(usize) -> bool,
) -> Option<usize> {
    if slot_count == 0 {
        return None;
    }
    let start = next_idx % slot_count;
    (0..slot_count)
        .map(|off| (start + off) % slot_count)
        .find(|&i| is_available(i))
}

/// High-level lifecycle phase of a single virtual swapchain slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotPhase {
    /// Available for `vkAcquireNextImage*KHR`.
    Free,
    /// Handed out to the application between acquire and present.
    Acquired,
    /// Present barrier submitted and still executing on the GPU.
    Submitted,
    /// GPU work completed, but the host compositor still holds the slot awaiting release.
    Presented,
    /// Owning swapchain has been retired / marked out-of-date.
    Retired,
}

/// Per-slot acquire, GPU submission, and host-compositor ownership state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotState {
    /// Whether the game currently owns this slot between acquire and present.
    pub acquired: bool,
    /// Whether submitted GPU present work on this slot is still in flight.
    pub gpu_pending: bool,
    /// Whether the host compositor is still holding this slot awaiting release.
    pub host_busy: bool,
}

impl SlotState {
    /// Returns the high-level lifecycle phase of this slot given whether its swapchain is
    /// retired.
    pub fn phase(self, retired: bool) -> SlotPhase {
        if retired {
            SlotPhase::Retired
        } else if self.acquired {
            SlotPhase::Acquired
        } else if self.gpu_pending {
            SlotPhase::Submitted
        } else if self.host_busy {
            SlotPhase::Presented
        } else {
            SlotPhase::Free
        }
    }
}

/// Picks the next free slot index in `0..slots.len()` starting round-robin from `next_idx`.
/// Never picks a slot currently `acquired` by the game, `gpu_pending`, or `host_busy`. When
/// `compositor_live && !allow_busy_fallback`, also skips any slot currently held by the
/// compositor (`is_busy(i)`).
pub fn pick_virtual_slot(
    slots: &[SlotState],
    next_idx: usize,
    compositor_live: bool,
    allow_busy_fallback: bool,
    is_busy: impl Fn(usize) -> bool,
) -> Option<usize> {
    let check_busy = compositor_live && !allow_busy_fallback;
    pick_round_robin_slot(slots.len(), next_idx, |i| {
        !slots[i].acquired
            && !slots[i].gpu_pending
            && !slots[i].host_busy
            && (!check_busy || !is_busy(i))
    })
}

/// Platform-independent slot-ring state machine managing round-robin acquisition,
/// GPU-fence reclamation, host-compositor release tracking, present completion/cancellation,
/// and retirement invariants for a virtual Vulkan swapchain.
#[derive(Clone, Debug)]
pub struct VirtualSlotRing {
    slots: Vec<SlotState>,
    next_idx: usize,
    retired: bool,
}

impl VirtualSlotRing {
    /// Creates a new active ring with `slot_count` slots initialized to `SlotPhase::Free`.
    pub fn new(slot_count: usize) -> Self {
        Self {
            slots: vec![SlotState::default(); slot_count],
            next_idx: 0,
            retired: false,
        }
    }

    /// Number of slots in the ring.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Returns `true` when the ring has zero slots.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Returns a slice of all per-slot states.
    pub fn slots(&self) -> &[SlotState] {
        &self.slots
    }

    /// Returns the state of `idx`, or `None` if out of bounds.
    pub fn slot(&self, idx: usize) -> Option<SlotState> {
        self.slots.get(idx).copied()
    }

    /// Returns the lifecycle phase of `idx`, or `None` if out of bounds.
    pub fn phase(&self, idx: usize) -> Option<SlotPhase> {
        self.slot(idx).map(|s| s.phase(self.retired))
    }

    /// Current round-robin acquire cursor.
    pub fn next_idx(&self) -> usize {
        self.next_idx
    }

    /// Returns `true` once the swapchain has been retired / marked out-of-date.
    pub fn is_retired(&self) -> bool {
        self.retired
    }

    /// Marks the swapchain retired so further acquires and presents fail with out-of-date.
    pub fn retire(&mut self) {
        self.retired = true;
    }

    /// Reclaims any `gpu_pending` slots whose fence/sync has signaled.
    pub fn reclaim_gpu_slots(&mut self, mut is_signaled: impl FnMut(usize) -> bool) {
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.gpu_pending && is_signaled(i) {
                slot.gpu_pending = false;
            }
        }
    }

    /// Clears `gpu_pending` on every slot (e.g. after waiting on all fences during command
    /// pool recreation).
    pub fn clear_all_gpu_pending(&mut self) {
        for slot in &mut self.slots {
            slot.gpu_pending = false;
        }
    }

    /// Iterates indices of slots currently marked `gpu_pending`.
    pub fn pending_gpu_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.gpu_pending.then_some(i))
    }

    /// Marks `idx` as released by the host compositor (`host_busy = false`).
    pub fn mark_host_released(&mut self, idx: usize) {
        if let Some(slot) = self.slots.get_mut(idx) {
            slot.host_busy = false;
        }
    }

    /// Acquires the next available slot round-robin from `next_idx`, marking it `acquired`
    /// and advancing `next_idx`.
    ///
    /// Never picks a slot when the ring is retired, or when the slot is `acquired` or
    /// `host_busy`. When `check_external_busy` is `true`, skips any slot for which
    /// `is_external_busy(i)` returns `true`. For a slot that is `gpu_pending`, calls
    /// `try_reclaim_gpu(i)` and clears `gpu_pending` when it returns `true`.
    pub fn try_acquire(
        &mut self,
        check_external_busy: bool,
        mut is_external_busy: impl FnMut(usize) -> bool,
        mut try_reclaim_gpu: impl FnMut(usize) -> bool,
    ) -> Option<usize> {
        if self.retired || self.slots.is_empty() {
            return None;
        }
        let num_slots = self.slots.len();
        let idx = pick_round_robin_slot(num_slots, self.next_idx, |i| {
            let slot = &mut self.slots[i];
            if slot.acquired || slot.host_busy {
                return false;
            }
            if check_external_busy && is_external_busy(i) {
                return false;
            }
            if slot.gpu_pending {
                if !try_reclaim_gpu(i) {
                    return false;
                }
                slot.gpu_pending = false;
            }
            true
        })?;
        self.slots[idx].acquired = true;
        self.next_idx = (idx + 1) % num_slots;
        Some(idx)
    }

    /// Clears `acquired` on `idx` when an acquire sync submit or pre-present check fails.
    pub fn cancel_acquired(&mut self, idx: usize) {
        if let Some(slot) = self.slots.get_mut(idx) {
            slot.acquired = false;
        }
    }

    /// Checks whether `idx` is in bounds, currently acquired, and presentable.
    ///
    /// Guards against out-of-bounds indices and double-presents of unacquired slots.
    /// When retired or `extra_invalid` is `true`, clears `acquired` on `idx` (if in
    /// bounds) and returns `false`.
    pub fn check_presentable(&mut self, idx: usize, extra_invalid: bool) -> bool {
        let Some(slot) = self.slots.get_mut(idx) else {
            return false;
        };
        if self.retired || extra_invalid || !slot.acquired {
            slot.acquired = false;
            return false;
        }
        true
    }

    /// Returns counts of slots currently acquired, GPU-pending, and host-busy.
    pub fn in_flight_counts(&self) -> InFlightCounts {
        let mut counts = InFlightCounts::default();
        for slot in &self.slots {
            if slot.acquired {
                counts.acquired += 1;
            }
            if slot.gpu_pending {
                counts.gpu_pending += 1;
            }
            if slot.host_busy {
                counts.host_busy += 1;
            }
        }
        counts
    }

    /// Clears `acquired`, `gpu_pending`, and `host_busy` on every slot during teardown.
    pub fn clear_all_states(&mut self) {
        for slot in &mut self.slots {
            *slot = SlotState::default();
        }
    }

    /// Completes a present on `idx`: always clears `acquired`, and when `submitted` is
    /// `true`, updates `gpu_pending` and `host_busy`.
    pub fn finish_present(
        &mut self,
        idx: usize,
        submitted: bool,
        gpu_pending: bool,
        host_busy: bool,
    ) {
        if let Some(slot) = self.slots.get_mut(idx) {
            slot.acquired = false;
            if submitted {
                slot.gpu_pending = gpu_pending;
                slot.host_busy = host_busy;
            }
        }
    }
}

/// High-level health state of a virtual Vulkan swapchain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapchainStatus {
    /// Active and optimal (`VK_SUCCESS`).
    Optimal,
    /// Active, but host capabilities or configuration changed (`VK_SUBOPTIMAL_KHR`).
    Suboptimal,
    /// Retired or rejected; further acquires and presents must fail (`VK_ERROR_OUT_OF_DATE_KHR`).
    OutOfDate,
}

impl SwapchainStatus {
    /// Converts this status to the corresponding Vulkan `VkResult`.
    pub const fn vk_result(self) -> VkResult {
        match self {
            Self::Optimal => VK_SUCCESS,
            Self::Suboptimal => VK_SUBOPTIMAL_KHR,
            Self::OutOfDate => VK_ERROR_OUT_OF_DATE_KHR,
        }
    }

    /// Folds a present submission outcome with this swapchain's health status into the
    /// Vulkan `VkResult` returned from `vkQueuePresentKHR`.
    pub const fn present_result(self, submit_ok: bool) -> VkResult {
        if !submit_ok {
            VK_ERROR_OUT_OF_DATE_KHR
        } else {
            self.vk_result()
        }
    }
}

/// Platform backend for creating and destroying per-queue-family command pools and
/// per-slot command-buffer entries owned by a [`VirtualSwapchainCore`].
pub trait CommandPoolBackend {
    /// Platform command-pool handle type.
    type Pool;
    /// Per-slot command-buffer and synchronization entry type.
    type Entry;

    /// Creates a command pool on `queue_family` and allocates `slot_count` per-slot
    /// command entries. Returns `None` on Vulkan allocation failure.
    fn create_pool(
        &mut self,
        queue_family: u32,
        slot_count: usize,
    ) -> Option<(Self::Pool, Vec<Self::Entry>)>;

    /// Waits for any in-flight GPU work referencing `pool`/`entries` (identified by
    /// `pending_gpu_slots`) and destroys the command pool and any associated per-slot
    /// objects.
    fn destroy_pool(
        &mut self,
        pool: Self::Pool,
        entries: Vec<Self::Entry>,
        pending_gpu_slots: &[usize],
    );
}

/// Platform-independent snapshot of a slot prepared for zero-copy present barrier
/// recording and submission outside the swapchain lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentSlotPlan<E> {
    /// Ring slot index being presented.
    pub slot_idx: usize,
    /// Backing `VkImage` handle for `slot_idx`.
    pub image: VkImage,
    /// Per-slot command-buffer entry copy.
    pub cmd_entry: E,
    /// Queue family index of the presenting queue.
    pub queue_family: u32,
    /// Usage flags configured on `image`.
    pub image_usage: VkFlags,
    /// Whether `image` uses `VK_SHARING_MODE_CONCURRENT`.
    pub is_concurrent: bool,
    /// Whether a prior GPU submission on `slot_idx` is still pending.
    pub gpu_pending: bool,
}

impl<E> PresentSlotPlan<E> {
    /// Builds the `PRESENT_SRC_KHR -> GENERAL` + external queue-family ownership
    /// release barrier for this prepared slot.
    pub fn release_barrier(&self) -> PresentReleaseBarrier {
        PresentReleaseBarrier::new(
            self.image,
            self.image_usage,
            self.is_concurrent,
            self.queue_family,
        )
    }
}

mod drivers;
pub use drivers::*;

#[cfg(test)]
mod present_tests;
#[cfg(test)]
mod tests;
