//! Window-fit decision logic (`frame_fit` and `swapchain_fit`) keeping the game's
//! client area 1:1 with the frames it draws when they differ from the pane's size.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::log;

use super::state::{STATE, exclusive_size, pack, set_stretched, stretched_size};

/// How long frames must stay another size than their window before the window takes it:
/// longer than a game takes to follow its window being resized (Layout Studio, start-up).
pub(super) const STRETCH_SETTLE: Duration = Duration::from_millis(2500);
/// How often a present compares the window's size with the frames'.
const LOOK_EVERY_MS: u64 = 250;
/// How many `swapchain_fit` size flips within `OSCILLATION_WINDOW` indicate a
/// `SetWindowPos` <-> `ResizeBuffers` feedback loop rather than a settings change.
const OSCILLATION_FLIPS: u32 = 4;
/// Fixed time window over which `swapchain_fit` size flips are counted.
const OSCILLATION_WINDOW: Duration = Duration::from_secs(2);
/// How long a windowed swap-chain/device size request must persist across presented frames
/// before `swapchain_fit` resizes the window (avoids locking in transient resizes).
pub(super) const RESIZE_SETTLE: Duration = Duration::from_millis(300);
/// Minimum presented frames at the requested non-pane size before `swapchain_fit` confirms
/// (prevents a single slow/hitching transient frame from settling prematurely).
const RESIZE_SETTLE_FRAMES: u32 = 3;

/// What a present says about the game's window and its frames (`stretch_decision`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stretch {
    /// The frames are the window's size (or the pane's, the window at it): nothing to do.
    Fits,
    /// The frames are another size than the window and the pane: the window takes it once
    /// that has lasted `STRETCH_SETTLE`.
    Mismatch,
    /// The frames are the pane's again while the window is held at another size: back to
    /// the pane.
    Release,
}

/// Pure helper: a windowed swap chain's `frames` presented to the game's window of client
/// size `client` in a pane of size `pane`, with the window held at `held` (None: the
/// pane). Frames too small to be the game's (a throwaway, a splash) say nothing.
pub(crate) fn stretch_decision(
    frames: (u32, u32),
    client: (u32, u32),
    pane: (u32, u32),
    held: Option<(u32, u32)>,
) -> Stretch {
    if frames.0 < 320 || frames.1 < 200 || client.0 == 0 || client.1 == 0 {
        return Stretch::Fits;
    }
    if frames == pane {
        return if held.is_some() {
            Stretch::Release
        } else {
            Stretch::Fits
        };
    }
    if held == Some(frames) || frames == client {
        return Stretch::Fits;
    }
    Stretch::Mismatch
}

/// What `note_requested` should do with a swap-chain or device size request (`SwapchainFit::step`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SwapchainAction {
    /// Nothing to change (already at that size, or `swapchain_fit` backed off on this window).
    Ignore,
    /// Match the window client size to `size` (`None`: restore to the pane).
    Apply(Option<(u32, u32)>),
    /// Rapid flip-flopping detected: restore the window to the pane and suppress
    /// `swapchain_fit` for this window (`frame_fit` still handles persistent mismatches).
    BackOff,
}

/// A windowed non-pane swap-chain/device size request waiting for presented frames to
/// confirm that the game actually stayed at the new size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingResize {
    chain: usize,
    size: (u32, u32),
    since: Instant,
    presents: u32,
    api: &'static str,
}

#[derive(Clone, Copy, Debug)]
enum FitGuard {
    Active {
        window_start: Option<Instant>,
        flips: u32,
    },
    Suppressed,
}

/// Tracks recent `swapchain_fit` size transitions, any pending size awaiting presentation
/// confirmation, and the pane-resize grace window for one game window.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SwapchainFit {
    hwnd: usize,
    guard: FitGuard,
    pending: Option<PendingResize>,
    last_pane_resize: Option<Instant>,
}

impl SwapchainFit {
    pub(crate) const fn new() -> Self {
        Self {
            hwnd: 0,
            guard: FitGuard::Active {
                window_start: None,
                flips: 0,
            },
            pending: None,
            last_pane_resize: None,
        }
    }

