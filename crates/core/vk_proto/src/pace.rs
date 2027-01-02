//! Platform-independent frame-pacing math and state machine shared by `vk_layer`
//! (Linux `futex` pacing) and `hook_video` (Windows waitable-timer / event pacing).
//!
//! Coordinates compositor VBlank sync, explicit split-screen FPS caps, and 20 FPS
//! background throttling while a pane is hidden behind a zoomed pane, while keeping
//! Linux DMA-BUF pacing and Windows hook pacing strictly mutually exclusive via
//! `RingHeader::dmabuf_active()`.

use std::sync::atomic::{AtomicU64, Ordering};

use peerparty_protocol::frame_ring::RingHeader;

/// Base safety cap (ms) per compositor VBlank wait so a stalled compositor can never
/// deadlock a game; scales with `RingHeader::sync_divisor` (`1` -> 35 ms, `2` -> 70 ms,
/// `3` -> 105 ms, `4` -> 140 ms).
pub const PACE_TIMEOUT_MS: u32 = 35;

/// Background tick interval (50 ms = 20 FPS) for panes hidden while another pane is zoomed,
/// keeping LAN simulation and netcode alive while freeing GPU/CPU for the zoomed player.
pub const HIDDEN_INTERVAL_US: u64 = 50_000;

/// Maximum sleep slice (ms) while waiting in hidden-pane or uncapped non-sync mode so mode
/// transitions wake promptly even without a signal.
pub const MAX_SLEEP_SLICE_MS: u32 = 50;

/// Snap window (2 ms) for Linux `vk_layer` when both compositor sync and an FPS cap are
/// active, releasing right before the target so the frame lands on the upcoming VBlank.
pub const LINUX_VBLANK_SNAP_US: u64 = 2_000;

/// Snap window (1.5 ms) for Windows `hook_video` when both compositor sync and an FPS cap
/// are active.
pub const WINDOWS_VBLANK_SNAP_US: u64 = 1_500;

/// Maximum time (ms) a single VBlank wait may block for `divisor` (`1..=4`).
///
/// ```
/// use peerparty_vk_proto::pace::{PACE_TIMEOUT_MS, pace_timeout_ms};
///
/// assert_eq!(pace_timeout_ms(1), PACE_TIMEOUT_MS);
/// assert_eq!(pace_timeout_ms(2), PACE_TIMEOUT_MS * 2);
/// assert_eq!(pace_timeout_ms(9), PACE_TIMEOUT_MS * 4);
/// ```
#[inline]
pub fn pace_timeout_ms(divisor: u8) -> u32 {
    PACE_TIMEOUT_MS * u32::from(divisor.clamp(1, 4))
}

/// Maximum slice duration (ms) for one sleep/wait iteration inside a deadline loop.
#[inline]
pub fn pace_max_slice_ms(hidden: bool, sync: bool, divisor: u8) -> u32 {
    if !hidden && sync {
        pace_timeout_ms(divisor)
    } else {
        MAX_SLEEP_SLICE_MS
    }
}

/// Returns `true` when an in-progress hidden-pane or FPS-cap wait should bail out
/// immediately because `dmabuf_active` flipped, visibility toggled, or the FPS cap was cleared.
#[inline]
pub fn pace_wait_cancelled(h: &RingHeader, cfg: PaceConfig, hidden: bool) -> bool {
    h.dmabuf_active() != cfg.expect_dmabuf_active
        || h.hidden() != hidden
        || (!hidden && h.pace_us() == 0)
}

/// Computes the next drift-free frame anchor after finishing a deadline wait: keeps `target_us`
/// when hitting cadence, or re-anchors to `done_us` after a slow frame (>1 interval late).
#[inline]
pub fn next_frame_anchor(done_us: u64, target_us: u64, interval_us: u64) -> u64 {
    if done_us.saturating_sub(target_us) > interval_us {
        done_us
    } else {
        target_us
    }
}

