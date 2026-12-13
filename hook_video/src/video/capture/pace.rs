//! Frame pacing: compositor VBlank sync, explicit split-screen FPS caps, and hidden-pane
//! background throttling.

use std::sync::atomic::{AtomicU64, Ordering};

use peerparty_protocol::frame_ring::RingHeader;
use windows_sys::Win32::Foundation::HANDLE;

use super::{STATE, enabled, mono_us};
use crate::log;

/// Lock-free frame-pacing state updated on the presenting thread.
pub(super) struct PaceState {
    /// The compositor's `RingHeader::presents` counter as last seen by `pace()`.
    pub(super) last_paced_present: AtomicU64,
    /// Drift-free frame deadline (microseconds since process start) for FPS caps and
    /// hidden-pane throttling; `0` means uninitialized.
    pub(super) next_frame_us: AtomicU64,
    /// Last pacing interval (`0` when uninitialized): changing modes (visible <-> hidden or
    /// changing FPS cap) resets `next_frame_us` cleanly.
    pub(super) last_interval_us: AtomicU64,
}

impl PaceState {
    const fn new() -> Self {
        Self {
            last_paced_present: AtomicU64::new(0),
            next_frame_us: AtomicU64::new(0),
            last_interval_us: AtomicU64::new(0),
        }
    }

    pub(super) fn reset(&self) {
        self.last_paced_present.store(0, Ordering::Release);
        self.next_frame_us.store(0, Ordering::Release);
        self.last_interval_us.store(0, Ordering::Release);
    }

    fn clear_deadline(&self) {
        self.next_frame_us.store(0, Ordering::Release);
        self.last_interval_us.store(0, Ordering::Release);
    }
}

pub(super) static PACE: PaceState = PaceState::new();

/// Safety cap (ms) per compositor VBlank on waiting for the pace event so a stall or crash
/// can never deadlock a copy; scales with `RingHeader::sync_divisor` (`1` -> 35 ms, `2` ->
/// 70 ms, `3` -> 105 ms) so half- or third-rate VSync on 50-60 Hz displays never times out
/// early.
const PACE_TIMEOUT_MS: u32 = 35;

pub(super) fn pace_timeout_ms(divisor: u8) -> u32 {
    PACE_TIMEOUT_MS * u32::from(divisor.clamp(1, 4))
}

/// Background tick interval (50 ms = 20 FPS) for panes hidden while another pane is zoomed,
/// keeping LAN simulation and netcode alive while freeing GPU/CPU for the zoomed player.
const HIDDEN_INTERVAL_US: u64 = 50_000;
/// Snap window (1.5 ms) so a capped copy whose VBlank arrives just before its deadline
/// releases right on the VBlank without slipping an extra refresh.
const VBLANK_SNAP_US: u64 = 1_500;

