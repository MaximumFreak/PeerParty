//! Window-fit decision logic (`frame_fit` and `swapchain_fit`) keeping the game's
//! client area 1:1 with the frames it draws when they differ from the pane's size.

use std::sync::atomic::Ordering;
use std::time::Instant;

use crate::log;

use super::fit_model::{
    OSCILLATION_FLIPS, OSCILLATION_WINDOW, RESIZE_SETTLE, RESIZE_SETTLE_FRAMES, STRETCH_SETTLE,
};
pub(crate) use super::fit_model::{Stretch, SwapchainAction, stretch_decision};
use super::state::{
    STATE, cancel_pending_resize, exclusive_size, pack, set_stretched, stretched_size,
};

/// How often a present compares the window's size with the frames'.
const LOOK_EVERY_MS: u64 = 250;

/// Fast-path check for present hooks: true while a `swapchain_fit` non-pane request is
/// awaiting presentation confirmation.
pub(in crate::video) fn has_pending_resize() -> bool {
    STATE.atomics.has_pending_resize.load(Ordering::Acquire)
}

/// Notes that the split-screen pane was resized (e.g. Layout Studio or zoom), cancelling
/// any pending `swapchain_fit` resize and starting the pane-resize grace window.
pub(in crate::video) fn note_pane_resized() {
    let cancelled = {
        let mut fit = crate::sys::lock(&STATE.swapchain_fit);
        let c = fit.note_pane_resized(Instant::now());
        STATE
            .atomics
            .has_pending_resize
            .store(fit.has_pending(), Ordering::Release);
        c
    };
    if let Some((w, h)) = cancelled {
        crate::log_throttled!(4, |_| {
            log!(
                "video: cancelled pending {w}x{h} swapchain_fit resize because the pane was resized"
            );
        });
    }
}

/// The client size of window `hwnd`.
fn client_size(hwnd: usize) -> Option<(u32, u32)> {
    use windows_sys::Win32::Foundation::RECT;
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `hwnd` is a window handle and `&mut rc` is a valid `RECT` out-parameter.
    if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd as _, &mut rc) }
        == 0
    {
        return None;
    }
    Some((
        rc.right.saturating_sub(rc.left).max(0) as u32,
        rc.bottom.saturating_sub(rc.top).max(0) as u32,
    ))
}

fn apply_swapchain_action(
    action: SwapchainAction,
    chain: usize,
    hwnd: usize,
    client: (u32, u32),
    pane: (u32, u32),
    api: &str,
) {
    match action {
        SwapchainAction::Ignore => {}
        SwapchainAction::Apply(None) => {
            *crate::sys::lock(&STATE.mismatch) = None;
            set_stretched(0, None, client);
        }
        SwapchainAction::Apply(Some((rw, rh))) => {
            *crate::sys::lock(&STATE.mismatch) = None;
            log!(
                "video: the game's {api} buffers stayed {rw}x{rh} for its {}x{} window (its own resolution, not its pane's {}x{}): matching window client size to {rw}x{rh}",
                client.0,
                client.1,
                pane.0,
                pane.1
            );
            set_stretched(chain, Some((rw, rh)), client);
        }
        SwapchainAction::BackOff => {
            *crate::sys::lock(&STATE.mismatch) = None;
            log!(
                "video: the game's {api} buffer size keeps flipping on window 0x{hwnd:x} ({OSCILLATION_FLIPS} changes in {}s): restoring window client size to pane {}x{} and backing off swapchain_fit",
                OSCILLATION_WINDOW.as_secs(),
                pane.0,
                pane.1
            );
            STATE.atomics.stretched_owner.store(0, Ordering::Relaxed);
            let cleared = STATE.atomics.stretched_size.swap(0, Ordering::Relaxed) != 0;
            if (cleared || client != pane) && exclusive_size().is_none() {
                crate::window::sync_window_size();
            }
        }
    }
}

/// Advances or cancels any pending `swapchain_fit` resize when `chain` presents `w`×`h`
/// frames to `hwnd`. Called on the present path only when `has_pending_resize()` is true.
pub(in crate::video) fn note_swapchain_present(chain: usize, w: u32, h: u32, hwnd: usize) {
    if hwnd == 0 || !crate::window::in_pane() {
        return;
    }
    if exclusive_size().is_some() {
        cancel_pending_resize(0);
        return;
    }
    if hwnd != crate::window::game_window() {
        return;
    }
    let Some(pane) = crate::window::virtual_size() else {
        return;
    };
    let Some(client) = client_size(hwnd) else {
        return;
    };
    let (confirmed, cancelled) = {
        let mut fit = crate::sys::lock(&STATE.swapchain_fit);
        let prev = fit.pending.map(|p| p.size);
        let res = fit.on_present(
            hwnd,
            chain,
            ((w, h), client, pane, stretched_size()),
            Instant::now(),
        );
        STATE
            .atomics
            .has_pending_resize
            .store(fit.has_pending(), Ordering::Release);
        let cancelled = if res.is_none() && !fit.has_pending() {
            prev
        } else {
            None
        };
        (res, cancelled)
    };
    if let Some((pw, ph)) = cancelled {
        crate::log_throttled!(4, |_| {
            log!(
                "video: pending {pw}x{ph} swapchain_fit resize cancelled before settling (presented {w}x{h}; window stays {}x{})",
                client.0,
                client.1
            );
        });
    }
    if let Some((api, action)) = confirmed {
        apply_swapchain_action(action, chain, hwnd, client, pane, api);
    }
}

