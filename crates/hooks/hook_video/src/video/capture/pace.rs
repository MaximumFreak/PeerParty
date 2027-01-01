//! Frame pacing: compositor VBlank sync, explicit split-screen FPS caps, and hidden-pane
//! background throttling.
//!
//! Thin Windows waitable-timer / event wrapper around [`peerparty_vk_proto::pace`].

use std::sync::atomic::Ordering;

use peerparty_protocol::frame_ring::RingHeader;
pub(super) use peerparty_vk_proto::pace::pace_timeout_ms;
use peerparty_vk_proto::pace::{AtomicPaceState, PaceConfig};
use windows_sys::Win32::Foundation::HANDLE;

use super::link::FrameLink;
use super::state::{Link, STATE, enabled, mono_us};
use crate::log;

pub(super) static PACE: AtomicPaceState = AtomicPaceState::new();

fn wait_vblank(h: &RingHeader, state: &AtomicPaceState, pace: HANDLE) {
    let now = h.presents.load(Ordering::Acquire);
    let prev = state.last_paced_present.load(Ordering::Acquire);
    if now != prev {
        state.last_paced_present.store(now, Ordering::Release);
        if !pace.is_null() {
            // Drain any stale signal so the next fast frame waits cleanly for a fresh VBlank.
            // SAFETY: `pace` is a non-null event handle kept alive by the caller's `Arc<Link>`.
            unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(pace, 0) };
        }
        return;
    }
    let timeout_ms = pace_timeout_ms(h.sync_divisor());
    if !pace.is_null() {
        // SAFETY: `pace` is a non-null event handle kept alive by the caller's `Arc<Link>`.
        unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(pace, timeout_ms) };
    } else {
        // Wine/non-DMA-BUF fallback without a Windows pace event: spin-yield briefly before
        // falling back to 1 ms sleeps so a fast `h.presents` increment avoids a 15.6 ms timer
        // tick oversleep when no high-resolution waitable timer is available.
        let start = mono_us();
        let spin_until = start.saturating_add(250);
        let deadline = start.saturating_add(u64::from(timeout_ms) * 1_000);
        while h.presents.load(Ordering::Acquire) == prev && h.sync_active() {
            let now_us = mono_us();
            let rem = deadline.saturating_sub(now_us);
            if rem == 0 {
                break;
            }
            let slice_us = rem.min(1_000);
            if !wait_until(std::ptr::null_mut(), slice_us) {
                if now_us < spin_until {
                    std::hint::spin_loop();
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        }
    }
    state
        .last_paced_present
        .store(h.presents.load(Ordering::Acquire), Ordering::Release);
}

/// Paces this copy to the compositor's refresh boundary, an explicit FPS cap, or the
/// 20 FPS background throttle while hidden behind a zoomed pane, reusing a pre-fetched
/// [`FrameLink`] without locking `STATE.link`.
pub fn pace_with_link(frame_link: &FrameLink) {
    let Some(link) = frame_link.as_arc() else {
        return;
    };
    pace_inner(link);
}

/// Paces this copy to the compositor's refresh boundary, an explicit FPS cap, or the
/// 20 FPS background throttle while hidden behind a zoomed pane.
pub fn pace() {
    if !enabled() {
        return;
    }
    let link = {
        let guard = crate::sys::lock(&STATE.link);
        let Some(link) = guard.link.as_ref() else {
            return;
        };
        std::sync::Arc::clone(link)
    };
    pace_inner(&link);
}

fn pace_inner(link: &std::sync::Arc<Link>) {
    let Some(h) =
        // SAFETY: `link` is held as an `Arc<Link>` so `link.view` stays mapped for `BLOCK_SIZE` bytes.
        (unsafe { RingHeader::from_raw(link.view, peerparty_protocol::frame_ring::BLOCK_SIZE) })
    else {
        return;
    };
    if h.dmabuf_active() || !((!link.pace.is_null() && h.sync_active()) || h.pace_active()) {
        return;
    }
    // When zero-copy Linux DMA-BUF capture is active, `libpeerparty_vk_layer.so` paces
    // `vkQueuePresentKHR` natively via cross-process Linux futex on `RingHeader`, so
    // `PaceConfig::WINDOWS` skips Wine-side pacing here to avoid double-pacing.
    // (`pace_active()` / `pacing_wanted()` still return true so `dxgi.rs` suppresses
    // DXVK double-VSync.)
    PACE.pace_with(
        h,
        PaceConfig::WINDOWS,
        mono_us,
        |hdr, state| wait_vblank(hdr, state, link.pace),
        |_hdr, slice_us, _hidden| {
            let wait_ms = ((slice_us + 500) / 1000).max(1) as u32;
            if !wait_until(link.pace, slice_us) {
                if !link.pace.is_null() {
                    // SAFETY: `link.pace` is a valid non-null event handle kept alive by `link`.
                    unsafe {
                        windows_sys::Win32::System::Threading::WaitForSingleObject(
                            link.pace, wait_ms,
                        )
                    };
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(u64::from(wait_ms)));
                }
            }
        },
    );
}

