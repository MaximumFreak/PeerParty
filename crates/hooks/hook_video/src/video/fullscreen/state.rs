//! Consolidated process-wide state for fullscreen tracking and window-fit sizing.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::Instant;

use peerparty_base::sync::traced::Mutex;

use crate::log;

use super::fit_model::SwapchainFit;

/// Lock-free hot-path flags, packed sizes, and throttled-look timestamp.
pub(super) struct FullscreenAtomics {
    /// Fast-path mirror of `!wanted.is_empty()`.
    pub(super) wanted_any: AtomicBool,
    /// Packed `(w | (h << 32))` backbuffer size of an exclusive-fullscreen swap chain when it
    /// differs from the pane's virtual size (0 when inactive or matching the pane).
    pub(super) exclusive_size: AtomicU64,
    /// Packed `(w | (h << 32))` size of the frames a swap chain that isn't (or isn't seen as)
    /// exclusive fullscreen presents to the game's window, when they've stayed a size other
    /// than the window's and the pane's: the window is held at it (0: none).
    pub(super) stretched_size: AtomicU64,
    /// Swap chain pointer that owns the current `stretched_size` / `mismatch` (0: present hook / none).
    pub(super) stretched_owner: AtomicUsize,
    /// Fast-path flag: true while `swapchain_fit` has a pending non-pane size awaiting
    /// presentation confirmation (avoids locking on the steady-state present hot path).
    pub(super) has_pending_resize: AtomicBool,
    /// When the window's size was last compared with the frames' (ms since `epoch`).
    pub(super) last_look_ms: AtomicU64,
    /// Logged once that the game asked for exclusive fullscreen.
    pub(super) told: AtomicBool,
    /// Logged once that DXGI's Alt+Enter switch to fullscreen was disabled.
    pub(super) told_alt: AtomicBool,
    /// Logged once that a composition swap chain was rejected in a pane.
    pub(super) told_composition: AtomicBool,
    /// A composition swap chain was refused, and the game has made no other kind since.
    pub(super) composition_refused: AtomicBool,
}

impl FullscreenAtomics {
    const fn new() -> Self {
        Self {
            wanted_any: AtomicBool::new(false),
            exclusive_size: AtomicU64::new(0),
            stretched_size: AtomicU64::new(0),
            stretched_owner: AtomicUsize::new(0),
            has_pending_resize: AtomicBool::new(false),
            last_look_ms: AtomicU64::new(0),
            told: AtomicBool::new(false),
            told_alt: AtomicBool::new(false),
            told_composition: AtomicBool::new(false),
            composition_refused: AtomicBool::new(false),
        }
    }
}

fn init_wanted() -> Mutex<HashSet<usize>> {
    Mutex::new("video.fullscreen.wanted", HashSet::new())
}

/// Process-wide fullscreen and window-fit state.
///
/// # Lock ordering
/// All mutexes in `FullscreenState` are leaf locks and are never nested with each other
/// or held across Win32/DXGI calls (`sync_window_size()`, `GetClientRect()`, detours):
/// 1. `wanted` (`"video.fullscreen.wanted"`) — swap chains / D3D9 devices the game asked
///    to be fullscreen (kept windowed); `atomics.wanted_any` is updated under this lock.
/// 2. `mismatch` (`"video.fullscreen.mismatch"`) — active `(packed_size, since)` frames/window
///    stretch mismatch timer for `frame_fit`.
/// 3. `swapchain_fit` (`"video.fullscreen.swapchain_fit"`) — recent `swapchain_fit` transitions,
///    pending resize confirmation, and pane-resize grace window; `atomics.has_pending_resize`
///    is updated under this lock.
pub(super) struct FullscreenState {
    pub(super) atomics: FullscreenAtomics,
    epoch: OnceLock<Instant>,
    pub(super) wanted: LazyLock<Mutex<HashSet<usize>>>,
    pub(super) mismatch: Mutex<Option<(u64, Instant)>>,
    pub(super) swapchain_fit: Mutex<SwapchainFit>,
}

impl FullscreenState {
    const fn new() -> Self {
        Self {
            atomics: FullscreenAtomics::new(),
            epoch: OnceLock::new(),
            wanted: LazyLock::new(init_wanted),
            mismatch: Mutex::new("video.fullscreen.mismatch", None),
            swapchain_fit: Mutex::new("video.fullscreen.swapchain_fit", SwapchainFit::new()),
        }
    }

    pub(super) fn epoch_ms(&self) -> u64 {
        // +1: 0 is "never looked".
        self.epoch.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
    }

