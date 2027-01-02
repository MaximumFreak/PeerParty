//! VSync/MAILBOX pacing timer, idle poll backoff, and multi-pane frame coalescing
//! for the shared Linux Vulkan compositor loop (`linux_present`).

#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::x11::swapchain::{Swap, VK_PRESENT_MODE_MAILBOX_KHR, vsync_divisor_interval_for};

/// Result of polling all panes' DMA-BUF and shared-memory frame sources for one loop pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PollSummary {
    /// Bitmask of visible panes (`i < 64`) that delivered a newly published frame on this poll.
    pub fresh_mask: u64,
    /// True if any visible pane (including indices >= 64) delivered a newly published frame.
    pub any_fresh: bool,
    /// Bitmask of visible panes (`i < 64`) that currently have an active DMA-BUF or SHM source.
    pub visible_source_mask: u64,
    /// True if any visible pane is backed by SHM `PixelFrames` without an active DMA-BUF surface
    /// (requires short poll timeouts since SHM rings do not signal the compositor wake pipe).
    pub any_visible_shm: bool,
    /// True if any visible pane (including indices >= 64) has an active source.
    pub any_visible_source: bool,
}

const PACE_FINAL_WINDOW: Duration = Duration::from_millis(2);
const PACE_SPIN_TAIL: Duration = Duration::from_micros(450);
const PACE_MAX_POLL: Duration = Duration::from_millis(4);

/// Action for software VSync/MAILBOX pacing before acquiring the next swapchain image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaceAction {
    /// Deadline reached (or software pacing inactive): acquire and present immediately.
    PresentNow,
    /// More than `PACE_FINAL_WINDOW` remains: poll display/wake fds for up to `ms` so
    /// input, resize, and incoming frames stay responsive, then re-enter the loop.
    PollMs(i32),
    /// Within the final sub-2 ms window before `deadline`: sleep out the coarse portion,
    /// spin the final `PACE_SPIN_TAIL` microseconds, re-poll sources, and present on time.
    FinishAt(Instant),
}

pub(super) fn pace_action_at(
    is_mailbox: bool,
    cur_sync: u8,
    refresh_hz: u32,
    last_present: Option<Instant>,
    now: Instant,
) -> PaceAction {
    let Some(min_gap) = vsync_divisor_interval_for(cur_sync, refresh_hz, is_mailbox) else {
        return PaceAction::PresentNow;
    };
    let Some(prev) = last_present else {
        return PaceAction::PresentNow;
    };
    let deadline = prev + min_gap;
    let Some(rem) = deadline.checked_duration_since(now) else {
        return PaceAction::PresentNow;
    };
    if rem.is_zero() {
        return PaceAction::PresentNow;
    }
    if rem <= PACE_FINAL_WINDOW {
        return PaceAction::FinishAt(deadline);
    }
    let poll_dur = rem
        .saturating_sub(Duration::from_millis(1))
        .min(PACE_MAX_POLL);
    PaceAction::PollMs(poll_dur.as_millis().clamp(1, i32::MAX as u128) as i32)
}

pub(super) fn pace_action(
    is_mailbox: bool,
    cur_sync: u8,
    refresh_hz: u32,
    last_present: Option<Instant>,
) -> PaceAction {
    pace_action_at(
        is_mailbox,
        cur_sync,
        refresh_hz,
        last_present,
        Instant::now(),
    )
}

/// High-resolution pacing timer for finishing the final sub-2 ms VSync/MAILBOX window.
/// On Linux, lowers the compositor thread's timer slack to 1 ns (`PR_SET_TIMERSLACK`) and
/// blocks on a `CLOCK_MONOTONIC` `timerfd` instead of busy-spinning for 450 us per frame.
pub(super) struct PaceTimer {
    #[cfg(target_os = "linux")]
    fd: Option<OwnedFd>,
}