/// Thread-local high-resolution waitable timer handle closed automatically on thread exit.
struct ThreadTimer(std::cell::Cell<Option<usize>>);

impl ThreadTimer {
    const fn new() -> Self {
        Self(std::cell::Cell::new(None))
    }

    fn get_or_init(&self, init: impl FnOnce() -> HANDLE) -> HANDLE {
        match self.0.get() {
            Some(h) => h as HANDLE,
            None => {
                let h = init();
                self.0.set(Some(h as usize));
                h
            }
        }
    }
}

impl Drop for ThreadTimer {
    fn drop(&mut self) {
        if let Some(h) = self.0.get()
            && h != 0
        {
            // SAFETY: `h` is a valid thread-local timer handle owned by `ThreadTimer`.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(h as HANDLE) };
        }
    }
}

/// Converts a positive microsecond duration to a Windows negative relative 100 ns due time
/// without overflowing `i64`.
fn relative_due_100ns(us: u64) -> i64 {
    -(us.max(1).saturating_mul(10).min(i64::MAX as u64) as i64)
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
        static TIMER: ThreadTimer = const { ThreadTimer::new() };
    }
    // One per presenting thread, closed automatically when the thread exits.
    let timer = TIMER.with(|t| {
        t.get_or_init(|| {
            // SAFETY: Null parameters create an unnamed high-resolution waitable timer.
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
            h
        })
    });
    if timer.is_null() {
        return false;
    }
    let due = relative_due_100ns(us);
    // SAFETY: `timer` is valid and `due` is a valid stack local.
    if unsafe { SetWaitableTimer(timer, &due, 0, None, std::ptr::null(), 0) } == 0 {
        return false;
    }
    let handles = [timer, pace];
    let n = if pace.is_null() { 1 } else { 2 };
    // The timeout only guards against a timer that never fires.
    let limit = (us / 1000).saturating_add(50).min(u32::MAX as u64) as u32;
    // SAFETY: First `n` entries of `handles` are valid live kernel handles.
    unsafe { WaitForMultipleObjects(n, handles.as_ptr(), 0, limit) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_due_100ns_clamps_zero_and_overflow() {
        assert_eq!(relative_due_100ns(0), -10);
        assert_eq!(relative_due_100ns(1), -10);
        assert_eq!(relative_due_100ns(16_667), -166_670);
        assert_eq!(relative_due_100ns(u64::MAX), -i64::MAX);
    }

    #[test]
    fn thread_timer_closes_handle_on_drop() {
        use windows_sys::Win32::Foundation::GetHandleInformation;
        use windows_sys::Win32::System::Threading::CreateEventW;

        // SAFETY: Null parameters create an unnamed manual-reset event.
        let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!handle.is_null());
        {
            let timer = ThreadTimer::new();
            assert_eq!(timer.get_or_init(|| handle), handle);
            // Subsequent call reuses the cached handle without invoking the initializer.
            let mut called = false;
            assert_eq!(
                timer.get_or_init(|| {
                    called = true;
                    std::ptr::null_mut()
                }),
                handle
            );
            assert!(!called);
        }
        let mut flags = 0u32;
        assert_eq!(
            // SAFETY: Verifying that `ThreadTimer::drop` closed `handle`.
            unsafe { GetHandleInformation(handle, &mut flags) },
            0,
            "ThreadTimer::drop must close its kernel handle"
        );
    }
}
