//! Pure window-fit state machine (`SwapchainFit`) shared by `state` and `fit`.

use std::time::{Duration, Instant};

/// How long frames must stay another size than their window before the window takes it:
/// longer than a game takes to follow its window being resized (Layout Studio, start-up).
pub(super) const STRETCH_SETTLE: Duration = Duration::from_millis(2500);
/// How many `swapchain_fit` size flips within `OSCILLATION_WINDOW` indicate a
/// `SetWindowPos` <-> `ResizeBuffers` feedback loop rather than a settings change.
pub(super) const OSCILLATION_FLIPS: u32 = 4;
/// Fixed time window over which `swapchain_fit` size flips are counted.
pub(super) const OSCILLATION_WINDOW: Duration = Duration::from_secs(2);
/// How long a windowed swap-chain/device size request must persist across presented frames
/// before `swapchain_fit` resizes the window (avoids locking in transient resizes).
pub(super) const RESIZE_SETTLE: Duration = Duration::from_millis(300);
/// Minimum presented frames at the requested non-pane size before `swapchain_fit` confirms
/// (prevents a single slow/hitching transient frame from settling prematurely).
pub(super) const RESIZE_SETTLE_FRAMES: u32 = 3;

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

type FitSizes = ((u32, u32), (u32, u32), (u32, u32), Option<(u32, u32)>);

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
pub(super) struct PendingResize {
    pub(super) chain: usize,
    pub(super) size: (u32, u32),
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
    pub(super) pending: Option<PendingResize>,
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

    pub(super) fn is_suppressed(&self) -> bool {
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
    pub(crate) fn request(
        &mut self,
        hwnd: usize,
        chain: usize,
        (frames, client, pane, held): FitSizes,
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
    pub(crate) fn on_present(
        &mut self,
        hwnd: usize,
        chain: usize,
        (frames, client, pane, held): FitSizes,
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