impl PaceTimer {
    pub(super) fn new() -> Self {
        #[cfg(target_os = "linux")]
        {
            // Lower kernel hrtimer slack on this compositor thread from ~50 us to 1 ns
            // so relative timerfd waits land accurately without a CPU spin tail.
            // SAFETY: `PR_SET_TIMERSLACK` accepts a scalar slack value in nanoseconds.
            unsafe {
                libc::prctl(libc::PR_SET_TIMERSLACK, 1, 0, 0, 0);
            }
            // SAFETY: Valid `timerfd_create` clock and flags with no pointer arguments.
            let raw = unsafe {
                libc::timerfd_create(
                    libc::CLOCK_MONOTONIC,
                    libc::TFD_NONBLOCK | libc::TFD_CLOEXEC,
                )
            };
            // SAFETY: `raw >= 0` is a freshly created fd owned exclusively by `OwnedFd`.
            let fd = (raw >= 0).then(|| unsafe { OwnedFd::from_raw_fd(raw) });
            Self { fd }
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self {}
        }
    }

    /// Finishes the final sub-2 ms pacing window accurately without CPU busy-spinning on
    /// Linux, falling back to sleep + short spin if `timerfd` is unavailable.
    pub(super) fn finish_deadline(&self, deadline: Instant, quit: &AtomicBool) {
        if quit.load(Ordering::Acquire) {
            return;
        }
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return;
        };
        if rem.is_zero() {
            return;
        }
        #[cfg(target_os = "linux")]
        if let Some(fd) = &self.fd {
            let tv_sec = rem.as_secs().min(i64::MAX as u64) as libc::time_t;
            let mut tv_nsec = rem.subsec_nanos() as libc::c_long;
            if tv_sec == 0 && tv_nsec == 0 {
                tv_nsec = 1;
            }
            let spec = libc::itimerspec {
                it_interval: libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                },
                it_value: libc::timespec { tv_sec, tv_nsec },
            };
            // SAFETY: `fd` is an open timerfd and `spec` is an initialized `itimerspec`.
            let set_rc =
                unsafe { libc::timerfd_settime(fd.as_raw_fd(), 0, &spec, std::ptr::null_mut()) };
            if set_rc != 0 {
                Self::finish_deadline_fallback(deadline, quit);
                return;
            }
            let mut pfd = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            loop {
                if quit.load(Ordering::Acquire) {
                    break;
                }
                // SAFETY: `pfd` points to one initialized `pollfd` for `fd`.
                let r = unsafe { libc::poll(&mut pfd, 1, 10) };
                if r < 0 {
                    if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    break;
                }
                if r > 0 {
                    let mut expirations = 0u64;
                    // SAFETY: `expirations` is an 8-byte buffer matching the timerfd read contract.
                    let _ = unsafe {
                        libc::read(
                            fd.as_raw_fd(),
                            (&mut expirations as *mut u64).cast::<libc::c_void>(),
                            std::mem::size_of::<u64>(),
                        )
                    };
                    break;
                }
                if Instant::now() >= deadline {
                    break;
                }
            }
            return;
        }
        Self::finish_deadline_fallback(deadline, quit);
    }

    fn finish_deadline_fallback(deadline: Instant, quit: &AtomicBool) {
        if let Some(rem) = deadline.checked_duration_since(Instant::now())
            && rem > PACE_SPIN_TAIL
        {
            std::thread::sleep(rem - PACE_SPIN_TAIL);
        }
        while Instant::now() < deadline {
            if quit.load(Ordering::Acquire) {
                break;
            }
            std::hint::spin_loop();
        }
    }
}

/// Computes the next `last_present` timestamp after a successful present, applying
/// phase-locked jitter compensation for MAILBOX swapchains.
pub(super) fn next_present_timestamp(
    is_mailbox: bool,
    cur_sync: u8,
    refresh_hz: u32,
    last_present: Option<Instant>,
    now: Instant,
) -> Instant {
    if is_mailbox
        && let Some(gap) = vsync_divisor_interval_for(cur_sync, refresh_hz, true)
        && let Some(prev) = last_present
    {
        let next = prev + gap;
        if now.saturating_duration_since(next) <= gap {
            next
        } else {
            now
        }
    } else {
        now
    }
}

/// Returns whether the active swapchain is running in `VK_PRESENT_MODE_MAILBOX_KHR`.
#[inline]
pub(super) fn swap_is_mailbox(swap: Option<&Swap>) -> bool {
    swap.is_some_and(|s| s.present_mode == VK_PRESENT_MODE_MAILBOX_KHR)
}

/// Consecutive refreshes an expected pane may miss the late-latch deadline before it is
/// dropped from `expected_mask` so a paused or slower pane never stalls active ones.
const COALESCE_MISS_LIMIT: u8 = 2;