fn wait_vblank(h: &RingHeader, pace: HANDLE) {
    let now = h.presents.load(Ordering::Acquire);
    let prev = PACE.last_paced_present.load(Ordering::Acquire);
    if now != prev {
        PACE.last_paced_present.store(now, Ordering::Release);
        if !pace.is_null() {
            // Drain any stale signal so the next fast frame waits cleanly for a fresh VBlank.
            unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(pace, 0) };
        }
        return;
    }
    let timeout_ms = pace_timeout_ms(h.sync_divisor());
    if !pace.is_null() {
        unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(pace, timeout_ms) };
    } else {
        // Wine/non-DMA-BUF fallback without a Windows pace event: wait in 1 ms high-res
        // slices until the compositor increments `h.presents` or sync ends.
        let deadline = mono_us().saturating_add(u64::from(timeout_ms) * 1_000);
        while h.presents.load(Ordering::Acquire) == prev && h.sync_active() {
            let rem = deadline.saturating_sub(mono_us());
            if rem == 0 {
                break;
            }
            let slice_us = rem.min(1_000);
            if !wait_until(std::ptr::null_mut(), slice_us) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
    PACE.last_paced_present
        .store(h.presents.load(Ordering::Acquire), Ordering::Release);
}

/// Paces this copy to the compositor's refresh boundary, an explicit FPS cap, or the
/// 20 FPS background throttle while hidden behind a zoomed pane.
pub fn pace() {
    if !enabled() {
        return;
    }
    let Some(link) = crate::sys::lock(&STATE.link).link.clone() else {
        return;
    };
    let Some(h) =
        (unsafe { RingHeader::from_raw(link.view, peerparty_protocol::frame_ring::BLOCK_SIZE) })
    else {
        return;
    };
    // When zero-copy Linux DMA-BUF capture is active, `libpeerparty_vk_layer.so` paces
    // `vkQueuePresentKHR` natively via cross-process Linux futex on `RingHeader`, so skip
    // Wine-side pacing here to avoid double-pacing. (`pace_active()` / `pacing_wanted()`
    // still return true so `dxgi.rs` suppresses DXVK double-VSync.)
    if h.dmabuf_active() {
        PACE.clear_deadline();
        return;
    }
    let sync = h.sync_active();
    let hidden = h.hidden();
    let cap_us = u64::from(h.pace_us());
    if !sync && !hidden && cap_us == 0 {
        PACE.clear_deadline();
        return;
    }
    // Plain compositor VBlank sync with no FPS cap and pane visible.
    if sync && !hidden && cap_us == 0 {
        PACE.clear_deadline();
        wait_vblank(h, link.pace);
        return;
    }
    let interval = if hidden { HIDDEN_INTERVAL_US } else { cap_us };
    let now = mono_us();
    let prev_interval = PACE.last_interval_us.swap(interval, Ordering::AcqRel);
    let prev = if prev_interval == interval {
        PACE.next_frame_us.load(Ordering::Acquire)
    } else {
        0
    };
    if prev == 0 {
        if sync && !hidden {
            wait_vblank(h, link.pace);
        }
        PACE.next_frame_us.store(mono_us(), Ordering::Release);
        return;
    }
    let target = prev.saturating_add(interval);
    if now < target {
        loop {
            let cur = mono_us();
            if cur >= target {
                break;
            }
            let rem = target - cur;
            if sync && !hidden && rem <= VBLANK_SNAP_US {
                break;
            }
            // Wait on `link.pace` (when available) so unzooming, turning off sync/cap, or
            // landing on a VBlank wakes this copy immediately rather than sleeping blindly.
            let max_slice = if hidden {
                50
            } else if sync {
                pace_timeout_ms(h.sync_divisor())
            } else {
                50
            };
            let wait_ms = ((rem + 500) / 1000).clamp(1, u64::from(max_slice)) as u32;
            if !wait_until(link.pace, rem.min(u64::from(max_slice) * 1000)) {
                if !link.pace.is_null() {
                    unsafe {
                        windows_sys::Win32::System::Threading::WaitForSingleObject(
                            link.pace, wait_ms,
                        )
                    };
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(u64::from(wait_ms)));
                }
            }
            // Bail out immediately if unzoomed or cap cleared while waiting.
            if hidden && !h.hidden() {
                PACE.next_frame_us.store(0, Ordering::Release);
                PACE.last_paced_present
                    .store(h.presents.load(Ordering::Acquire), Ordering::Release);
                return;
            }
            if !hidden && h.pace_us() == 0 {
                PACE.next_frame_us.store(0, Ordering::Release);
                PACE.last_paced_present
                    .store(h.presents.load(Ordering::Acquire), Ordering::Release);
                return;
            }
        }
    }
    let done = mono_us();
    // Keep drift-free cadence when hitting the target; re-anchor after a slow frame.
    let next_base = if done.saturating_sub(target) > interval {
        done
    } else {
        target
    };
    PACE.next_frame_us.store(next_base, Ordering::Release);
    PACE.last_paced_present
        .store(h.presents.load(Ordering::Acquire), Ordering::Release);
}

/// Waits `us` microseconds, or until `pace` (when there is one) is signalled, on a
/// high-resolution waitable timer: a plain timeout or sleep ends on the system timer's
/// tick (15.6 ms unless the game asked for finer), which an FPS cap can't keep to.
/// False when there's no such timer (before Windows 10 1803): the caller waits as before.
fn wait_until(pace: HANDLE, us: u64) -> bool {
    use windows_sys::Win32::System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
        TIMER_ALL_ACCESS, WaitForMultipleObjects,
    };
    thread_local! {
        static TIMER: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }
    // One a presenting thread, kept for its life.
    let timer = TIMER.with(|t| match t.get() {
        Some(h) => h,
        None => {
            let h = unsafe {
                CreateWaitableTimerExW(
                    std::ptr::null(),
                    std::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            };
            if h.is_null() {
                log!(
                    "video: no high-resolution timer here: frame caps wait on the system timer's tick"
                );
            }
            t.set(Some(h as usize));
            h as usize
        }
    }) as HANDLE;
    if timer.is_null() {
        return false;
    }
    // Relative, in 100 ns units.
    let due = -((us.max(1) * 10) as i64);
    if unsafe { SetWaitableTimer(timer, &due, 0, None, std::ptr::null(), 0) } == 0 {
        return false;
    }
    let handles = [timer, pace];
    let n = if pace.is_null() { 1 } else { 2 };
    // The timeout only guards against a timer that never fires.
    let limit = (us / 1000 + 50) as u32;
    unsafe { WaitForMultipleObjects(n, handles.as_ptr(), 0, limit) };
    true
}