/// At a present of `w`×`h` frames to window `hwnd` (any graphics API, video/mod.rs
/// `report_viewport`): a split-screen game drawing a borderless or fullscreen window at
/// another resolution than its window has (stretched by DXGI or the driver) puts its
/// menus where its frames have them, while the mouse comes in the window's pixels; once
/// that has lasted `STRETCH_SETTLE` the window takes the frames' size, as for exclusive
/// fullscreen (`note_backbuffer_size`), and goes back to the pane's when the frames do.
pub(crate) fn note_presented(w: u32, h: u32, hwnd: usize) {
    if hwnd == 0 || !crate::window::in_pane() || exclusive_size().is_some() {
        return;
    }
    let now = STATE.epoch_ms();
    let last = STATE.atomics.last_look_ms.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < LOOK_EVERY_MS {
        return;
    }
    STATE.atomics.last_look_ms.store(now, Ordering::Relaxed);
    if hwnd != crate::window::game_window() {
        return;
    }
    let Some(pane) = crate::window::virtual_size() else {
        return;
    };
    let Some(client) = client_size(hwnd) else {
        return;
    };
    match stretch_decision((w, h), client, pane, stretched_size()) {
        Stretch::Fits => *crate::sys::lock(&STATE.mismatch) = None,
        Stretch::Release => {
            *crate::sys::lock(&STATE.mismatch) = None;
            set_stretched(0, None, client);
        }
        // With `frame_fit` off a window held by `swapchain_fit` still goes back to the
        // pane when the frames do, but a mismatch isn't acted on.
        Stretch::Mismatch if !crate::config::screen_on("frame_fit") => {}
        Stretch::Mismatch => {
            let key = pack(w, h);
            let settled = {
                let mut m = crate::sys::lock(&STATE.mismatch);
                match *m {
                    Some((k, since)) if k == key => {
                        let done = since.elapsed() >= STRETCH_SETTLE;
                        if done {
                            *m = None;
                        }
                        done
                    }
                    _ => {
                        *m = Some((key, Instant::now()));
                        false
                    }
                }
            };
            if settled {
                set_stretched(0, Some((w, h)), client);
            }
        }
    }
}

/// The game creates or resizes a swap chain or device (`chain`) for window `hwnd` with
/// explicit buffers of `w`×`h` (not 0, its window's): when that's neither the window's nor
/// the pane's, `swapchain_fit` waits for presented frames to confirm it lasted
/// `RESIZE_SETTLE` across at least `RESIZE_SETTLE_FRAMES` presents before sizing the
/// window to it (or defers to `frame_fit` while within the pane-resize grace window).
/// Asking for the pane's size again restores the window to the pane immediately.
/// A swap chain the game asked to be fullscreen is `exclusive_fit`'s.
pub(crate) fn note_requested(chain: usize, w: u32, h: u32, hwnd: usize, api: &'static str) {
    if w < 320 || h < 200 || hwnd == 0 || !crate::window::in_pane() || exclusive_size().is_some() {
        return;
    }
    if !crate::config::screen_on("swapchain_fit") || hwnd != crate::window::game_window() {
        return;
    }
    if api != "Direct3D 9" && STATE.is_wanted(chain) {
        return;
    }
    let Some(pane) = crate::window::virtual_size() else {
        return;
    };
    let Some(client) = client_size(hwnd) else {
        return;
    };
    let now = Instant::now();
    let (action, armed, cancelled, deferred_grace) = {
        let mut fit = crate::sys::lock(&STATE.swapchain_fit);
        let prev = fit.pending.map(|p| (p.chain, p.size));
        let in_grace = fit.in_pane_resize_grace(now);
        let held = stretched_size();
        let action = fit.request(hwnd, chain, ((w, h), client, pane, held), api, now);
        let next = fit.pending.map(|p| (p.chain, p.size));
        STATE
            .atomics
            .has_pending_resize
            .store(fit.has_pending(), Ordering::Release);
        let armed = next.is_some() && next != prev;
        let cancelled = if next.is_none() {
            prev.map(|(_, s)| s)
        } else {
            None
        };
        let deferred_grace = in_grace
            && next.is_none()
            && (w, h) != pane
            && (w, h) != client
            && held != Some((w, h))
            && !fit.is_suppressed();
        (action, armed, cancelled, deferred_grace)
    };
    if armed {
        crate::log_throttled!(4, |_| {
            log!(
                "video: the game asked for {w}x{h} {api} buffers on its {}x{} window (pane {}x{}): waiting {}ms/{RESIZE_SETTLE_FRAMES} frames before resizing the window",
                client.0,
                client.1,
                pane.0,
                pane.1,
                RESIZE_SETTLE.as_millis()
            );
        });
    } else if deferred_grace {
        crate::log_throttled!(4, |_| {
            log!(
                "video: deferring {w}x{h} {api} swapchain_fit request during pane-resize grace window (pane {}x{}, window {}x{})",
                pane.0,
                pane.1,
                client.0,
                client.1
            );
        });
    } else if let Some((pw, ph)) = cancelled
        && matches!(action, SwapchainAction::Ignore)
    {
        crate::log_throttled!(4, |_| {
            log!(
                "video: pending {pw}x{ph} swapchain_fit resize cancelled by {w}x{h} {api} request (window stays {}x{})",
                client.0,
                client.1
            );
        });
    }
    apply_swapchain_action(action, chain, hwnd, client, pane, api);
}