/// Maximum time to wait after the previous present/VBlank for active synced panes to
/// finish rendering before compositing the next VSync frame. Leaves `0.8..=2.5 ms` of
/// headroom (at most 1/4 of the refresh period) so the Vulkan composite pass lands cleanly
/// before the upcoming VBlank.
pub(super) fn late_latch_window(refresh_hz: u32, sync_interval: u8) -> Duration {
    let hz = u64::from(refresh_hz.clamp(24, 500));
    let div = u64::from(sync_interval.clamp(1, 4));
    let period_us = (1_000_000 * div) / hz;
    let margin_us = (period_us / 4).clamp(800, 2_500);
    Duration::from_micros(period_us.saturating_sub(margin_us).max(1_000))
}

/// Bounded inter-pane arrival skew window used when the first arriving pane lands at or
/// after `last_present + late_latch_window` (e.g. steady-state Wayland `MAILBOX` or
/// non-saturated X11 `FIFO` where frames arrive ~1 refresh period apart).
pub(super) fn coalesce_skew_window(refresh_hz: u32, sync_interval: u8) -> Duration {
    let hz = u64::from(refresh_hz.clamp(24, 500));
    let div = u64::from(sync_interval.clamp(1, 4));
    let period_us = (1_000_000 * div) / hz;
    Duration::from_micros((period_us / 4).clamp(1_500, 4_000))
}

/// Adaptive idle `poll()` timeout when neither a fresh game frame nor a dirty UI/overlay
/// update is pending. All-DMA-BUF sessions wake immediately via `shared.wake`, so they
/// avoid 500 Hz mmap polling and back off to 200 ms after 120 ms of idle.
pub(super) fn idle_poll_timeout_ms(
    any_visible_source: bool,
    any_visible_shm: bool,
    last_frame_elapsed: Duration,
) -> i32 {
    if !any_visible_source || (!any_visible_shm && last_frame_elapsed >= Duration::from_millis(120))
    {
        200
    } else if !any_visible_shm {
        50
    } else if last_frame_elapsed < Duration::from_millis(120) {
        2
    } else {
        12
    }
}

/// Decision returned by `FrameCoalescer::action` before acquiring the next swapchain image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CoalesceAction {
    /// All expected panes have arrived, the coalescing deadline has passed, or coalescing
    /// is inactive (VSync off, UI/overlay dirty, or <= 1 expected pane): present now.
    PresentNow,
    /// Waiting for remaining expected panes until the coalescing deadline: poll display
    /// and wake fds for up to `ms` milliseconds, then re-poll sources.
    WaitMs(i32),
}

/// Tracks active panes across refreshes so multi-pane VSync sessions composite and present
/// once per refresh instead of once per arriving pane.
pub(super) struct FrameCoalescer {
    expected_mask: u64,
    pending_fresh_mask: u64,
    pending_any_fresh: bool,
    first_pending_at: Option<Instant>,
    last_missed_mask: u64,
    missed: [u8; 64],
}

impl FrameCoalescer {
    pub(super) fn new() -> Self {
        Self {
            expected_mask: 0,
            pending_fresh_mask: 0,
            pending_any_fresh: false,
            first_pending_at: None,
            last_missed_mask: 0,
            missed: [0; 64],
        }
    }

    /// Incorporates the latest `poll_sources` result at `now`, dropping disappeared/hidden
    /// panes from `expected_mask` and accumulating newly arrived frames for this refresh.
    pub(super) fn note_poll_at(&mut self, poll: PollSummary, now: Instant) {
        let gone = self.expected_mask & !poll.visible_source_mask;
        if gone != 0 {
            let mut bits = gone;
            while bits != 0 {
                let idx = bits.trailing_zeros() as usize;
                if let Some(m) = self.missed.get_mut(idx) {
                    *m = 0;
                }
                bits &= bits - 1;
            }
        }
        self.expected_mask &= poll.visible_source_mask;
        self.last_missed_mask &= poll.visible_source_mask;
        self.pending_fresh_mask &= poll.visible_source_mask;
        self.pending_fresh_mask |= poll.fresh_mask;
        self.pending_any_fresh |= poll.any_fresh;
        if self.has_pending_frame() {
            if self.first_pending_at.is_none() {
                self.first_pending_at = Some(now);
            }
        } else {
            self.first_pending_at = None;
        }
    }