    fn is_suppressed(&self) -> bool {
        matches!(self.guard, FitGuard::Suppressed)
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn in_pane_resize_grace(&self, now: Instant) -> bool {
        matches!(self.last_pane_resize, Some(t) if now.saturating_duration_since(t) < STRETCH_SETTLE)
    }

    /// Records a live pane resize (e.g. Layout Studio or zoom) and cancels any pending
    /// `swapchain_fit` resize so slow-debouncing engines are never snapped back to an old
    /// or intermediate drag size. Returns the cancelled pending size, if any.
    pub(crate) fn note_pane_resized(&mut self, now: Instant) -> Option<(u32, u32)> {
        self.last_pane_resize = Some(now);
        self.pending.take().map(|p| p.size)
    }

    /// Cancels any pending resize for `chain` (or unconditionally when `chain == 0`).
    /// Returns the cancelled pending size, if any.
    pub(crate) fn cancel_pending(&mut self, chain: usize) -> Option<(u32, u32)> {
        let matches = self
            .pending
            .is_some_and(|p| chain == 0 || p.chain == 0 || p.chain == chain);
        if matches {
            self.pending.take().map(|p| p.size)
        } else {
            None
        }
    }

    /// Pure helper: decides how `swapchain_fit` should react to a confirmed or pane-sized
    /// `frames` transition on window `hwnd` (client size `client`, pane size `pane`,
    /// currently held at `held`).
    pub(crate) fn step(
        &mut self,
        hwnd: usize,
        frames: (u32, u32),
        client: (u32, u32),
        pane: (u32, u32),
        held: Option<(u32, u32)>,
        now: Instant,
    ) -> SwapchainAction {
        if self.hwnd != hwnd {
            let last_pane_resize = self.last_pane_resize;
            *self = Self {
                hwnd,
                last_pane_resize,
                ..Self::new()
            };
        }
        if self.is_suppressed() {
            return SwapchainAction::Ignore;
        }
        let target = if frames == pane {
            if held.is_none() {
                return SwapchainAction::Ignore;
            }
            None
        } else {
            if frames == client || held == Some(frames) {
                return SwapchainAction::Ignore;
            }
            Some(frames)
        };
        if let FitGuard::Active {
            window_start,
            flips,
        } = &mut self.guard
        {
            let within_window = matches!(
                *window_start,
                Some(start) if now.saturating_duration_since(start) < OSCILLATION_WINDOW
            );
            if within_window {
                *flips += 1;
            } else {
                *window_start = Some(now);
                *flips = 1;
            }
            if *flips >= OSCILLATION_FLIPS {
                self.guard = FitGuard::Suppressed;
                return SwapchainAction::BackOff;
            }
        }
        SwapchainAction::Apply(target)
    }

    /// Pure helper: handles a windowed swap-chain/device size request on `chain`.
    /// Returns to `pane` size act immediately; any non-pane size arms a pending
    /// confirmation settled by `on_present` (unless within the pane-resize grace window,
    /// where `frame_fit` handles any genuinely persistent mismatch after `STRETCH_SETTLE`).
    #[expect(
        clippy::too_many_arguments,
        reason = "pure resize state-machine helper takes full frame/client/pane geometry snapshot"
    )]
    pub(crate) fn request(
        &mut self,
        hwnd: usize,
        chain: usize,
        frames: (u32, u32),
        client: (u32, u32),
        pane: (u32, u32),
        held: Option<(u32, u32)>,
        api: &'static str,
        now: Instant,
    ) -> SwapchainAction {
        if self.hwnd != hwnd {
            let last_pane_resize = self.last_pane_resize;
            *self = Self {
                hwnd,
                last_pane_resize,
                ..Self::new()
            };
        }
        if self.is_suppressed() {
            self.pending = None;
            return SwapchainAction::Ignore;
        }
        if frames == pane {
            self.pending = None;
            return self.step(hwnd, frames, client, pane, held, now);
        }
        if frames == client || held == Some(frames) {
            self.pending = None;
            return SwapchainAction::Ignore;
        }
        if self.in_pane_resize_grace(now) {
            self.pending = None;
            return SwapchainAction::Ignore;
        }
        match &mut self.pending {
            Some(p) if p.chain == chain && p.size == frames => {
                p.api = api;
            }
            _ => {
                self.pending = Some(PendingResize {
                    chain,
                    size: frames,
                    since: now,
                    presents: 0,
                    api,
                });
            }
        }
        SwapchainAction::Ignore
    }

    /// Pure helper: advances or cancels any pending resize on a presented frame from
    /// `chain`. Confirms once the requested size has persisted for `RESIZE_SETTLE` and
    /// been presented at least `RESIZE_SETTLE_FRAMES` times on that chain, then feeds the
    /// transition through `step` so oscillation backoff still applies.
    #[expect(
        clippy::too_many_arguments,
        reason = "pure resize confirmation helper takes full frame/client/pane geometry snapshot"
    )]
    pub(crate) fn on_present(
        &mut self,
        hwnd: usize,
        chain: usize,
        frames: (u32, u32),
        client: (u32, u32),
        pane: (u32, u32),
        held: Option<(u32, u32)>,
        now: Instant,
    ) -> Option<(&'static str, SwapchainAction)> {
        if self.hwnd != hwnd || self.is_suppressed() || self.in_pane_resize_grace(now) {
            self.pending = None;
            return None;
        }
        if frames.0 < 320 || frames.1 < 200 || client.0 == 0 || client.1 == 0 {
            return None;
        }
        let mut pending = self.pending?;
        if frames != pending.size || frames == pane || frames == client || held == Some(frames) {
            self.pending = None;
            return None;
        }
        // On multi-swapchain windows, only the requesting chain counts toward settling
        // (while a different size presented on any chain on this HWND still cancels above).
        if pending.chain != 0 && chain != 0 && pending.chain != chain {
            return None;
        }
        pending.presents = pending.presents.saturating_add(1);
        if pending.presents >= RESIZE_SETTLE_FRAMES
            && now.saturating_duration_since(pending.since) >= RESIZE_SETTLE
        {
            self.pending = None;
            let action = self.step(hwnd, pending.size, client, pane, held, now);
            return Some((pending.api, action));
        }
        self.pending = Some(pending);
        None
    }

    /// Clears state when the tracked window is destroyed (so a recycled HWND starts clean
    /// while closing an unrelated secondary window does not lift suppression).
    pub(crate) fn forget_window(&mut self, hwnd: usize) {
        if hwnd != 0 && self.hwnd == hwnd {
            *self = Self::new();
        }
    }
}