/// Platform-specific gating and snap-window parameters for [`AtomicPaceState::pace_with`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaceConfig {
    /// Required `RingHeader::dmabuf_active()` state (`true` for Linux `vk_layer`, `false`
    /// for Windows/Wine `hook_video` so the two never double-pace).
    pub expect_dmabuf_active: bool,
    /// Snap window (microseconds) before a capped deadline when compositor sync is active.
    pub vblank_snap_us: u64,
}

impl PaceConfig {
    /// Linux `vk_layer` native DMA-BUF pacing configuration.
    pub const LINUX: Self = Self {
        expect_dmabuf_active: true,
        vblank_snap_us: LINUX_VBLANK_SNAP_US,
    };

    /// Windows / Wine `hook_video` pacing configuration.
    pub const WINDOWS: Self = Self {
        expect_dmabuf_active: false,
        vblank_snap_us: WINDOWS_VBLANK_SNAP_US,
    };
}

/// Lock-free frame-pacing state updated on the presenting thread.
pub struct AtomicPaceState {
    /// The compositor's `RingHeader::presents` counter as last seen by pacing.
    pub last_paced_present: AtomicU64,
    /// Drift-free frame deadline (microseconds) for FPS caps and hidden-pane throttling;
    /// `0` means uninitialized.
    pub next_frame_us: AtomicU64,
    /// Last pacing interval (`0` when uninitialized): changing modes (visible <-> hidden or
    /// changing FPS cap) resets `next_frame_us` cleanly.
    pub last_interval_us: AtomicU64,
}

impl Default for AtomicPaceState {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicPaceState {
    /// Creates a zero-initialized [`AtomicPaceState`] suitable for `static` storage.
    pub const fn new() -> Self {
        Self {
            last_paced_present: AtomicU64::new(0),
            next_frame_us: AtomicU64::new(0),
            last_interval_us: AtomicU64::new(0),
        }
    }

    /// Resets all pacing counters (e.g., when detaching or reconnecting to a frame ring).
    pub fn reset(&self) {
        self.last_paced_present.store(0, Ordering::Release);
        self.next_frame_us.store(0, Ordering::Release);
        self.last_interval_us.store(0, Ordering::Release);
    }

    /// Clears the FPS-cap / hidden-pane deadline while preserving `last_paced_present`.
    pub fn clear_deadline(&self) {
        self.next_frame_us.store(0, Ordering::Release);
        self.last_interval_us.store(0, Ordering::Release);
    }

    /// Waits for the host compositor's `presents` counter to advance past
    /// `last_paced_present` using a platform-supplied sequence wait (`wait_step`),
    /// bounded by `pace_timeout_ms(h.sync_divisor())`.
    ///
    /// Bails out immediately if `presents` already advanced, if `dmabuf_active()` no
    /// longer matches `cfg.expect_dmabuf_active`, or if the host turns off sync, hides
    /// the pane, or enables an explicit FPS cap.
    pub fn wait_vblank_with<N, W>(
        &self,
        h: &RingHeader,
        cfg: PaceConfig,
        mut now_us: N,
        mut wait_step: W,
    ) where
        N: FnMut() -> u64,
        W: FnMut(&RingHeader, u32, u64),
    {
        let now = h.presents.load(Ordering::Acquire);
        let prev = self.last_paced_present.load(Ordering::Acquire);
        if now != prev {
            self.last_paced_present.store(now, Ordering::Release);
            return;
        }
        let timeout_us = u64::from(pace_timeout_ms(h.sync_divisor())) * 1_000;
        let deadline = now_us().saturating_add(timeout_us);
        loop {
            let seq = h.pace_seq();
            if h.presents.load(Ordering::Acquire) != prev
                || h.dmabuf_active() != cfg.expect_dmabuf_active
                || !h.sync_active()
                || h.hidden()
                || h.pace_us() > 0
            {
                break;
            }
            let rem = deadline.saturating_sub(now_us());
            if rem == 0 {
                break;
            }
            wait_step(h, seq, rem);
        }
        self.last_paced_present
            .store(h.presents.load(Ordering::Acquire), Ordering::Release);
    }