    pub(super) fn note_poll(&mut self, poll: PollSummary) {
        self.note_poll_at(poll, Instant::now());
    }

    #[inline]
    pub(super) fn has_pending_frame(&self) -> bool {
        self.pending_any_fresh || self.pending_fresh_mask != 0
    }

    /// Decides whether to present immediately or wait in `poll()` for remaining expected
    /// panes. Early arrivals wait up to `last_present + late_latch_window`; steady-state
    /// arrivals at or past `last_present + late_latch_window` wait up to
    /// `first_pending_at + coalesce_skew_window`; a late peer arriving right after a
    /// partial present bypasses waiting so it catches up immediately.
    pub(super) fn action_at(
        &self,
        cur_sync: u8,
        refresh_hz: u32,
        dirty: bool,
        last_present: Option<Instant>,
        any_visible_shm: bool,
        now: Instant,
    ) -> CoalesceAction {
        if dirty || cur_sync == 0 || !self.has_pending_frame() {
            return CoalesceAction::PresentNow;
        }
        let expected = self.expected_mask;
        if expected.count_ones() < 2 || (self.pending_fresh_mask & expected) == expected {
            return CoalesceAction::PresentNow;
        }
        if (self.pending_fresh_mask & self.last_missed_mask) != 0 {
            return CoalesceAction::PresentNow;
        }
        let late_latch = last_present.map(|prev| prev + late_latch_window(refresh_hz, cur_sync));
        let deadline = match late_latch {
            Some(ll) if now < ll => ll,
            _ => match self.first_pending_at {
                Some(first) => first + coalesce_skew_window(refresh_hz, cur_sync),
                None => return CoalesceAction::PresentNow,
            },
        };
        let Some(rem) = deadline.checked_duration_since(now) else {
            return CoalesceAction::PresentNow;
        };
        if rem < Duration::from_millis(1) {
            return CoalesceAction::PresentNow;
        }
        let max_ms = if any_visible_shm { 2 } else { 16 };
        CoalesceAction::WaitMs((rem.as_millis().min(max_ms as u128) as i32).max(1))
    }

    pub(super) fn action(
        &self,
        cur_sync: u8,
        refresh_hz: u32,
        dirty: bool,
        last_present: Option<Instant>,
        any_visible_shm: bool,
    ) -> CoalesceAction {
        self.action_at(
            cur_sync,
            refresh_hz,
            dirty,
            last_present,
            any_visible_shm,
            Instant::now(),
        )
    }

    /// Records a completed present: adds arriving panes to `expected_mask`, resets their
    /// miss counters, and retires panes that miss `COALESCE_MISS_LIMIT` consecutive
    /// non-dirty refreshes. A late-peer catch-up present clears its missed bit without
    /// penalizing panes that already presented on the same refresh.
    pub(super) fn on_present(&mut self, was_dirty: bool) {
        let is_late_peer_catchup =
            !was_dirty && (self.pending_fresh_mask & self.last_missed_mask) != 0;
        if self.pending_fresh_mask != 0 {
            let mut arrived = self.pending_fresh_mask;
            while arrived != 0 {
                let idx = arrived.trailing_zeros() as usize;
                self.expected_mask |= 1u64 << idx;
                if let Some(m) = self.missed.get_mut(idx) {
                    *m = 0;
                }
                arrived &= arrived - 1;
            }
            if is_late_peer_catchup {
                self.last_missed_mask &= !self.pending_fresh_mask;
            } else if !was_dirty {
                let mut missing = self.expected_mask & !self.pending_fresh_mask;
                let mut next_missed_mask = 0u64;
                while missing != 0 {
                    let idx = missing.trailing_zeros() as usize;
                    if let Some(m) = self.missed.get_mut(idx) {
                        *m = m.saturating_add(1);
                        if *m >= COALESCE_MISS_LIMIT {
                            self.expected_mask &= !(1u64 << idx);
                            *m = 0;
                        } else {
                            next_missed_mask |= 1u64 << idx;
                        }
                    }
                    missing &= missing - 1;
                }
                self.last_missed_mask = next_missed_mask;
            } else {
                self.last_missed_mask = 0;
            }
        } else if was_dirty {
            self.last_missed_mask = 0;
        }
        self.pending_fresh_mask = 0;
        self.pending_any_fresh = false;
        self.first_pending_at = None;
    }
}