    pub(super) fn is_wanted(&self, swap: usize) -> bool {
        crate::sys::lock(&self.wanted).contains(&swap)
    }

    /// Resets all mutable fullscreen and window-fit state for clean test isolation.
    #[cfg(test)]
    pub(crate) fn reset(&self) {
        crate::sys::lock(&self.wanted).clear();
        self.atomics.wanted_any.store(false, Ordering::Release);
        self.atomics.exclusive_size.store(0, Ordering::Relaxed);
        self.atomics.stretched_size.store(0, Ordering::Relaxed);
        self.atomics.stretched_owner.store(0, Ordering::Relaxed);
        *crate::sys::lock(&self.mismatch) = None;
        *crate::sys::lock(&self.swapchain_fit) = SwapchainFit::new();
        self.atomics
            .has_pending_resize
            .store(false, Ordering::Release);
        self.atomics.last_look_ms.store(0, Ordering::Relaxed);
        self.atomics.told.store(false, Ordering::Relaxed);
        self.atomics.told_alt.store(false, Ordering::Relaxed);
        self.atomics
            .told_composition
            .store(false, Ordering::Relaxed);
        self.atomics
            .composition_refused
            .store(false, Ordering::Relaxed);
    }
}

pub(super) static STATE: FullscreenState = FullscreenState::new();

pub(super) fn unpack(v: u64) -> Option<(u32, u32)> {
    (v != 0).then_some((v as u32, (v >> 32) as u32))
}

pub(super) fn pack(w: u32, h: u32) -> u64 {
    u64::from(w) | (u64::from(h) << 32)
}

/// Whether this copy is kept windowed: it's in a split-screen pane.
pub fn keep_windowed() -> bool {
    crate::window::in_pane() && crate::config::screen_on("windowed")
}

/// Whether a swap chain of the game's is one it asked to be fullscreen.
pub fn exclusive_wanted() -> bool {
    STATE.atomics.wanted_any.load(Ordering::Acquire)
}

/// Non-pane backbuffer size of an exclusive-fullscreen swap chain, if active.
pub(crate) fn exclusive_size() -> Option<(u32, u32)> {
    unpack(STATE.atomics.exclusive_size.load(Ordering::Relaxed))
}

/// Size of the stretched frames of a windowed swap chain the game's window is held at.
pub(crate) fn stretched_size() -> Option<(u32, u32)> {
    unpack(STATE.atomics.stretched_size.load(Ordering::Relaxed))
}

/// The client size the game's window is held at instead of the pane's, if any: an
/// exclusive-fullscreen swap chain's backbuffer, else a windowed one's stretched frames.
pub(crate) fn frame_window_size() -> Option<(u32, u32)> {
    exclusive_size().or_else(stretched_size)
}

/// Says once that the game asked for fullscreen.
pub fn told(how: &str) {
    if !STATE.atomics.told.swap(true, Ordering::Relaxed) {
        log!(
            "video: the game asks for exclusive fullscreen ({how}): it stays windowed in its pane"
        );
    }
}

/// Says once that DXGI's Alt+Enter switch to fullscreen was disabled for `hwnd`.
pub(super) fn told_alt_enter(hwnd: usize) {
    if !STATE.atomics.told_alt.swap(true, Ordering::Relaxed) {
        log!(
            "video: DXGI's Alt+Enter switch to fullscreen is off for the game's window (0x{hwnd:x}): it stays in its pane"
        );
    }
}

/// Says once that `CreateSwapChainForComposition` was rejected in a pane so the game
/// falls back to `CreateSwapChainForHwnd`.
pub(super) fn told_composition() {
    if !STATE.atomics.told_composition.swap(true, Ordering::Relaxed) {
        log!(
            "video: the game asks for a composition swap chain (CreateSwapChainForComposition): returning DXGI_ERROR_UNSUPPORTED in a pane so it falls back to CreateSwapChainForHwnd"
        );
    }
}

pub(super) fn set_stretched(owner: usize, size: Option<(u32, u32)>, client: (u32, u32)) {
    let packed = size.map_or(0, |(w, h)| pack(w, h));
    STATE
        .atomics
        .stretched_owner
        .store(if packed != 0 { owner } else { 0 }, Ordering::Relaxed);
    if STATE.atomics.stretched_size.swap(packed, Ordering::Relaxed) == packed {
        return;
    }
    match size {
        Some((w, h)) => log!(
            "video: the game draws {w}x{h} frames into its {}x{} window (stretched, not exclusive fullscreen): matching window client size to {w}x{h} so cursor coordinates stay 1:1 with them",
            client.0,
            client.1
        ),
        None => {
            if let Some((vw, vh)) = crate::window::virtual_size() {
                log!(
                    "video: the game's frames are the pane's {vw}x{vh} again (or its window went): restoring window client size to pane"
                );
            }
        }
    }
    if exclusive_size().is_none() {
        crate::window::sync_window_size();
    }
}

