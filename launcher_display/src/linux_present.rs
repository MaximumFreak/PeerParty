//! Shared Linux Vulkan compositor frame-loop helpers used by both the Wayland and
//! X11/Gamescope compositor backends (`wayland.rs` and `x11/event_loop.rs`).

#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN};
use peerparty_protocol::session::PaneRect;

use crate::x11::{
    OUT_OF_DATE, PresentInfo, SUBOPTIMAL, Shared, Swap, SwapFns, VK_PRESENT_MODE_MAILBOX_KHR, Want,
    effective_egui_layer, effective_overlay, lock, pane_became_live, present_mode_name,
    should_detach_old_ring, vsync_divisor_interval_for,
};
use peerparty_launcher_gfx::gpu_egui::{EguiLayer, EguiTextureCache};
use peerparty_launcher_gfx::vkblit::{BlitPane, Blitter, OverlayPixels, PRESENT_SRC, UNDEFINED};

/// Samples up to 64 evenly-spaced BGRA/RGBA pixels to check whether a captured frame
/// contains any non-black RGB content (diagnostic-only, called once per surface set).
pub(super) fn sample_frame_nonblack(data: &[u8]) -> bool {
    let pixels = data.len() / 4;
    if pixels == 0 {
        return false;
    }
    let step = (pixels / 64).max(1);
    let mut idx = 0usize;
    while idx < pixels {
        let off = idx * 4;
        if data[off] != 0 || data[off + 1] != 0 || data[off + 2] != 0 {
            return true;
        }
        idx += step;
    }
    false
}

/// Synchronizes `shared.want` into the compositor's local `wants` list, detaching
/// superseded `RingHeader`s and resetting per-pane blit/DMA-BUF tracking.
/// Returns `true` when the want revision changed.
pub(super) fn sync_wants(
    shared: &Shared,
    seen: &mut u64,
    wants: &mut Vec<Want>,
    takes: &mut Vec<Option<(usize, u32)>>,
    dmabuf_seqs: &mut Vec<u64>,
    blitter: &mut Blitter,
) -> bool {
    let w = lock(&shared.want);
    if w.0 == *seen {
        return false;
    }
    *seen = w.0;
    for (i, (old, new)) in wants.iter().zip(w.1.iter()).enumerate() {
        let same = match (&old.frames, &new.frames) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same_dmabuf = match (&old.dmabuf, &new.dmabuf) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same || !same_dmabuf {
            takes[i] = None;
            dmabuf_seqs[i] = 0;
            blitter.forget(i);
        }
        let new_has_source = new.frames.is_some() || new.dmabuf.is_some();
        if should_detach_old_ring(
            old.preview,
            new.preview,
            same && same_dmabuf,
            new_has_source,
        ) && let Some(r) = &old.ring
        {
            r.header().set_flag(FLAG_COMPOSITOR_LIVE, false);
            r.header().set_flag(FLAG_HIDDEN, false);
            r.header().stop_reading();
            r.signal_pace();
        }
    }
    let still_owned = |ring: &Arc<peerparty_launcher_gfx::ring::RingBlock>| {
        w.1.iter()
            .any(|x| !x.preview && x.ring.as_ref().is_some_and(|r| Arc::ptr_eq(r, ring)))
    };
    for (i, old) in wants.iter().enumerate().skip(w.1.len()) {
        blitter.forget(i);
        if !old.preview
            && let Some(r) = &old.ring
            && !still_owned(r)
        {
            r.header().set_flag(FLAG_COMPOSITOR_LIVE, false);
            r.header().set_flag(FLAG_HIDDEN, false);
            r.header().stop_reading();
            r.signal_pace();
        }
    }
    *wants = w.1.clone();
    let host_caps = blitter.host_dmabuf_caps();
    for want in wants.iter() {
        if let Some(dmabuf) = &want.dmabuf {
            dmabuf.set_host_caps(host_caps.clone());
        }
    }
    takes.resize(wants.len(), None);
    dmabuf_seqs.resize(wants.len(), 0);
    true
}

/// Result of polling all panes' DMA-BUF and shared-memory frame sources for one loop pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PollSummary {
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