    /// Runs one frame-pacing step against `h` using platform-supplied clock and wait hooks:
    /// - `now_us`: monotonic timestamp in microseconds.
    /// - `wait_vblank`: waits for the next compositor present and updates `last_paced_present`.
    /// - `wait_slice`: waits up to `slice_us` microseconds (receiving `(h, slice_us, hidden)`).
    pub fn pace_with<N, V, W>(
        &self,
        h: &RingHeader,
        cfg: PaceConfig,
        mut now_us: N,
        mut wait_vblank: V,
        mut wait_slice: W,
    ) where
        N: FnMut() -> u64,
        V: FnMut(&RingHeader, &Self),
        W: FnMut(&RingHeader, u64, bool),
    {
        if h.dmabuf_active() != cfg.expect_dmabuf_active {
            self.clear_deadline();
            return;
        }
        let sync = h.sync_active();
        let hidden = h.hidden();
        let cap_us = u64::from(h.pace_us());
        if !sync && !hidden && cap_us == 0 {
            self.clear_deadline();
            return;
        }
        if sync && !hidden && cap_us == 0 {
            self.clear_deadline();
            wait_vblank(h, self);
            return;
        }
        let interval = if hidden { HIDDEN_INTERVAL_US } else { cap_us };
        let prev_interval = self.last_interval_us.swap(interval, Ordering::AcqRel);
        let prev = if prev_interval == interval {
            self.next_frame_us.load(Ordering::Acquire)
        } else {
            0
        };
        if prev == 0 {
            if sync && !hidden {
                wait_vblank(h, self);
            }
            self.next_frame_us.store(now_us(), Ordering::Release);
            return;
        }
        let now = now_us();
        let target = prev.saturating_add(interval);
        if now < target {
            let mut cur = now;
            loop {
                if cur >= target {
                    break;
                }
                let rem = target - cur;
                if sync && !hidden && rem <= cfg.vblank_snap_us {
                    break;
                }
                let max_slice_us =
                    u64::from(pace_max_slice_ms(hidden, sync, h.sync_divisor())) * 1_000;
                wait_slice(h, rem.min(max_slice_us), hidden);
                if pace_wait_cancelled(h, cfg, hidden)
                    || (!hidden && u64::from(h.pace_us()) != cap_us)
                {
                    self.next_frame_us.store(0, Ordering::Release);
                    self.last_paced_present
                        .store(h.presents.load(Ordering::Acquire), Ordering::Release);
                    return;
                }
                cur = now_us();
            }
        }
        let done = now_us();
        self.next_frame_us
            .store(next_frame_anchor(done, target, interval), Ordering::Release);
        self.last_paced_present
            .store(h.presents.load(Ordering::Acquire), Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::frame_ring::{
        BLOCK_SIZE, FLAG_COMPOSITOR_LIVE, FLAG_DMABUF_ACTIVE, FLAG_HIDDEN, FLAG_SYNC_WANTED,
    };
    use std::cell::Cell;

    #[repr(C, align(64))]
    struct AlignedRing(std::cell::UnsafeCell<[u8; BLOCK_SIZE]>);

    fn test_ring() -> AlignedRing {
        let block = AlignedRing(std::cell::UnsafeCell::new([0u8; BLOCK_SIZE]));
        ring_header(&block).init();
        block
    }

    fn ring_header(block: &AlignedRing) -> &RingHeader {
        // SAFETY: `AlignedRing` is 64-byte aligned, `BLOCK_SIZE` bytes long, and wraps
        // `UnsafeCell` so atomic writes through `RingHeader` keep Stacked Borrows permission.
        unsafe { RingHeader::from_raw(block.0.get().cast::<u8>(), BLOCK_SIZE) }
            .expect("valid ring header")
    }

    #[test]
    fn pace_timeout_and_slice_math() {
        assert_eq!(pace_timeout_ms(0), 35);
        assert_eq!(pace_timeout_ms(1), 35);
        assert_eq!(pace_timeout_ms(2), 70);
        assert_eq!(pace_timeout_ms(3), 105);
        assert_eq!(pace_timeout_ms(4), 140);
        assert_eq!(pace_timeout_ms(9), 140);

        assert_eq!(pace_max_slice_ms(true, true, 3), MAX_SLEEP_SLICE_MS);
        assert_eq!(pace_max_slice_ms(false, false, 3), MAX_SLEEP_SLICE_MS);
        assert_eq!(pace_max_slice_ms(false, true, 1), 35);
        assert_eq!(pace_max_slice_ms(false, true, 2), 70);
    }

    #[test]
    fn next_frame_anchor_keeps_cadence_and_reanchors_on_slow_frame() {
        // On time or slightly late (< interval): keep target to stay drift-free.
        assert_eq!(next_frame_anchor(16_667, 16_667, 16_667), 16_667);
        assert_eq!(next_frame_anchor(20_000, 16_667, 16_667), 16_667);
        assert_eq!(next_frame_anchor(33_334, 16_667, 16_667), 16_667);
        // More than one full interval late: re-anchor to done_us.
        assert_eq!(next_frame_anchor(33_335, 16_667, 16_667), 33_335);
    }

    #[test]
    fn pace_with_gates_on_dmabuf_and_unpaced_and_plain_vblank() {
        let block = test_ring();
        let h = ring_header(&block);
        let state = AtomicPaceState::new();
        state.next_frame_us.store(99_000, Ordering::Release);
        state.last_interval_us.store(16_667, Ordering::Release);

        // Wrong dmabuf_active state clears deadline and skips waits.
        h.set_flag(FLAG_SYNC_WANTED, true);
        h.set_flag(FLAG_COMPOSITOR_LIVE, true);
        let mut vblanks = 0;
        let mut slices = 0;
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || 1_000,
            |_, _| vblanks += 1,
            |_, _, _| slices += 1,
        );
        assert_eq!((vblanks, slices), (0, 0));
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 0);
        assert_eq!(state.last_interval_us.load(Ordering::Acquire), 0);

        // Matching dmabuf_active with sync and no cap invokes wait_vblank once.
        state.pace_with(
            h,
            PaceConfig::WINDOWS,
            || 1_000,
            |_, _| vblanks += 1,
            |_, _, _| slices += 1,
        );
        assert_eq!((vblanks, slices), (1, 0));
    }