/// Fast-path check for present hooks: true while a `swapchain_fit` non-pane request is
/// awaiting presentation confirmation.
pub(in crate::video) fn has_pending_resize() -> bool {
    STATE.atomics.has_pending_resize.load(Ordering::Acquire)
}

/// Cancels any pending `swapchain_fit` resize on `chain` (or any chain when `chain == 0`).
pub(in crate::video) fn cancel_pending_resize(chain: usize) {
    if !STATE.atomics.has_pending_resize.load(Ordering::Acquire) {
        return;
    }
    let cancelled = {
        let mut fit = crate::sys::lock(&STATE.swapchain_fit);
        let c = fit.cancel_pending(chain);
        STATE
            .atomics
            .has_pending_resize
            .store(fit.has_pending(), Ordering::Release);
        c
    };
    if let Some((w, h)) = cancelled {
        crate::log_throttled!(4, |_| {
            log!(
                "video: cancelled pending {w}x{h} swapchain_fit resize (buffers matched window or swap chain released)"
            );
        });
    }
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
        (rc.right - rc.left).max(0) as u32,
        (rc.bottom - rc.top).max(0) as u32,
    ))
}

fn apply_swapchain_action(
    action: SwapchainAction,
    hwnd: usize,
    client: (u32, u32),
    pane: (u32, u32),
    api: &str,
) {
    match action {
        SwapchainAction::Ignore => {}
        SwapchainAction::Apply(None) => {
            *crate::sys::lock(&STATE.mismatch) = None;
            set_stretched(None, client);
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
            set_stretched(Some((rw, rh)), client);
        }
        SwapchainAction::BackOff => {
            *crate::sys::lock(&STATE.mismatch) = None;
            log!(
                "video: the game's {api} buffer size keeps flipping on window 0x{hwnd:x} ({OSCILLATION_FLIPS} changes in {}s): restoring window client size to pane {}x{} and backing off swapchain_fit",
                OSCILLATION_WINDOW.as_secs(),
                pane.0,
                pane.1
            );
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
            (w, h),
            client,
            pane,
            stretched_size(),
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
        apply_swapchain_action(action, hwnd, client, pane, api);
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
            set_stretched(None, client);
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
                set_stretched(Some((w, h)), client);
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
        let action = fit.request(hwnd, chain, (w, h), client, pane, held, api, now);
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
    apply_swapchain_action(action, hwnd, client, pane, api);
}
