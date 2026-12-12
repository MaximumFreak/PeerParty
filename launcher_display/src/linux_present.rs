//! Shared Linux Vulkan compositor frame-loop helpers used by both the Wayland and
//! X11/Gamescope compositor backends (`wayland.rs` and `x11/event_loop.rs`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN};
use peerparty_protocol::session::PaneRect;

use peerparty_launcher_gfx::vkblit::{BlitPane, Blitter};
use crate::x11::{
    Shared, Swap, VK_PRESENT_MODE_MAILBOX_KHR, Want, lock, present_mode_name,
    should_detach_old_ring, vsync_divisor_interval_for,
};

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
        if should_detach_old_ring(old.preview, new.preview, same && same_dmabuf, new_has_source)
            && let Some(r) = &old.ring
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

/// Updates `RingHeader` live/hidden pacing flags, polls DMA-BUF & ring-buffer sources
/// for newly published frames, and refreshes `live_buf`.
/// Returns `(fresh, any_visible_source)`.
pub(super) fn poll_sources(
    shared: &Shared,
    wants: &[Want],
    takes: &mut [Option<(usize, u32)>],
    dmabuf_seqs: &mut [u64],
    live_buf: &mut Vec<bool>,
) -> (bool, bool) {
    let mut fresh = false;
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
            if let Some(dmabuf) = &want.dmabuf {
                let seq = dmabuf.latest_seq();
                if seq != dmabuf_seqs[i] {
                    dmabuf_seqs[i] = seq;
                    fresh = true;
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
                        fresh = true;
                    }
                    takes[i] = Some((p.slot, p.seq));
                }
            }
        }
    }
    live_buf.clear();
    let mut any_visible_source = false;
    for (i, (w, t)) in wants.iter().zip(takes.iter()).enumerate() {
        let has_dmabuf = w.dmabuf.as_ref().is_some_and(|d| d.surface().is_some());
        let is_live = (w.frames.is_some() && t.is_some()) || (has_dmabuf && dmabuf_seqs[i] > 0);
        live_buf.push(is_live);
        if (w.frames.is_some() || has_dmabuf) && w.dest.width > 0 && w.dest.height > 0 {
            any_visible_source = true;
        }
    }
    (fresh, any_visible_source)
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
    let poll_dur = rem.saturating_sub(Duration::from_millis(1)).min(PACE_MAX_POLL);
    PaceAction::PollMs(poll_dur.as_millis().clamp(1, i32::MAX as u128) as i32)
}

pub(super) fn pace_action(
    is_mailbox: bool,
    cur_sync: u8,
    refresh_hz: u32,
    last_present: Option<Instant>,
) -> PaceAction {
    pace_action_at(is_mailbox, cur_sync, refresh_hz, last_present, Instant::now())
}

/// Finishes the final sub-2 ms pacing window accurately: sleeps until `PACE_SPIN_TAIL`
/// before `deadline`, then briefly spins so OS timer slack cannot overshoot the refresh.
pub(super) fn finish_pace_deadline(deadline: Instant, quit: &AtomicBool) {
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
        if now.saturating_duration_since(next) <= gap { next } else { now }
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
        if let (Some(frames), Some((slot, _))) = (&wants[i].frames, takes.get(i).copied().flatten()) {
            if logged_frame_gen.len() <= i {
                logged_frame_gen.resize(i + 1, None);
            }
            if logged_frame_gen[i] != Some(frames.generation) {
                logged_frame_gen[i] = Some(frames.generation);
                let nonblack = sample_frame_nonblack(frames.slot(slot));
                let mode_name = swap.map_or("NONE", |s| present_mode_name(s.present_mode));
                let (dst_w, dst_h) = panes_buf.get(i).map_or((0, 0), |p| (p.dest.width, p.dest.height));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_frame_nonblack_detects_content() {
        assert!(!sample_frame_nonblack(&[]));
        assert!(!sample_frame_nonblack(&[0u8; 64]));
        // Pure alpha with zero RGB is still black.
        let mut alpha_only = vec![0u8; 64];
        for px in alpha_only.chunks_exact_mut(4) {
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
        assert_eq!(next_present_timestamp(true, 2, 60, Some(base), slightly_late), base + gap);
        // After a long stall (> 2*gap), resync to `now`.
        let stalled = base + gap * 3;
        assert_eq!(next_present_timestamp(true, 2, 60, Some(base), stalled), stalled);
        // Non-mailbox always records `now`.
        assert_eq!(next_present_timestamp(false, 2, 60, Some(base), slightly_late), slightly_late);
    }

    #[test]
    fn pace_action_splits_coarse_poll_and_sub_2ms_deadline_tail() {
        let base = Instant::now();
        let gap = vsync_divisor_interval_for(2, 60, true).unwrap();
        let deadline = base + gap;

        // Well before deadline: poll event fds up to 4 ms.
        assert_eq!(pace_action_at(true, 2, 60, Some(base), base + Duration::from_millis(4)), PaceAction::PollMs(4));
        // Just over the 2 ms window (e.g. 2.5 ms left): poll 1 ms so we land inside the tail.
        assert_eq!(
            pace_action_at(true, 2, 60, Some(base), deadline - Duration::from_micros(2500)),
            PaceAction::PollMs(1)
        );
        // Inside the final 2 ms window: finish directly on exact deadline.
        assert_eq!(
            pace_action_at(true, 2, 60, Some(base), deadline - Duration::from_micros(1500)),
            PaceAction::FinishAt(deadline)
        );
        // At or past deadline: present immediately.
        assert_eq!(pace_action_at(true, 2, 60, Some(base), deadline), PaceAction::PresentNow);
        assert_eq!(pace_action_at(true, 2, 60, Some(base), deadline + Duration::from_millis(1)), PaceAction::PresentNow);
        // Full-rate and unsynced modes never software-pace.
        assert_eq!(pace_action_at(true, 1, 60, Some(base), base), PaceAction::PresentNow);
        assert_eq!(pace_action_at(true, 0, 60, Some(base), base), PaceAction::PresentNow);
    }
}