/// Updates `RingHeader` live/hidden pacing flags, polls DMA-BUF & ring-buffer sources
/// for newly published frames, and refreshes `live_buf`.
pub(super) fn poll_sources(
    shared: &Shared,
    wants: &[Want],
    takes: &mut [Option<(usize, u32)>],
    dmabuf_seqs: &mut [u64],
    live_buf: &mut Vec<bool>,
) -> PollSummary {
    let mut summary = PollSummary::default();
    let any_visible = shared.session_any_visible.load(Ordering::Acquire)
        || wants.iter().any(|w| w.dest.width > 0 && w.dest.height > 0);
    for (i, want) in wants.iter().enumerate() {
        let visible = want.dest.width > 0 && want.dest.height > 0;
        let has_dmabuf_surface = want.dmabuf.as_ref().is_some_and(|d| d.surface().is_some());
        if !want.preview
            && let Some(ring) = &want.ring
        {
            let live_now = want.frames.is_some() || has_dmabuf_surface;
            let hidden_now = any_visible && !visible;
            let was_live = ring.header().set_flag(FLAG_COMPOSITOR_LIVE, live_now);
            let was_hidden = ring.header().set_flag(FLAG_HIDDEN, hidden_now);
            if (was_live && !live_now) || (was_hidden && !hidden_now) {
                ring.signal_pace();
            }
        }
        if visible {
            let mut pane_fresh = false;
            if let Some(dmabuf) = &want.dmabuf {
                let seq = dmabuf.latest_seq();
                if seq != dmabuf_seqs[i] {
                    dmabuf_seqs[i] = seq;
                    pane_fresh = true;
                }
            }
            if let (Some(frames), Some(ring)) = (&want.frames, &want.ring) {
                let frame = if want.preview {
                    ring.header().peek_published(frames.generation)
                } else {
                    ring.header().take(frames.generation)
                };
                if let Some(p) = frame {
                    if takes[i] != Some((p.slot, p.seq)) {
                        pane_fresh = true;
                    }
                    takes[i] = Some((p.slot, p.seq));
                }
            }
            if pane_fresh {
                summary.any_fresh = true;
                if i < 64 {
                    summary.fresh_mask |= 1u64 << i;
                }
            }
        }
    }
    live_buf.clear();
    for (i, (w, t)) in wants.iter().zip(takes.iter()).enumerate() {
        let has_dmabuf = w.dmabuf.as_ref().is_some_and(|d| d.surface().is_some());
        let has_imported_dmabuf = w
            .dmabuf
            .as_ref()
            .is_some_and(|d| d.surface().is_some() && d.is_imported());
        let is_live = (w.frames.is_some() && t.is_some()) || (has_dmabuf && dmabuf_seqs[i] > 0);
        live_buf.push(is_live);
        if (w.frames.is_some() || has_dmabuf) && w.dest.width > 0 && w.dest.height > 0 {
            summary.any_visible_source = true;
            if i < 64 {
                summary.visible_source_mask |= 1u64 << i;
            }
            if w.frames.is_some() && !has_imported_dmabuf {
                summary.any_visible_shm = true;
            }
        }
    }
    summary
}