fn set_exclusive_size(size: Option<(u32, u32)>) {
    let packed = match size {
        Some((w, h)) if w >= 320 && h >= 200 => pack(w, h),
        _ => 0,
    };
    if packed != 0 && STATE.atomics.has_pending_resize.load(Ordering::Acquire) {
        cancel_pending_resize(0);
    }
    let prev = STATE.atomics.exclusive_size.swap(packed, Ordering::Relaxed);
    if prev != packed {
        match size {
            Some((w, h)) if packed != 0 => {
                if let Some((vw, vh)) = crate::window::virtual_size() {
                    log!(
                        "video: exclusive-fullscreen backbuffer is {w}x{h} (pane {vw}x{vh}): matching window client size to {w}x{h} so cursor coordinates stay 1:1"
                    );
                }
            }
            _ => {
                if let Some((vw, vh)) = crate::window::virtual_size() {
                    log!(
                        "video: swap chain matches pane {vw}x{vh} (or left exclusive fullscreen): restoring window client size to pane"
                    );
                }
            }
        }
        crate::window::sync_window_size();
    }
}

pub(super) fn wanted(swap: usize, on: bool) {
    let empty = {
        let mut w = crate::sys::lock(&STATE.wanted);
        if on {
            w.insert(swap);
        } else {
            w.remove(&swap);
        }
        let empty = w.is_empty();
        STATE.atomics.wanted_any.store(!empty, Ordering::Release);
        empty
    };
    if empty && STATE.atomics.exclusive_size.load(Ordering::Relaxed) != 0 {
        set_exclusive_size(None);
    }
}

/// Records `swap`'s backbuffer dimensions so an exclusive-fullscreen game running at a
/// lower/different resolution than its pane keeps its Win32 client area 1:1 with its
/// backbuffer (and restores full pane size when it switches to the pane's resolution).
pub(in crate::video) fn note_backbuffer_size(swap: usize, w: u32, h: u32) {
    if !keep_windowed() || w < 320 || h < 200 {
        return;
    }
    if !STATE.atomics.wanted_any.load(Ordering::Acquire) {
        if STATE.atomics.exclusive_size.load(Ordering::Relaxed) != 0 {
            set_exclusive_size(None);
        }
        return;
    }
    let is_exclusive = STATE.is_wanted(swap) && crate::config::screen_on("exclusive_fit");
    if !is_exclusive {
        return;
    }
    let pane = crate::window::virtual_size();
    if pane.is_some_and(|(vw, vh)| w == vw && h == vh) {
        set_exclusive_size(None);
    } else if pane.is_some() {
        set_exclusive_size(Some((w, h)));
    }
}

/// Clears `swapchain_fit` oscillation tracking when `hwnd` is destroyed (so a recycled
/// HWND starts clean without letting an unrelated secondary window lift suppression).
pub(in crate::video) fn forget_window(hwnd: usize) {
    let mut fit = crate::sys::lock(&STATE.swapchain_fit);
    fit.forget_window(hwnd);
    STATE
        .atomics
        .has_pending_resize
        .store(fit.has_pending(), Ordering::Release);
}

/// Drops any remembered fullscreen wish for `swap` (when its window is destroyed), and
/// the size a window was held at for stretched frames: a new window is put in the pane
/// and looked at afresh.
pub(in crate::video) fn forget_swap(swap: usize) {
    wanted(swap, false);
    cancel_pending_resize(swap);
    let owner = STATE.atomics.stretched_owner.load(Ordering::Relaxed);
    if owner != 0 && owner == swap {
        *crate::sys::lock(&STATE.mismatch) = None;
        if STATE.atomics.stretched_size.load(Ordering::Relaxed) != 0 {
            set_stretched(0, None, (0, 0));
        }
    }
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

/// Records whether a Direct3D 9 device asked for exclusive fullscreen (kept windowed in a pane).
pub(in crate::video) fn note_d3d9_fullscreen(device: usize, fullscreen: bool) {
    if device != 0 {
        wanted(device, fullscreen);
    }
}

/// Records a virtual swapchain's fullscreen wish without calling into `dxgi.dll`.
pub(in crate::video) fn note_virtual_fullscreen(swap: usize, on: bool) {
    if !keep_windowed() {
        return;
    }
    wanted(swap, on);
    if on {
        told("SetFullscreenState");
    }
}