    #[test]
    fn pace_with_fps_cap_drift_free_snap_and_mode_switch() {
        let block = test_ring();
        let h = ring_header(&block);
        h.set_flag(FLAG_DMABUF_ACTIVE, true);
        h.set_flag(FLAG_SYNC_WANTED, true);
        h.set_flag(FLAG_COMPOSITOR_LIVE, true);
        h.set_pace_us(16_000);

        let clock = Cell::new(100_000u64);
        let state = AtomicPaceState::new();
        let mut vblanks = 0;
        let mut waited = Vec::new();

        // First frame primes next_frame_us after a VBlank wait.
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| {
                vblanks += 1;
                clock.set(clock.get() + 1_000);
            },
            |_, us, _| waited.push(us),
        );
        assert_eq!(vblanks, 1);
        assert!(waited.is_empty());
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 101_000);

        // Second frame arrives at 115_500 (1_500 us before 117_000): within 2 ms Linux snap window.
        clock.set(115_500);
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| vblanks += 1,
            |_, us, _| waited.push(us),
        );
        assert!(waited.is_empty(), "within VBlank snap window");
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 117_000);

        // Third frame arrives early at 120_000 (13_000 us before 133_000): waits until target.
        clock.set(120_000);
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| vblanks += 1,
            |_, us, _| {
                waited.push(us);
                clock.set(clock.get() + us);
            },
        );
        assert_eq!(waited, vec![13_000]);
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 133_000);

        // Switching FPS cap resets deadline and re-primes cleanly.
        h.set_pace_us(33_000);
        clock.set(140_000);
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| vblanks += 1,
            |_, us, _| waited.push(us),
        );
        assert_eq!(vblanks, 2);
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 140_000);
    }

    #[test]
    fn pace_with_hidden_throttle_and_mid_wait_cancellation() {
        let block = test_ring();
        let h = ring_header(&block);
        h.set_flag(FLAG_HIDDEN, true);
        h.presented();

        let clock = Cell::new(10_000u64);
        let state = AtomicPaceState::new();

        // Prime first hidden frame.
        state.pace_with(
            h,
            PaceConfig::WINDOWS,
            || clock.get(),
            |_, _| unreachable!(),
            |_, _, _| unreachable!(),
        );
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 10_000);

        // Second hidden frame enters wait; host unhides mid-wait -> bails out immediately.
        clock.set(15_000);
        let mut slice_calls = 0;
        state.pace_with(
            h,
            PaceConfig::WINDOWS,
            || clock.get(),
            |_, _| unreachable!(),
            |hdr, us, hidden| {
                slice_calls += 1;
                assert!(hidden);
                assert_eq!(us, 45_000);
                hdr.set_flag(FLAG_HIDDEN, false);
                hdr.presented();
            },
        );
        assert_eq!(slice_calls, 1);
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 0);
        assert_eq!(state.last_paced_present.load(Ordering::Acquire), 2);
    }

    #[test]
    fn wait_vblank_with_fast_path_timeout_scaling_and_cancellation() {
        let block = test_ring();
        let h = ring_header(&block);
        h.set_flag(FLAG_DMABUF_ACTIVE, true);
        h.set_flag(FLAG_SYNC_WANTED, true);
        h.set_flag(FLAG_COMPOSITOR_LIVE, true);
        h.set_sync_divisor(2); // 70 ms timeout
        h.presented();

        let state = AtomicPaceState::new();
        // Fast path: presents already differs from last_paced_present (1 vs 0).
        let mut waits = Vec::new();
        state.wait_vblank_with(
            h,
            PaceConfig::LINUX,
            || 1_000,
            |_, seq, rem| {
                waits.push((seq, rem));
            },
        );
        assert!(waits.is_empty());
        assert_eq!(state.last_paced_present.load(Ordering::Acquire), 1);

        // Blocking path: wakes when compositor increments presents on second iteration.
        let clock = Cell::new(10_000u64);
        let mut iter = 0u32;
        state.wait_vblank_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |hdr, seq, rem| {
                waits.push((seq, rem));
                iter += 1;
                if iter == 1 {
                    clock.set(clock.get() + 15_000);
                } else {
                    hdr.presented();
                }
            },
        );
        assert_eq!(waits, vec![(0, 70_000), (0, 55_000)]);
        assert_eq!(state.last_paced_present.load(Ordering::Acquire), 2);

        // Timeout path: stops once clock reaches deadline without presents changing.
        waits.clear();
        clock.set(100_000);
        state.wait_vblank_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, seq, rem| {
                waits.push((seq, rem));
                clock.set(clock.get() + rem);
            },
        );
        assert_eq!(waits, vec![(0, 70_000)]);
        assert_eq!(state.last_paced_present.load(Ordering::Acquire), 2);

        // Cancellation paths: hidden, pace_us > 0, sync off, or dmabuf_active flip.
        waits.clear();
        h.set_flag(FLAG_HIDDEN, true);
        state.wait_vblank_with(
            h,
            PaceConfig::LINUX,
            || 200_000,
            |_, s, r| waits.push((s, r)),
        );
        assert!(waits.is_empty());

        h.set_flag(FLAG_HIDDEN, false);
        h.set_pace_us(16_667);
        state.wait_vblank_with(
            h,
            PaceConfig::LINUX,
            || 200_000,
            |_, s, r| waits.push((s, r)),
        );
        assert!(waits.is_empty());

        h.set_pace_us(0);
        h.set_flag(FLAG_DMABUF_ACTIVE, false);
        state.wait_vblank_with(
            h,
            PaceConfig::LINUX,
            || 200_000,
            |_, s, r| waits.push((s, r)),
        );
        assert!(waits.is_empty());
    }

    #[test]
    fn pace_with_slow_frame_reanchor_fps_cap_cancel_and_reset() {
        let block = test_ring();
        let h = ring_header(&block);
        h.set_pace_us(16_000);

        let clock = Cell::new(50_000u64);
        let state = AtomicPaceState::new();

        // Prime first capped frame (Windows, no sync).
        state.pace_with(
            h,
            PaceConfig::WINDOWS,
            || clock.get(),
            |_, _| unreachable!(),
            |_, _, _| unreachable!(),
        );
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 50_000);

        // Slow frame (>1 interval late: 50_000 + 16_000 = 66_000, arrives at 90_000) re-anchors.
        clock.set(90_000);
        state.pace_with(
            h,
            PaceConfig::WINDOWS,
            || clock.get(),
            |_, _| unreachable!(),
            |_, _, _| unreachable!(),
        );
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 90_000);

        // Next frame arrives early at 92_000 (target 106_000); host clears FPS cap mid-wait.
        clock.set(92_000);
        let mut waited = Vec::new();
        state.pace_with(
            h,
            PaceConfig::WINDOWS,
            || clock.get(),
            |_, _| unreachable!(),
            |hdr, us, hidden| {
                assert!(!hidden);
                waited.push(us);
                hdr.set_pace_us(0);
            },
        );
        assert_eq!(waited, vec![14_000]);
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 0);

        // Windows snap window is 1_500 us (vs Linux 2_000 us).
        h.set_flag(FLAG_SYNC_WANTED, true);
        h.set_flag(FLAG_COMPOSITOR_LIVE, true);
        h.set_pace_us(16_000);
        clock.set(200_000);
        state.pace_with(
            h,
            PaceConfig::WINDOWS,
            || clock.get(),
            |_, _| {},
            |_, _, _| unreachable!(),
        );
        // Arriving 1_800 us before 216_000 is OUTSIDE Windows 1_500 us snap window -> waits.
        clock.set(214_200);
        waited.clear();
        state.pace_with(
            h,
            PaceConfig::WINDOWS,
            || clock.get(),
            |_, _| unreachable!(),
            |_, us, _| {
                waited.push(us);
                clock.set(clock.get() + us);
            },
        );
        assert_eq!(waited, vec![1_800]);
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 216_000);

        // Reset clears all counters cleanly.
        state.reset();
        assert_eq!(state.last_paced_present.load(Ordering::Acquire), 0);
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 0);
        assert_eq!(state.last_interval_us.load(Ordering::Acquire), 0);
    }

    #[test]
    fn pace_with_hidden_precedence_multi_slice_cap_and_vblank_sync_off_cancel() {
        let block = test_ring();
        let h = ring_header(&block);
        h.set_flag(FLAG_DMABUF_ACTIVE, true);
        h.set_flag(FLAG_SYNC_WANTED, true);
        h.set_flag(FLAG_COMPOSITOR_LIVE, true);
        h.set_pace_us(16_000);
        h.set_flag(FLAG_HIDDEN, true);

        let clock = Cell::new(500_000u64);
        let state = AtomicPaceState::new();
        let mut vblanks = 0u32;
        let mut slices = Vec::new();

        // While hidden, HIDDEN_INTERVAL_US (50ms) takes precedence over pace_us and
        // never invokes wait_vblank even when sync is active.
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| vblanks += 1,
            |_, us, hidden| {
                slices.push((us, hidden));
                clock.set(clock.get() + us);
            },
        );
        assert_eq!(vblanks, 0);
        assert!(slices.is_empty());
        assert_eq!(
            state.last_interval_us.load(Ordering::Acquire),
            HIDDEN_INTERVAL_US
        );
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 500_000);

        // Unhiding switches interval from 50_000 -> 16_000, re-priming via wait_vblank.
        h.set_flag(FLAG_HIDDEN, false);
        clock.set(510_000);
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| {
                vblanks += 1;
                clock.set(clock.get() + 500);
            },
            |_, us, hidden| slices.push((us, hidden)),
        );
        assert_eq!(vblanks, 1);
        assert!(slices.is_empty());
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 510_500);

        // Slow FPS cap (15 FPS = 66_666 us) without sync splits waits across MAX_SLEEP_SLICE_MS.
        h.set_flag(FLAG_SYNC_WANTED, false);
        h.set_pace_us(66_666);
        clock.set(600_000);
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| unreachable!(),
            |_, _, _| unreachable!(),
        );
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| unreachable!(),
            |_, us, hidden| {
                slices.push((us, hidden));
                clock.set(clock.get() + us);
            },
        );
        assert_eq!(slices, vec![(50_000, false), (16_666, false)]);
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 666_666);

        // wait_vblank_with bails promptly when host clears FLAG_SYNC_WANTED mid-wait.
        h.set_pace_us(0);
        h.set_flag(FLAG_SYNC_WANTED, true);
        let mut wait_iters = 0u32;
        state.wait_vblank_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |hdr, _, _| {
                wait_iters += 1;
                hdr.set_flag(FLAG_SYNC_WANTED, false);
            },
        );
        assert_eq!(wait_iters, 1);
    }

    #[test]
    fn pace_with_bails_immediately_on_dmabuf_flip_hide_or_cap_change_mid_wait() {
        let block = test_ring();
        let h = ring_header(&block);
        h.set_flag(FLAG_DMABUF_ACTIVE, true);
        h.set_pace_us(66_666);

        let clock = Cell::new(100_000u64);
        let state = AtomicPaceState::new();
        // Prime capped frame.
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| unreachable!(),
            |_, _, _| unreachable!(),
        );

        // 1. Mid-wait dmabuf_active flip bails out immediately after first slice.
        clock.set(105_000);
        let mut slices = 0u32;
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| unreachable!(),
            |hdr, _, _| {
                slices += 1;
                hdr.set_flag(FLAG_DMABUF_ACTIVE, false);
            },
        );
        assert_eq!(slices, 1);
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 0);

        // 2. Mid-wait FPS-cap change (66_666 -> 16_667) bails out instead of sleeping to old target.
        h.set_flag(FLAG_DMABUF_ACTIVE, true);
        clock.set(200_000);
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| unreachable!(),
            |_, _, _| unreachable!(),
        );
        clock.set(205_000);
        slices = 0;
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| unreachable!(),
            |hdr, _, _| {
                slices += 1;
                hdr.set_pace_us(16_667);
            },
        );
        assert_eq!(slices, 1);
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 0);

        // 3. Mid-wait transition to hidden bails out cleanly.
        clock.set(300_000);
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| unreachable!(),
            |_, _, _| unreachable!(),
        );
        clock.set(302_000);
        slices = 0;
        state.pace_with(
            h,
            PaceConfig::LINUX,
            || clock.get(),
            |_, _| unreachable!(),
            |hdr, _, _| {
                slices += 1;
                hdr.set_flag(FLAG_HIDDEN, true);
            },
        );
        assert_eq!(slices, 1);
        assert_eq!(state.next_frame_us.load(Ordering::Acquire), 0);
    }
}