/// Fills `panes_buf` with `BlitPane` descriptors, scaling pane destinations into the
/// stage rect when the layout studio stage preview is active.
pub(super) fn build_blit_panes(
    wants: &[Want],
    takes: &[Option<(usize, u32)>],
    cur_stage: Option<((u32, u32), [f32; 4])>,
    cur_upscale: bool,
    panes_buf: &mut Vec<BlitPane>,
) {
    panes_buf.clear();
    for (w, t) in wants.iter().zip(takes.iter()) {
        let dest = if let Some(((sw, sh), r)) = cur_stage {
            let sx = r[2].max(1.0) / sw.max(1) as f32;
            let sy = r[3].max(1.0) / sh.max(1) as f32;
            let x0 = (r[0] + w.dest.x as f32 * sx).round();
            let y0 = (r[1] + w.dest.y as f32 * sy).round();
            let x1 = (r[0] + (w.dest.x as f32 + w.dest.width as f32) * sx).round();
            let y1 = (r[1] + (w.dest.y as f32 + w.dest.height as f32) * sy).round();
            PaneRect {
                x: x0 as i32,
                y: y0 as i32,
                width: (x1 - x0).max(0.0) as u32,
                height: (y1 - y0).max(0.0) as u32,
            }
        } else {
            w.dest
        };
        panes_buf.push(BlitPane {
            dest,
            uv: w.uv,
            z: w.z,
            rotation: w.rotation,
            sharpen: cur_upscale,
            frames: w.frames.clone(),
            take: *t,
            dmabuf: w.dmabuf.clone(),
        });
    }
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
            unsafe {
                libc::prctl(libc::PR_SET_TIMERSLACK, 1, 0, 0, 0);
            }
            let raw = unsafe {
                libc::timerfd_create(
                    libc::CLOCK_MONOTONIC,
                    libc::TFD_NONBLOCK | libc::TFD_CLOEXEC,
                )
            };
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
            if unsafe { libc::timerfd_settime(fd.as_raw_fd(), 0, &spec, std::ptr::null_mut()) } != 0
            {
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
                let r = unsafe { libc::poll(&mut pfd, 1, 10) };
                if r < 0 {
                    if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    break;
                }
                if r > 0 {
                    let mut expirations = 0u64;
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

/// Logs first-frame non-black diagnostics once per surface set and marks non-preview
/// `RingHeader`s as presented for every pane in `drawn`.
pub(super) fn finish_drawn_panes(
    backend: &str,
    monitor: usize,
    wants: &[Want],
    takes: &[Option<(usize, u32)>],
    panes_buf: &[BlitPane],
    drawn: impl IntoIterator<Item = usize>,
    logged_frame_gen: &mut Vec<Option<u32>>,
    swap: Option<&Swap>,
) {
    for i in drawn {
        if let (Some(frames), Some((slot, _))) = (&wants[i].frames, takes.get(i).copied().flatten())
        {
            if logged_frame_gen.len() <= i {
                logged_frame_gen.resize(i + 1, None);
            }
            if logged_frame_gen[i] != Some(frames.generation) {
                logged_frame_gen[i] = Some(frames.generation);
                let nonblack = sample_frame_nonblack(frames.slot(slot));
                let mode_name = swap.map_or("NONE", |s| present_mode_name(s.present_mode));
                let (dst_w, dst_h) = panes_buf
                    .get(i)
                    .map_or((0, 0), |p| (p.dest.width, p.dest.height));
                peerparty_launcher_rt::logging::shell_note(&format!(
                    "{backend}: mon {monitor} first frame pane={} set={} src={}x{} dst={}x{} nonblack={nonblack} mode={mode_name}",
                    i + 1,
                    frames.generation,
                    frames.width,
                    frames.height,
                    dst_w,
                    dst_h,
                ));
            }
        }
    }
    for w in wants {
        if !w.preview
            && w.dest.width > 0
            && w.dest.height > 0
            && let Some(ring) = &w.ring
        {
            ring.header().presented();
            ring.signal_pace();
        }
    }
}

/// Clears compositor live/hidden flags and stops reading on every non-preview ring
/// during compositor shutdown.
pub(super) fn detach_all_rings(wants: &[Want]) {
    for w in wants {
        if !w.preview
            && let Some(r) = &w.ring
        {
            r.header().set_flag(FLAG_COMPOSITOR_LIVE, false);
            r.header().set_flag(FLAG_HIDDEN, false);
            r.header().stop_reading();
            r.signal_pace();
        }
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
/// avoid 500 Hz mmap polling.
pub(super) fn idle_poll_timeout_ms(
    any_visible_source: bool,
    any_visible_shm: bool,
    last_frame_elapsed: Duration,
) -> i32 {
    if !any_visible_source {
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
                self.missed[idx] = 0;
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
                self.missed[idx] = 0;
                arrived &= arrived - 1;
            }
            if is_late_peer_catchup {
                self.last_missed_mask &= !self.pending_fresh_mask;
            } else if !was_dirty {
                let mut missing = self.expected_mask & !self.pending_fresh_mask;
                let mut next_missed_mask = 0u64;
                while missing != 0 {
                    let idx = missing.trailing_zeros() as usize;
                    self.missed[idx] = self.missed[idx].saturating_add(1);
                    if self.missed[idx] >= COALESCE_MISS_LIMIT {
                        self.expected_mask &= !(1u64 << idx);
                        self.missed[idx] = 0;
                    } else {
                        next_missed_mask |= 1u64 << idx;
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

/// Shared Vulkan compositor frame-loop state and present step used by both X11 and
/// native Wayland backends.
pub(super) struct PresentLoop {
    wants: Vec<Want>,
    seen: u64,
    ov_seen: u64,
    egui_seen: u64,
    egui_toast_seen: u64,
    toast_seen: u64,
    stage_seen: u64,
    cur_overlay: Option<Arc<OverlayPixels>>,
    cur_egui: Option<Arc<EguiLayer>>,
    egui_tex_cache: EguiTextureCache,
    cur_egui_toast: Option<Arc<EguiLayer>>,
    egui_toast_tex_cache: EguiTextureCache,
    cur_toast: Option<Arc<OverlayPixels>>,
    cur_stage: Option<((u32, u32), [f32; 4])>,
    takes: Vec<Option<(usize, u32)>>,
    dmabuf_seqs: Vec<u64>,
    live_buf: Vec<bool>,
    last_live: Vec<bool>,
    logged_frame_gen: Vec<Option<u32>>,
    panes_buf: Vec<BlitPane>,
    last_frame_at: Instant,
    pub dirty: bool,
    pub last_present: Option<Instant>,
    coalescer: FrameCoalescer,
    pace_timer: PaceTimer,
}

impl PresentLoop {
    pub(super) fn new() -> Self {
        Self {
            wants: Vec::new(),
            seen: u64::MAX,
            ov_seen: 0,
            egui_seen: 0,
            egui_toast_seen: 0,
            toast_seen: 0,
            stage_seen: 0,
            cur_overlay: None,
            cur_egui: None,
            egui_tex_cache: EguiTextureCache::default(),
            cur_egui_toast: None,
            egui_toast_tex_cache: EguiTextureCache::default(),
            cur_toast: None,
            cur_stage: None,
            takes: Vec::new(),
            dmabuf_seqs: Vec::new(),
            live_buf: Vec::new(),
            last_live: Vec::new(),
            logged_frame_gen: Vec::new(),
            panes_buf: Vec::new(),
            last_frame_at: Instant::now(),
            dirty: true,
            last_present: None,
            coalescer: FrameCoalescer::new(),
            pace_timer: PaceTimer::new(),
        }
    }

    pub(super) fn overlay_open(&self) -> bool {
        self.cur_overlay.is_some() || self.cur_egui.is_some()
    }

    /// Synchronizes overlay, GPU egui, toast, and stage state from `shared`.
    /// Returns `true` if a full overlay/shell layer just opened (was previously closed).
    pub(super) fn sync_overlays(&mut self, shared: &Shared) -> bool {
        let mut shell_opened = false;
        {
            let ov = lock(&shared.overlay);
            if ov.0 != self.ov_seen {
                self.ov_seen = ov.0;
                if self.cur_overlay.is_none() && self.cur_egui.is_none() && ov.1.is_some() {
                    shell_opened = true;
                }
                self.cur_overlay = ov.1.clone();
                self.dirty = true;
            }
        }
        {
            let (deltas, next_layer) = {
                let mut eg = lock(&shared.egui_overlay);
                let deltas = std::mem::take(&mut eg.deltas);
                let next_layer = if eg.rev != self.egui_seen {
                    self.egui_seen = eg.rev;
                    Some(eg.layer.clone())
                } else {
                    None
                };
                (deltas, next_layer)
            };
            let had_deltas = !deltas.is_empty();
            for d in deltas {
                self.egui_tex_cache.apply_delta(d);
            }
            if let Some(layer) = next_layer {
                if self.cur_overlay.is_none() && self.cur_egui.is_none() && layer.is_some() {
                    shell_opened = true;
                }
                self.cur_egui = layer;
                self.dirty = true;
            } else if had_deltas && self.cur_egui.is_some() {
                self.dirty = true;
            }
        }
        {
            let (deltas, next_layer) = {
                let mut et = lock(&shared.egui_toast);
                let deltas = std::mem::take(&mut et.deltas);
                let next_layer = if et.rev != self.egui_toast_seen {
                    self.egui_toast_seen = et.rev;
                    Some(et.layer.clone())
                } else {
                    None
                };
                (deltas, next_layer)
            };
            let had_deltas = !deltas.is_empty();
            for d in deltas {
                self.egui_toast_tex_cache.apply_delta(d);
            }
            if let Some(layer) = next_layer {
                self.cur_egui_toast = layer;
                if !self.overlay_open() {
                    self.dirty = true;
                }
            } else if had_deltas && self.cur_egui_toast.is_some() && !self.overlay_open() {
                self.dirty = true;
            }
        }
        {
            let t = lock(&shared.toast);
            if t.0 != self.toast_seen {
                self.toast_seen = t.0;
                self.cur_toast = t.1.clone();
                if !self.overlay_open() {
                    self.dirty = true;
                }
            }
        }
        {
            let st = lock(&shared.stage);
            if st.0 != self.stage_seen {
                self.stage_seen = st.0;
                self.cur_stage = st.1;
                self.dirty = true;
            }
        }
        shell_opened
    }

    /// Synchronizes pane wants, polls all DMA-BUF/SHM sources, and updates `shared.live`.
    /// Returns `(poll, Some((newly_live, any_live)))` when pane liveness changed.
    pub(super) fn sync_wants_and_poll(
        &mut self,
        shared: &Shared,
        blitter: &mut Blitter,
    ) -> (PollSummary, Option<(bool, bool)>) {
        if sync_wants(
            shared,
            &mut self.seen,
            &mut self.wants,
            &mut self.takes,
            &mut self.dmabuf_seqs,
            blitter,
        ) {
            self.dirty = true;
        }
        let poll = poll_sources(
            shared,
            &self.wants,
            &mut self.takes,
            &mut self.dmabuf_seqs,
            &mut self.live_buf,
        );
        self.coalescer.note_poll(poll);
        if poll.any_fresh {
            self.last_frame_at = Instant::now();
        }
        let live_change = if self.live_buf != self.last_live {
            let newly_live = pane_became_live(&self.last_live, &self.live_buf);
            let any_live = self.live_buf.iter().any(|&v| v);
            self.last_live.clone_from(&self.live_buf);
            lock(&shared.live).clone_from(&self.live_buf);
            Some((newly_live, any_live))
        } else {
            None
        };
        (poll, live_change)
    }

    /// Runs idle wait, pacing, coalescing, swapchain acquire, record/submit, present, and
    /// `OUT_OF_DATE`/`SUBOPTIMAL` recreation for one loop iteration. Returns `false` if
    /// the compositor loop should terminate (quit requested or fatal poll error).
    pub(super) fn step_present(
        &mut self,
        backend: &str,
        monitor: usize,
        shared: &Shared,
        cur_sync: u8,
        cur_upscale: bool,
        poll: PollSummary,
        b: &mut Blitter,
        f: &SwapFns,
        swap: &mut Option<Swap>,
        mut poll_fn: impl FnMut(i32) -> bool,
        mut recreate_swap: impl FnMut(&mut Blitter, &mut Option<Swap>) -> bool,
    ) -> bool {
        if swap.is_none() {
            if !poll_fn(50) {
                return false;
            }
            if shared.quit.load(Ordering::Acquire) {
                return false;
            }
            recreate_swap(b, swap);
            if swap.is_some() {
                self.last_present = None;
                self.dirty = true;
            }
            return true;
        }
        if !self.coalescer.has_pending_frame() && !self.dirty {
            let timeout_ms = idle_poll_timeout_ms(
                poll.any_visible_source,
                poll.any_visible_shm,
                self.last_frame_at.elapsed(),
            );
            return poll_fn(timeout_ms);
        }
        let is_mailbox = swap_is_mailbox(swap.as_ref());
        let refresh_hz = shared.refresh_hz.load(Ordering::Acquire);
        let mut paced_finish = false;
        match pace_action(is_mailbox, cur_sync, refresh_hz, self.last_present) {
            PaceAction::PresentNow => {}
            PaceAction::PollMs(timeout_ms) => return poll_fn(timeout_ms),
            PaceAction::FinishAt(deadline) => {
                paced_finish = true;
                self.pace_timer.finish_deadline(deadline, &shared.quit);
                if shared.quit.load(Ordering::Acquire) {
                    return false;
                }
                let late_poll = poll_sources(
                    shared,
                    &self.wants,
                    &mut self.takes,
                    &mut self.dmabuf_seqs,
                    &mut self.live_buf,
                );
                self.coalescer.note_poll(late_poll);
                if late_poll.any_fresh {
                    self.last_frame_at = Instant::now();
                }
            }
        }
        if !paced_finish {
            match self.coalescer.action(
                cur_sync,
                refresh_hz,
                self.dirty,
                self.last_present,
                poll.any_visible_shm,
            ) {
                CoalesceAction::PresentNow => {}
                CoalesceAction::WaitMs(timeout_ms) => return poll_fn(timeout_ms),
            }
        }
        if shared.quit.load(Ordering::Acquire) {
            return false;
        }
        if !b.wait_slot() {
            return true;
        }
        if shared.quit.load(Ordering::Acquire) {
            return false;
        }
        let Some(s) = swap.as_ref() else {
            return true;
        };
        let acq_sem = s.acquired[b.frame_slot()];
        let (swap_handle, swap_size, swap_format, can_render_target) =
            (s.swap, s.size, s.format, s.can_render_target);
        let mut index = 0u32;
        let acquire_res =
            unsafe { (f.acquire)(b.dev, swap_handle, 1_000_000_000, acq_sem, 0, &mut index) };
        if acquire_res == OUT_OF_DATE {
            recreate_swap(b, swap);
            self.last_present = None;
            self.dirty = true;
            return true;
        }
        if acquire_res != 0 && acquire_res != SUBOPTIMAL {
            return true;
        }
        build_blit_panes(
            &self.wants,
            &self.takes,
            self.cur_stage,
            cur_upscale,
            &mut self.panes_buf,
        );
        let Some((target, target_layout, rendered)) = swap.as_ref().and_then(|s| {
            Some((
                *s.images.get(index as usize)?,
                *s.image_layouts.get(index as usize)?,
                *s.rendered.get(index as usize)?,
            ))
        }) else {
            return true;
        };
        let active_egui = effective_egui_layer(
            self.cur_egui
                .as_deref()
                .map(|layer| (layer, self.egui_seen, &self.egui_tex_cache)),
            self.cur_overlay.is_some(),
            self.cur_egui_toast
                .as_deref()
                .map(|layer| (layer, self.egui_toast_seen, &self.egui_toast_tex_cache)),
        );
        let active_overlay = if active_egui.is_some() {
            None
        } else {
            effective_overlay(self.cur_overlay.as_deref(), self.cur_toast.as_deref())
        };
        let active_overlay_rev = if self.cur_overlay.is_some() {
            (self.ov_seen << 1) | 1
        } else {
            self.toast_seen << 1
        };
        let drawn = b.record_with_egui_fmt(
            target,
            swap_size,
            swap_format,
            can_render_target,
            target_layout,
            PRESENT_SRC,
            &self.panes_buf,
            active_overlay,
            active_overlay_rev,
            active_egui,
        );
        if !b.submit(acq_sem, rendered) {
            recreate_swap(b, swap);
            self.last_present = None;
            self.dirty = true;
            return true;
        }
        if shared.quit.load(Ordering::Acquire) {
            return false;
        }
        let pi = PresentInfo {
            s_type: 1000001001,
            next: 0,
            wait_count: 1,
            waits: &rendered,
            swap_count: 1,
            swaps: &swap_handle,
            indices: &index,
            results: std::ptr::null_mut(),
        };
        let present_res = unsafe { (f.present)(b.queue, &pi) };
        if let Some(s) = swap.as_mut()
            && let Some(l) = s.image_layouts.get_mut(index as usize)
        {
            *l = if present_res == 0 || present_res == SUBOPTIMAL {
                PRESENT_SRC
            } else {
                UNDEFINED
            };
        }
        if present_res == 0 || present_res == SUBOPTIMAL {
            self.last_present = Some(next_present_timestamp(
                is_mailbox,
                cur_sync,
                shared.refresh_hz.load(Ordering::Acquire),
                self.last_present,
                Instant::now(),
            ));
        }
        finish_drawn_panes(
            backend,
            monitor,
            &self.wants,
            &self.takes,
            &self.panes_buf,
            drawn,
            &mut self.logged_frame_gen,
            swap.as_ref(),
        );
        self.coalescer.on_present(self.dirty);
        self.dirty = false;
        if swapchain_needs_recreate_after_present(acquire_res, present_res) {
            b.wait();
            let resized = recreate_swap(b, swap);
            if present_res == OUT_OF_DATE || resized {
                self.last_present = None;
                self.dirty = true;
            }
        }
        true
    }

    pub(super) fn detach_all_rings(&self) {
        detach_all_rings(&self.wants);
    }
}

fn swapchain_needs_recreate_after_present(acquire_res: i32, present_res: i32) -> bool {
    acquire_res == SUBOPTIMAL || present_res == OUT_OF_DATE || present_res == SUBOPTIMAL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swapchain_recreate_preserves_acquire_suboptimal() {
        assert!(!swapchain_needs_recreate_after_present(0, 0));
        assert!(swapchain_needs_recreate_after_present(SUBOPTIMAL, 0));
        assert!(swapchain_needs_recreate_after_present(0, SUBOPTIMAL));
        assert!(swapchain_needs_recreate_after_present(0, OUT_OF_DATE));
        assert!(swapchain_needs_recreate_after_present(
            SUBOPTIMAL, SUBOPTIMAL
        ));
    }

    #[test]
    fn sample_frame_nonblack_detects_content() {
        assert!(!sample_frame_nonblack(&[]));
        assert!(!sample_frame_nonblack(&[0u8; 64]));
        // Pure alpha with zero RGB is still black.
        let mut alpha_only = vec![0u8; 64];
        for px in alpha_only.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        assert!(!sample_frame_nonblack(&alpha_only));
        alpha_only[1] = 12;
        assert!(sample_frame_nonblack(&alpha_only));
    }

    #[test]
    fn mailbox_present_timestamp_compensates_small_jitter() {
        let base = Instant::now();
        let gap = vsync_divisor_interval_for(2, 60, true).unwrap();
        let slightly_late = base + gap + Duration::from_millis(2);
        // Within one frame gap of `prev + gap`, stay phase-locked to `prev + gap`.
        assert_eq!(
            next_present_timestamp(true, 2, 60, Some(base), slightly_late),
            base + gap
        );
        // After a long stall (> 2*gap), resync to `now`.
        let stalled = base + gap * 3;
        assert_eq!(
            next_present_timestamp(true, 2, 60, Some(base), stalled),
            stalled
        );
        // Non-mailbox always records `now`.
        assert_eq!(
            next_present_timestamp(false, 2, 60, Some(base), slightly_late),
            slightly_late
        );
        // Native Wayland 1x VSync in MAILBOX also stays phase-locked to `prev + 1/hz`.
        let gap1 = vsync_divisor_interval_for(1, 60, true).expect("mailbox 1x interval");
        let slightly_late1 = base + gap1 + Duration::from_millis(2);
        assert_eq!(
            next_present_timestamp(true, 1, 60, Some(base), slightly_late1),
            base + gap1
        );
        let stalled1 = base + gap1 * 3;
        assert_eq!(
            next_present_timestamp(true, 1, 60, Some(base), stalled1),
            stalled1
        );
        assert_eq!(
            next_present_timestamp(false, 1, 60, Some(base), slightly_late1),
            slightly_late1
        );
        assert_eq!(
            next_present_timestamp(true, 0, 60, Some(base), slightly_late1),
            slightly_late1
        );
    }

    #[test]
    fn pace_action_splits_coarse_poll_and_sub_2ms_deadline_tail() {
        let base = Instant::now();
        let gap = vsync_divisor_interval_for(2, 60, true).unwrap();
        let deadline = base + gap;

        // Well before deadline: poll event fds up to 4 ms.
        assert_eq!(
            pace_action_at(true, 2, 60, Some(base), base + Duration::from_millis(4)),
            PaceAction::PollMs(4)
        );
        // Just over the 2 ms window (e.g. 2.5 ms left): poll 1 ms so we land inside the tail.
        assert_eq!(
            pace_action_at(
                true,
                2,
                60,
                Some(base),
                deadline - Duration::from_micros(2500)
            ),
            PaceAction::PollMs(1)
        );
        // Inside the final 2 ms window: finish directly on exact deadline.
        assert_eq!(
            pace_action_at(
                true,
                2,
                60,
                Some(base),
                deadline - Duration::from_micros(1500)
            ),
            PaceAction::FinishAt(deadline)
        );
        // At or past deadline: present immediately.
        assert_eq!(
            pace_action_at(true, 2, 60, Some(base), deadline),
            PaceAction::PresentNow
        );
        assert_eq!(
            pace_action_at(true, 2, 60, Some(base), deadline + Duration::from_millis(1)),
            PaceAction::PresentNow
        );
        // Native Wayland 1x VSync in MAILBOX software-paces at 1/hz.
        let gap1 = vsync_divisor_interval_for(1, 60, true).expect("mailbox 1x interval");
        let deadline1 = base + gap1;
        assert_eq!(
            pace_action_at(true, 1, 60, Some(base), base),
            PaceAction::PollMs(4)
        );
        assert_eq!(
            pace_action_at(
                true,
                1,
                60,
                Some(base),
                deadline1 - Duration::from_micros(2500)
            ),
            PaceAction::PollMs(1)
        );
        assert_eq!(
            pace_action_at(
                true,
                1,
                60,
                Some(base),
                deadline1 - Duration::from_micros(1500)
            ),
            PaceAction::FinishAt(deadline1)
        );
        assert_eq!(
            pace_action_at(true, 1, 60, Some(base), deadline1),
            PaceAction::PresentNow
        );
        // FIFO 1x VSync and unsynced modes (MAILBOX or FIFO) never software-pace.
        assert_eq!(
            pace_action_at(false, 1, 60, Some(base), base),
            PaceAction::PresentNow
        );
        assert_eq!(
            pace_action_at(true, 0, 60, Some(base), base),
            PaceAction::PresentNow
        );
        assert_eq!(
            pace_action_at(false, 0, 60, Some(base), base),
            PaceAction::PresentNow
        );
    }

    #[test]
    fn late_latch_window_matches_refresh_and_divisor() {
        assert_eq!(
            late_latch_window(60, 1),
            Duration::from_micros(16_666 - 2_500)
        );
        assert_eq!(
            late_latch_window(90, 1),
            Duration::from_micros(11_111 - 2_500)
        );
        assert_eq!(
            late_latch_window(120, 1),
            Duration::from_micros(8_333 - 2_083)
        );
        assert_eq!(
            late_latch_window(60, 2),
            Duration::from_micros(33_333 - 2_500)
        );
    }

    #[test]
    fn coalesce_skew_window_matches_refresh_and_divisor() {
        assert_eq!(coalesce_skew_window(60, 1), Duration::from_micros(4_000));
        assert_eq!(coalesce_skew_window(90, 1), Duration::from_micros(2_777));
        assert_eq!(coalesce_skew_window(120, 1), Duration::from_micros(2_083));
        assert_eq!(coalesce_skew_window(60, 2), Duration::from_micros(4_000));
    }

    #[test]
    fn idle_poll_timeout_avoids_500hz_polling_for_dmabuf() {
        assert_eq!(
            idle_poll_timeout_ms(false, false, Duration::from_millis(5)),
            200
        );
        assert_eq!(
            idle_poll_timeout_ms(true, false, Duration::from_millis(5)),
            50
        );
        assert_eq!(
            idle_poll_timeout_ms(true, true, Duration::from_millis(5)),
            2
        );
        assert_eq!(
            idle_poll_timeout_ms(true, true, Duration::from_millis(200)),
            12
        );
    }

    fn poll_bits(fresh: u64, visible: u64, shm: bool) -> PollSummary {
        PollSummary {
            fresh_mask: fresh,
            any_fresh: fresh != 0,
            visible_source_mask: visible,
            any_visible_shm: shm,
            any_visible_source: visible != 0,
        }
    }

    #[test]
    fn coalescer_waits_for_second_pane_then_presents_once() {
        let mut c = FrameCoalescer::new();
        let t0 = Instant::now();

        // Warm up expected_mask with both panes (0b11).
        c.note_poll_at(poll_bits(0b11, 0b11, false), t0);
        assert_eq!(
            c.action_at(1, 60, false, Some(t0), false, t0 + Duration::from_millis(4)),
            CoalesceAction::PresentNow
        );
        c.on_present(false);

        // Next refresh: P1 arrives early at +4 ms -> wait for P2 (DMA-BUF sleeps full remaining ~10 ms).
        let t1 = t0 + Duration::from_millis(4);
        c.note_poll_at(poll_bits(0b01, 0b11, false), t1);
        assert_eq!(
            c.action_at(1, 60, false, Some(t0), false, t1),
            CoalesceAction::WaitMs(10)
        );
        // SHM fallback caps wait at 2 ms so mmap rings are polled promptly.
        assert_eq!(
            c.action_at(1, 60, false, Some(t0), true, t1),
            CoalesceAction::WaitMs(2)
        );
        // VSync off or UI dirty never waits.
        assert_eq!(
            c.action_at(0, 60, false, Some(t0), false, t1),
            CoalesceAction::PresentNow
        );
        assert_eq!(
            c.action_at(1, 60, true, Some(t0), false, t1),
            CoalesceAction::PresentNow
        );

        // P2 arrives at +7 ms -> all expected panes ready, present immediately.
        let t2 = t0 + Duration::from_millis(7);
        c.note_poll_at(poll_bits(0b10, 0b11, false), t2);
        assert_eq!(
            c.action_at(1, 60, false, Some(t0), false, t2),
            CoalesceAction::PresentNow
        );
        c.on_present(false);
        assert!(!c.has_pending_frame());
    }

    #[test]
    fn coalescer_steady_state_refresh_coalesces_without_split_oscillation() {
        let mut c = FrameCoalescer::new();
        let t0 = Instant::now();
        let period = Duration::from_micros(16_667);

        // Refresh 0: both panes present together at t0.
        c.note_poll_at(poll_bits(0b11, 0b11, false), t0);
        c.on_present(false);
        let mut last_present = Some(t0);

        // Refreshes 1..=3: panes arrive 1 period later, 0.5 ms apart.
        // Even though `now > last_present + late_latch_window`, skew window coalesces them.
        for n in 1u32..=3 {
            let p1_at = t0 + period * n;
            let p2_at = p1_at + Duration::from_micros(500);
            c.note_poll_at(poll_bits(0b01, 0b11, false), p1_at);
            assert_eq!(
                c.action_at(1, 60, false, last_present, false, p1_at),
                CoalesceAction::WaitMs(4)
            );
            c.note_poll_at(poll_bits(0b10, 0b11, false), p2_at);
            assert_eq!(
                c.action_at(1, 60, false, last_present, false, p2_at),
                CoalesceAction::PresentNow
            );
            c.on_present(false);
            last_present = Some(p2_at);
        }
    }

    #[test]
    fn coalescer_late_peer_bypasses_wait_after_partial_present() {
        let mut c = FrameCoalescer::new();
        let t0 = Instant::now();

        // Warm up both panes.
        c.note_poll_at(poll_bits(0b11, 0b11, false), t0);
        c.on_present(false);

        // Refresh 1: P1 arrives at +16.7 ms, waits 4 ms, P2 misses -> P1 presents alone at +20.7 ms.
        let p1_at = t0 + Duration::from_micros(16_667);
        c.note_poll_at(poll_bits(0b01, 0b11, false), p1_at);
        let partial_at = p1_at + Duration::from_millis(4);
        assert_eq!(
            c.action_at(1, 60, false, Some(t0), false, partial_at),
            CoalesceAction::PresentNow
        );
        c.on_present(false);

        // P2 arrives 1 ms later: must bypass waiting (no ~13 ms stall) and not penalize P1.
        let p2_late = partial_at + Duration::from_millis(1);
        c.note_poll_at(poll_bits(0b10, 0b11, false), p2_late);
        assert_eq!(
            c.action_at(1, 60, false, Some(partial_at), false, p2_late),
            CoalesceAction::PresentNow
        );
        c.on_present(false);

        // Next refresh: P1 arrives and still waits for P2 (both remain expected).
        let next_p1 = p2_late + Duration::from_millis(12);
        c.note_poll_at(poll_bits(0b01, 0b11, false), next_p1);
        assert!(matches!(
            c.action_at(1, 60, false, Some(p2_late), false, next_p1),
            CoalesceAction::WaitMs(_)
        ));
    }

    #[test]
    fn coalescer_tolerates_single_miss_and_retires_stalled_pane() {
        let mut c = FrameCoalescer::new();
        let t0 = Instant::now();
        let deadline = t0 + late_latch_window(60, 1);

        // Both panes expected.
        c.note_poll_at(poll_bits(0b11, 0b11, false), t0);
        c.on_present(false);

        // Refresh 1: P2 misses deadline (transient stutter) -> presents at deadline, P2 stays expected.
        c.note_poll_at(poll_bits(0b01, 0b11, false), t0 + Duration::from_millis(4));
        assert_eq!(
            c.action_at(1, 60, false, Some(t0), false, deadline),
            CoalesceAction::PresentNow
        );
        c.on_present(false);

        // Refresh 2: P1 arrives early -> still waits for P2 (1 miss < limit).
        let t2 = t0 + Duration::from_millis(4);
        c.note_poll_at(poll_bits(0b01, 0b11, false), t2);
        assert!(matches!(
            c.action_at(1, 60, false, Some(t0), false, t2),
            CoalesceAction::WaitMs(_)
        ));
        // P2 misses a 2nd consecutive refresh -> retired from expected_mask.
        c.on_present(false);

        // Refresh 3: P1 now presents immediately without waiting for paused P2.
        c.note_poll_at(poll_bits(0b01, 0b11, false), t2);
        assert_eq!(
            c.action_at(1, 60, false, Some(t0), false, t2),
            CoalesceAction::PresentNow
        );
        c.on_present(false);

        // Once P2 resumes publishing, it automatically rejoins expected_mask.
        c.note_poll_at(poll_bits(0b10, 0b11, false), t2);
        c.on_present(true); // dirty present does not penalize P1
        c.note_poll_at(poll_bits(0b01, 0b11, false), t2);
        assert!(matches!(
            c.action_at(1, 60, false, Some(t0), false, t2),
            CoalesceAction::WaitMs(_)
        ));
    }

    #[test]
    fn coalescer_drops_hidden_pane_immediately() {
        let mut c = FrameCoalescer::new();
        let t0 = Instant::now();
        c.note_poll_at(poll_bits(0b11, 0b11, false), t0);
        c.on_present(false);

        // P2 becomes hidden (visible_source_mask drops to 0b01): P1 presents without waiting.
        let t1 = t0 + Duration::from_millis(4);
        c.note_poll_at(poll_bits(0b01, 0b01, false), t1);
        assert_eq!(
            c.action_at(1, 60, false, Some(t0), false, t1),
            CoalesceAction::PresentNow
        );
    }

    #[test]
    fn pace_timer_waits_for_deadline_and_honors_quit() {
        let timer = PaceTimer::new();
        let quit = AtomicBool::new(false);

        // Already-elapsed deadline returns immediately.
        timer.finish_deadline(Instant::now(), &quit);

        // Short 2 ms deadline completes on or after target without hanging.
        let start = Instant::now();
        let target = start + Duration::from_millis(2);
        timer.finish_deadline(target, &quit);
        assert!(Instant::now() >= target, "timer returned before deadline");

        // Pre-set quit flag returns immediately without waiting for a long deadline.
        quit.store(true, Ordering::Release);
        let q_start = Instant::now();
        timer.finish_deadline(q_start + Duration::from_secs(1), &quit);
        assert!(q_start.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn sync_overlays_shares_arc_egui_layers_without_deep_clone() {
        use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64};

        use peerparty_base::sync::Mutex;
        use peerparty_launcher_rt::display::MonitorBounds;

        let shared = Shared {
            want: Mutex::new((0, Vec::new())),
            live: Mutex::new(Vec::new()),
            overlay: Mutex::new((0, None)),
            egui_overlay: Mutex::new(crate::x11::EguiOverlayState::default()),
            egui_toast: Mutex::new(crate::x11::EguiOverlayState::default()),
            supports_gpu_egui: AtomicBool::new(true),
            host_dmabuf_caps: Mutex::new(None),
            toast: Mutex::new((0, None)),
            stage: Mutex::new((0, None)),
            bounds: Mutex::new(MonitorBounds {
                x: 0,
                y: 0,
                width: 1280,
                height: 800,
                dpi: 96,
            }),
            pending_bounds: Mutex::new(None),
            pending_warp: Mutex::new(None),
            xid: AtomicU64::new(0),
            live_scale_120: AtomicU32::new(0),
            click: Mutex::new(None),
            session_any_visible: AtomicBool::new(false),
            hide_cursor: AtomicBool::new(false),
            idle_hide_cursor: AtomicBool::new(false),
            sync_interval: AtomicU8::new(1),
            upscale: AtomicBool::new(true),
            refresh_hz: AtomicU32::new(60),
            resized: AtomicBool::new(false),
            close: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            wake: None,
        };

        let ov_arc = Arc::new(EguiLayer {
            shapes: Vec::new(),
            pixels_per_point: 1.5,
        });
        let toast_arc = Arc::new(EguiLayer {
            shapes: Vec::new(),
            pixels_per_point: 1.0,
        });
        {
            let mut eg = lock(&shared.egui_overlay);
            eg.rev = 1;
            eg.layer = Some(Arc::clone(&ov_arc));
        }
        {
            let mut et = lock(&shared.egui_toast);
            et.rev = 1;
            et.layer = Some(Arc::clone(&toast_arc));
        }

        let mut pl = PresentLoop::new();
        pl.dirty = false;
        assert!(pl.sync_overlays(&shared));
        assert!(pl.dirty);
        assert!(Arc::ptr_eq(
            pl.cur_egui.as_ref().expect("synced overlay"),
            &ov_arc
        ));
        assert!(Arc::ptr_eq(
            pl.cur_egui_toast.as_ref().expect("synced toast"),
            &toast_arc
        ));
    }
}
