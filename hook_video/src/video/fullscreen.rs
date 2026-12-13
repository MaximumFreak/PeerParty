//! A copy in a split-screen pane stays windowed. A game set to exclusive fullscreen
//! takes the whole monitor (and may change its mode), which the other panes can't share,
//! and a fullscreen window isn't composed by the desktop any more, so the pane showing
//! it freezes on its last frame. In a pane:
//!
//! - DXGI (Direct3D 10, 11, 12): `SetFullscreenState(TRUE)` succeeds without going
//!   fullscreen, and `GetFullscreenState` then says fullscreen, so the game carries on as
//!   it would there (some games check every frame and try again while it says no).
//!   `ResizeTarget`, which sizes the window or the display mode, leaves both as they
//!   are: the pane sizes the window. A swap chain created fullscreen is created windowed.
//! - Direct3D 9: a device created or reset fullscreen is created or reset windowed.
//!
//! A copy that isn't in a pane gets the real calls.
//!
//! The game's window is kept the size of the frames it draws when they aren't the pane's
//! (and the compositor scales them into the pane), so `GetClientRect`, `WM_MOUSEMOVE`,
//! `GetCursorPos` and `ClipCursor` are in the frames' pixels, which is where a game puts
//! its menus: at once for a swap chain the game asked to be fullscreen (`exclusive_fit`),
//! after brief presentation confirmation (`RESIZE_SETTLE` and `RESIZE_SETTLE_FRAMES`
//! presents) for a windowed swap chain or Direct3D 9 device created or resized at a size
//! of its own, neither its window's nor the pane's (`swapchain_fit`, `note_requested`:
//! so transient blips and pane-resize races never lock the window to a wrong size), and
//! for any other (a borderless or fullscreen window drawn at
//! a lower resolution and stretched, in any graphics API) once its frames have stayed
//! another size than the window for `STRETCH_SETTLE` (`frame_fit`), so a game that
//! follows its window's size is never held to its old one. A game asking for the pane's
//! size again has its window back at the pane's at once.
//!
//! The size a game asks for is never changed under it: its depth buffers, viewports,
//! render targets and interface are made at the size it chose, and a swap chain of
//! another size would leave them a part of the frame (or, with a depth buffer of the
//! old size bound beside it, nothing drawn). Its frames are scaled into the pane instead,
//! and the size it starts at is made the pane's where it comes from: the display modes
//! it's offered and its saved settings (saves/screen_learn.rs).

use peerparty_core::sync::traced::Mutex;
use std::cell::Cell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use retour::GenericDetour;

use super::com::{self, Guid, IID_IDXGIFACTORY1, release, vcall};
use super::dxgi::SwapChainDesc;
use crate::log;

type SetFullscreen = unsafe extern "system" fn(usize, i32, usize) -> i32;
type GetFullscreen = unsafe extern "system" fn(usize, *mut i32, *mut usize) -> i32;
type ResizeTarget = unsafe extern "system" fn(usize, usize) -> i32;
type CreateSwapChain =
    unsafe extern "system" fn(usize, usize, *mut SwapChainDesc, *mut usize) -> i32;
type CreateForHwnd = unsafe extern "system" fn(
    usize,
    usize,
    usize,
    usize,
    *const FullscreenDesc,
    usize,
    *mut usize,
) -> i32;
type OutputGetDesc = unsafe extern "system" fn(usize, *mut OutputDesc) -> i32;
type GetDisplayModeList =
    unsafe extern "system" fn(usize, u32, u32, *mut u32, *mut ModeDesc) -> i32;
type GetDisplayModeList1 =
    unsafe extern "system" fn(usize, u32, u32, *mut u32, *mut ModeDesc1) -> i32;
type FindClosestMode =
    unsafe extern "system" fn(usize, *const ModeDesc, *mut ModeDesc, usize) -> i32;
type FindClosestMode1 =
    unsafe extern "system" fn(usize, *const ModeDesc1, *mut ModeDesc1, usize) -> i32;

static SET_FULLSCREEN: OnceLock<GenericDetour<SetFullscreen>> = OnceLock::new();
static GET_FULLSCREEN: OnceLock<GenericDetour<GetFullscreen>> = OnceLock::new();
static RESIZE_TARGET: OnceLock<GenericDetour<ResizeTarget>> = OnceLock::new();
static CREATE_SWAP_CHAIN: OnceLock<GenericDetour<CreateSwapChain>> = OnceLock::new();
static CREATE_FOR_HWND: OnceLock<GenericDetour<CreateForHwnd>> = OnceLock::new();
static OUTPUT_GET_DESC: OnceLock<GenericDetour<OutputGetDesc>> = OnceLock::new();
static OUTPUT_MODES: OnceLock<GenericDetour<GetDisplayModeList>> = OnceLock::new();
static OUTPUT_MODES1: OnceLock<GenericDetour<GetDisplayModeList1>> = OnceLock::new();
static OUTPUT_CLOSEST: OnceLock<GenericDetour<FindClosestMode>> = OnceLock::new();
static OUTPUT_CLOSEST1: OnceLock<GenericDetour<FindClosestMode1>> = OnceLock::new();

/// Swap chains the game asked to be fullscreen, kept windowed.
static WANTED: LazyLock<Mutex<HashSet<usize>>> =
    LazyLock::new(|| Mutex::new("video.fullscreen.wanted", Default::default()));
static WANTED_ANY: AtomicBool = AtomicBool::new(false);
/// Packed `(w | (h << 32))` backbuffer size of an exclusive-fullscreen swap chain when it
/// differs from the pane's virtual size (0 when inactive or matching the pane).
static EXCLUSIVE_SIZE: AtomicU64 = AtomicU64::new(0);
static TOLD: AtomicBool = AtomicBool::new(false);
/// Packed `(w | (h << 32))` size of the frames a swap chain that isn't (or isn't seen as)
/// exclusive fullscreen presents to the game's window, when they've stayed a size other
/// than the window's and the pane's: the window is held at it (0: none).
static STRETCHED_SIZE: AtomicU64 = AtomicU64::new(0);
/// A frames/window mismatch being watched: the frames' packed size, and since when.
static MISMATCH: Mutex<Option<(u64, Instant)>> = Mutex::new("video.fullscreen.mismatch", None);
/// Recent `swapchain_fit` transitions for the active game window (`SwapchainFit`).
static SWAPCHAIN_FIT: Mutex<SwapchainFit> =
    Mutex::new("video.fullscreen.swapchain_fit", SwapchainFit::new());
/// Fast-path flag: true while `SWAPCHAIN_FIT` has a pending non-pane size awaiting
/// presentation confirmation (avoids locking on the steady-state present hot path).
static HAS_PENDING_RESIZE: AtomicBool = AtomicBool::new(false);
/// When the window's size was last compared with the frames' (ms since `epoch()`).
static LAST_LOOK_MS: AtomicU64 = AtomicU64::new(0);
/// How long frames must stay another size than their window before the window takes it:
/// longer than a game takes to follow its window being resized (Layout Studio, start-up).
const STRETCH_SETTLE: Duration = Duration::from_millis(2500);
/// How often a present compares the window's size with the frames'.
const LOOK_EVERY_MS: u64 = 250;
/// How many `swapchain_fit` size flips within `OSCILLATION_WINDOW` indicate a
/// `SetWindowPos` <-> `ResizeBuffers` feedback loop rather than a settings change.
const OSCILLATION_FLIPS: u32 = 4;
/// Fixed time window over which `swapchain_fit` size flips are counted.
const OSCILLATION_WINDOW: Duration = Duration::from_secs(2);
/// How long a windowed swap-chain/device size request must persist across presented frames
/// before `swapchain_fit` resizes the window (avoids locking in transient resizes).
const RESIZE_SETTLE: Duration = Duration::from_millis(300);
/// Minimum presented frames at the requested non-pane size before `swapchain_fit` confirms
/// (prevents a single slow/hitching transient frame from settling prematurely).
const RESIZE_SETTLE_FRAMES: u32 = 3;

thread_local! {
    /// Prevents nested re-entry when DXGI's `IDXGIOutput1::*1` methods delegate into
    /// `IDXGIOutput::*` (or vice versa) inside `dxgi.dll`.
    static IN_OUTPUT_HOOK: Cell<bool> = const { Cell::new(false) };
}

const S_OK: i32 = 0;
const DXGI_ERROR_MORE_DATA: i32 = 0x887A_0003u32 as i32;
const IID_IDXGIFACTORY: Guid = Guid(
    0x7b7166ec,
    0x21c7,
    0x44ae,
    [0xb2, 0x1a, 0xc9, 0xae, 0x32, 0x1a, 0xe3, 0x69],
);
const IID_IDXGIFACTORY2: Guid = Guid(
    0x50c83a1c,
    0xe072,
    0x4c48,
    [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
);
const IID_IDXGIOUTPUT1: Guid = Guid(
    0x00cddea8,
    0x939b,
    0x4b83,
    [0xa3, 0x40, 0xa6, 0x85, 0x22, 0x66, 0x66, 0xcc],
);

/// `DXGI_OUTPUT_DESC`.
#[repr(C)]
struct OutputDesc {
    device_name: [u16; 32],
    desktop_left: i32,
    desktop_top: i32,
    desktop_right: i32,
    desktop_bottom: i32,
    attached: i32,
    rotation: u32,
    monitor: usize,
}

/// `DXGI_MODE_DESC`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeDesc {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
    pub format: u32,
    pub scanline: u32,
    pub scaling: u32,
}

/// `DXGI_MODE_DESC1`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeDesc1 {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
    pub format: u32,
    pub scanline: u32,
    pub scaling: u32,
    pub stereo: i32,
}

/// `DXGI_SWAP_CHAIN_FULLSCREEN_DESC`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FullscreenDesc {
    pub(super) refresh_num: u32,
    pub(super) refresh_den: u32,
    pub(super) scanline: u32,
    pub(super) scaling: u32,
    pub(super) windowed: i32,
}

/// Whether this copy is kept windowed: it's in a split-screen pane.
pub fn keep_windowed() -> bool {
    crate::window::in_pane() && crate::config::screen_on("windowed")
}

/// Whether a swap chain of the game's is one it asked to be fullscreen.
pub fn exclusive_wanted() -> bool {
    WANTED_ANY.load(Ordering::Acquire)
}

fn unpack(v: u64) -> Option<(u32, u32)> {
    (v != 0).then_some((v as u32, (v >> 32) as u32))
}

fn pack(w: u32, h: u32) -> u64 {
    u64::from(w) | (u64::from(h) << 32)
}

/// Non-pane backbuffer size of an exclusive-fullscreen swap chain, if active.
pub(crate) fn exclusive_size() -> Option<(u32, u32)> {
    unpack(EXCLUSIVE_SIZE.load(Ordering::Relaxed))
}

/// Size of the stretched frames of a windowed swap chain the game's window is held at.
pub(crate) fn stretched_size() -> Option<(u32, u32)> {
    unpack(STRETCHED_SIZE.load(Ordering::Relaxed))
}

/// The client size the game's window is held at instead of the pane's, if any: an
/// exclusive-fullscreen swap chain's backbuffer, else a windowed one's stretched frames.
pub(crate) fn frame_window_size() -> Option<(u32, u32)> {
    exclusive_size().or_else(stretched_size)
}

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
    #[allow(clippy::too_many_arguments)]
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
    #[allow(clippy::too_many_arguments)]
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
pub(super) fn has_pending_resize() -> bool {
    HAS_PENDING_RESIZE.load(Ordering::Acquire)
}

/// Cancels any pending `swapchain_fit` resize on `chain` (or any chain when `chain == 0`).
pub(super) fn cancel_pending_resize(chain: usize) {
    if !HAS_PENDING_RESIZE.load(Ordering::Acquire) {
        return;
    }
    let cancelled = {
        let mut fit = crate::sys::lock(&SWAPCHAIN_FIT);
        let c = fit.cancel_pending(chain);
        HAS_PENDING_RESIZE.store(fit.has_pending(), Ordering::Release);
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
pub(super) fn note_pane_resized() {
    let cancelled = {
        let mut fit = crate::sys::lock(&SWAPCHAIN_FIT);
        let c = fit.note_pane_resized(Instant::now());
        HAS_PENDING_RESIZE.store(fit.has_pending(), Ordering::Release);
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

fn set_stretched(size: Option<(u32, u32)>, client: (u32, u32)) {
    let packed = size.map_or(0, |(w, h)| pack(w, h));
    if STRETCHED_SIZE.swap(packed, Ordering::Relaxed) == packed {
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

fn epoch_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    // +1: 0 is "never looked".
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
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

/// Advances or cancels any pending `swapchain_fit` resize when `chain` presents `w`×`h`
/// frames to `hwnd`. Called on the present path only when `has_pending_resize()` is true.
pub(super) fn note_swapchain_present(chain: usize, w: u32, h: u32, hwnd: usize) {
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
        let mut fit = crate::sys::lock(&SWAPCHAIN_FIT);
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
        HAS_PENDING_RESIZE.store(fit.has_pending(), Ordering::Release);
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
    let now = epoch_ms();
    let last = LAST_LOOK_MS.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < LOOK_EVERY_MS {
        return;
    }
    LAST_LOOK_MS.store(now, Ordering::Relaxed);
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
        Stretch::Fits => *crate::sys::lock(&MISMATCH) = None,
        Stretch::Release => {
            *crate::sys::lock(&MISMATCH) = None;
            set_stretched(None, client);
        }
        // With `frame_fit` off a window held by `swapchain_fit` still goes back to the
        // pane when the frames do, but a mismatch isn't acted on.
        Stretch::Mismatch if !crate::config::screen_on("frame_fit") => {}
        Stretch::Mismatch => {
            let key = pack(w, h);
            let settled = {
                let mut m = crate::sys::lock(&MISMATCH);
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
            *crate::sys::lock(&MISMATCH) = None;
            set_stretched(None, client);
        }
        SwapchainAction::Apply(Some((rw, rh))) => {
            *crate::sys::lock(&MISMATCH) = None;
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
            *crate::sys::lock(&MISMATCH) = None;
            log!(
                "video: the game's {api} buffer size keeps flipping on window 0x{hwnd:x} ({OSCILLATION_FLIPS} changes in {}s): restoring window client size to pane {}x{} and backing off swapchain_fit",
                OSCILLATION_WINDOW.as_secs(),
                pane.0,
                pane.1
            );
            let cleared = STRETCHED_SIZE.swap(0, Ordering::Relaxed) != 0;
            if (cleared || client != pane) && exclusive_size().is_none() {
                crate::window::sync_window_size();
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
    if api != "Direct3D 9" && crate::sys::lock(&WANTED).contains(&chain) {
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
        let mut fit = crate::sys::lock(&SWAPCHAIN_FIT);
        let prev = fit.pending.map(|p| (p.chain, p.size));
        let in_grace = fit.in_pane_resize_grace(now);
        let held = stretched_size();
        let action = fit.request(hwnd, chain, (w, h), client, pane, held, api, now);
        let next = fit.pending.map(|p| (p.chain, p.size));
        HAS_PENDING_RESIZE.store(fit.has_pending(), Ordering::Release);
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

fn set_exclusive_size(size: Option<(u32, u32)>) {
    let packed = match size {
        Some((w, h)) if w >= 320 && h >= 200 => u64::from(w) | (u64::from(h) << 32),
        _ => 0,
    };
    if packed != 0 && HAS_PENDING_RESIZE.load(Ordering::Acquire) {
        cancel_pending_resize(0);
    }
    let prev = EXCLUSIVE_SIZE.swap(packed, Ordering::Relaxed);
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

/// Records `swap`'s backbuffer dimensions so an exclusive-fullscreen game running at a
/// lower/different resolution than its pane keeps its Win32 client area 1:1 with its
/// backbuffer (and restores full pane size when it switches to the pane's resolution).
pub(super) fn note_backbuffer_size(swap: usize, w: u32, h: u32) {
    if !keep_windowed() || w < 320 || h < 200 {
        return;
    }
    if !WANTED_ANY.load(Ordering::Acquire) {
        if EXCLUSIVE_SIZE.load(Ordering::Relaxed) != 0 {
            set_exclusive_size(None);
        }
        return;
    }
    let is_exclusive =
        crate::sys::lock(&WANTED).contains(&swap) && crate::config::screen_on("exclusive_fit");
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

/// Says once that the game asked for fullscreen.
pub fn told(how: &str) {
    if !TOLD.swap(true, Ordering::Relaxed) {
        log!(
            "video: the game asks for exclusive fullscreen ({how}): it stays windowed in its pane"
        );
    }
}

fn arm<T>(slot: &OnceLock<GenericDetour<T>>, addr: usize, detour: T, label: &str) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if addr == 0 {
        return 0;
    }
    let target: T = unsafe { T::from_ptr(addr as *const ()) };
    usize::from(
        crate::sys::detour::try_arm(slot, target, detour, "video", label, true)
            == crate::sys::detour::Armed::Hooked,
    )
}

/// Hooks `IDXGIOutput` and `IDXGIOutput1` display-mode/bounds calls so DX11/DX12 games
/// enumerate the split-screen pane's resolution instead of falling back to low monitor modes.
fn install_dxgi_output() -> usize {
    let dxgi = com::module("dxgi.dll");
    if dxgi.is_null() {
        return 0;
    }
    let Some(create_ptr) = com::proc(dxgi, c"CreateDXGIFactory1") else {
        return 0;
    };
    type CreateFactory1 = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    let create: CreateFactory1 = unsafe { std::mem::transmute(create_ptr) };
    let mut factory = 0usize;
    if unsafe { create(&IID_IDXGIFACTORY1, &mut factory) } < 0 || factory == 0 {
        return 0;
    }
    let mut output = 0usize;
    for i in 0..8u32 {
        let mut adapter = 0usize;
        // IDXGIFactory1::EnumAdapters1 is slot 12.
        if vcall!(factory, 12, fn(u32, *mut usize) -> i32, i, &mut adapter) < 0 || adapter == 0 {
            break;
        }
        // IDXGIAdapter::EnumOutputs is slot 7.
        let hr = vcall!(adapter, 7, fn(u32, *mut usize) -> i32, 0, &mut output);
        release(adapter);
        if hr >= 0 && output != 0 {
            break;
        }
    }
    release(factory);
    if output == 0 {
        return 0;
    }
    let mut n = 0;
    n += arm(
        &OUTPUT_GET_DESC,
        com::slot(output, 7),
        output_get_desc as OutputGetDesc,
        "IDXGIOutput::GetDesc",
    );
    n += arm(
        &OUTPUT_MODES,
        com::slot(output, 8),
        output_get_modes as GetDisplayModeList,
        "IDXGIOutput::GetDisplayModeList",
    );
    n += arm(
        &OUTPUT_CLOSEST,
        com::slot(output, 9),
        output_find_closest as FindClosestMode,
        "IDXGIOutput::FindClosestMatchingMode",
    );
    let out1 = com::query(output, &IID_IDXGIOUTPUT1);
    if out1 != 0 {
        n += arm(
            &OUTPUT_MODES1,
            com::slot(out1, 19),
            output_get_modes1 as GetDisplayModeList1,
            "IDXGIOutput1::GetDisplayModeList1",
        );
        n += arm(
            &OUTPUT_CLOSEST1,
            com::slot(out1, 20),
            output_find_closest1 as FindClosestMode1,
            "IDXGIOutput1::FindClosestMatchingMode1",
        );
        release(out1);
    }
    release(output);
    n
}

/// Hooks the fullscreen calls of DXGI's swap chains, factories, and outputs, found through
/// the throwaway swap chain `swap` (dxgi.rs): every swap chain, factory and output shares them.
pub fn install_dxgi(swap: usize) -> usize {
    let mut n = 0;
    n += arm(
        &SET_FULLSCREEN,
        com::slot(swap, 10),
        set_fullscreen as SetFullscreen,
        "IDXGISwapChain::SetFullscreenState",
    );
    n += arm(
        &GET_FULLSCREEN,
        com::slot(swap, 11),
        get_fullscreen as GetFullscreen,
        "IDXGISwapChain::GetFullscreenState",
    );
    n += arm(
        &RESIZE_TARGET,
        com::slot(swap, 14),
        resize_target as ResizeTarget,
        "IDXGISwapChain::ResizeTarget",
    );
    let mut factory = 0usize;
    // IDXGIObject::GetParent.
    if vcall!(
        swap,
        6,
        fn(*const Guid, *mut usize) -> i32,
        &IID_IDXGIFACTORY,
        &mut factory
    ) >= 0
        && factory != 0
    {
        n += arm(
            &CREATE_SWAP_CHAIN,
            com::slot(factory, 10),
            create_swap_chain as CreateSwapChain,
            "IDXGIFactory::CreateSwapChain",
        );
        n += arm(
            &MAKE_ASSOCIATION,
            com::slot(factory, 8),
            make_window_association as MakeWindowAssociation,
            "IDXGIFactory::MakeWindowAssociation",
        );
        let f2 = com::query(factory, &IID_IDXGIFACTORY2);
        if f2 != 0 {
            n += arm(
                &CREATE_FOR_HWND,
                com::slot(f2, 15),
                create_for_hwnd as CreateForHwnd,
                "IDXGIFactory2::CreateSwapChainForHwnd",
            );
            release(f2);
        }
        release(factory);
    }
    n += install_dxgi_output();
    n
}

/// Pure helper: a monitor's DXGI display mode list as a copy in pane `(vw, vh)` sees it:
/// the pane's size at each of the monitor's refresh rates, and no other size. A fullscreen
/// game matches the resolution it saved against this list (or `FindClosestMatchingMode`):
/// with the monitor's smaller modes listed, a saved one that isn't the pane's (from another
/// layout, or a low mode it once fell back to) finds a near one among them and keeps it,
/// scaled into the pane at the wrong size and aspect. Leaves an empty list empty
/// (unsupported formats stay unsupported).
trait DxgiMode: Copy + Default {
    fn dims(&self) -> (u32, u32);
    fn set_dims(&mut self, w: u32, h: u32);
    fn scanline(&self) -> u32;
    fn refresh(&self) -> (u32, u32);
    fn stereo(&self) -> i32 {
        0
    }
}

impl DxgiMode for ModeDesc {
    fn dims(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn set_dims(&mut self, w: u32, h: u32) {
        self.width = w;
        self.height = h;
    }
    fn scanline(&self) -> u32 {
        self.scanline
    }
    fn refresh(&self) -> (u32, u32) {
        (self.refresh_num, self.refresh_den)
    }
}

impl DxgiMode for ModeDesc1 {
    fn dims(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn set_dims(&mut self, w: u32, h: u32) {
        self.width = w;
        self.height = h;
    }
    fn scanline(&self) -> u32 {
        self.scanline
    }
    fn refresh(&self) -> (u32, u32) {
        (self.refresh_num, self.refresh_den)
    }
    fn stereo(&self) -> i32 {
        self.stereo
    }
}

fn pane_modes<M: DxgiMode>(raw: &[M], vw: u32, vh: u32) -> Vec<M> {
    if raw.is_empty() || vw == 0 || vh == 0 {
        return Vec::new();
    }
    let mut rates: Vec<((u32, u32, i32), M)> = Vec::new();
    for &m in raw {
        let (num, den) = m.refresh();
        let key = (num, den, m.stereo());
        if let Some((_, best)) = rates.iter_mut().find(|(k, _)| *k == key) {
            // Prefer progressive scanline and larger source mode as template.
            let score = |x: &M| {
                let (w, h) = x.dims();
                (u64::from(x.scanline() == 1) << 63) | (u64::from(w) * u64::from(h))
            };
            if score(&m) > score(best) {
                *best = m;
            }
        } else if rates.len() < 8 {
            rates.push((key, m));
        }
    }
    rates.sort_by(|((n1, d1, s1), _), ((n2, d2, s2), _)| {
        let r1 = u64::from(*n1) * u64::from((*d2).max(1));
        let r2 = u64::from(*n2) * u64::from((*d1).max(1));
        s1.cmp(s2).then_with(|| r1.cmp(&r2))
    });
    rates
        .into_iter()
        .map(|(_, mut tmpl)| {
            tmpl.set_dims(vw, vh);
            tmpl
        })
        .collect()
}

#[cfg(test)]
pub fn pane_display_modes(raw: &[ModeDesc], vw: u32, vh: u32) -> Vec<ModeDesc> {
    pane_modes(raw, vw, vh)
}

/// Same as `pane_display_modes` for `DXGI_MODE_DESC1`.
#[cfg(test)]
pub fn pane_display_modes1(raw: &[ModeDesc1], vw: u32, vh: u32) -> Vec<ModeDesc1> {
    pane_modes(raw, vw, vh)
}

/// `FindClosestMatchingMode` in a pane: the pane's size, whatever was asked for (the
/// pane's is the only size its mode list has), keeping the refresh rate and format DXGI
/// found.
fn closest_in_pane(want: (u32, u32), closest: &mut (u32, u32), vw: u32, vh: u32) {
    if *closest != (vw, vh) {
        crate::log_throttled!(4, |n| {
            log!(
                "video: the game asks DXGI for the display mode closest to {}x{}: told the pane's {vw}x{vh}, not {}x{} (call {n})",
                want.0,
                want.1,
                closest.0,
                closest.1
            );
        });
    }
    *closest = (vw, vh);
}

struct OutputGuard;
impl Drop for OutputGuard {
    fn drop(&mut self) {
        IN_OUTPUT_HOOK.with(|f| f.set(false));
    }
}

fn enter_output_hook() -> Option<OutputGuard> {
    if IN_OUTPUT_HOOK.with(|f| f.replace(true)) {
        None
    } else {
        Some(OutputGuard)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_get_desc(output: usize, desc: *mut OutputDesc) -> i32 {
        let real = OUTPUT_GET_DESC.get().unwrap();
        let hr = unsafe { real.call(output, desc) };
        if hr >= 0
            && !desc.is_null()
            && let Some((vw, vh)) = crate::window::screen_for_caller()
        {
            unsafe {
                (*desc).desktop_left = 0;
                (*desc).desktop_top = 0;
                (*desc).desktop_right = vw as i32;
                (*desc).desktop_bottom = vh as i32;
            }
        }
        hr
    }
}

unsafe fn get_modes_impl<M: DxgiMode>(
    label: &str,
    format: u32,
    num_modes: *mut u32,
    desc: *mut M,
    call: impl Fn(*mut u32, *mut M) -> i32,
) -> i32 {
    let Some(_guard) = enter_output_hook() else {
        return call(num_modes, desc);
    };
    let Some((vw, vh)) = crate::window::modes_for_caller() else {
        return call(num_modes, desc);
    };
    if num_modes.is_null() {
        return call(num_modes, desc);
    }
    let mut real_count = 0u32;
    let hr = call(&mut real_count, std::ptr::null_mut());
    if hr < 0 || real_count == 0 {
        unsafe { *num_modes = 0 };
        return hr;
    }
    let mut raw = vec![M::default(); real_count as usize];
    let mut got = real_count;
    let hr2 = call(&mut got, raw.as_mut_ptr());
    if hr2 < 0 {
        return call(num_modes, desc);
    }
    raw.truncate(got as usize);
    let modes = pane_modes(&raw, vw, vh);
    crate::log_throttled!(2, |_| {
        log!(
            "video: DXGI {label} modes for pane {vw}x{vh}: {got} monitor mode(s) -> {} pane mode(s) (format {format})",
            modes.len()
        );
    });
    if desc.is_null() {
        unsafe { *num_modes = modes.len() as u32 };
        return S_OK;
    }
    let cap = unsafe { *num_modes } as usize;
    if cap < modes.len() {
        unsafe { *num_modes = modes.len() as u32 };
        return DXGI_ERROR_MORE_DATA;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(modes.as_ptr(), desc, modes.len());
        *num_modes = modes.len() as u32;
    }
    S_OK
}

unsafe fn find_closest_impl<M: DxgiMode>(
    want: *const M,
    closest: *mut M,
    call: impl FnOnce() -> i32,
) -> i32 {
    let Some(_guard) = enter_output_hook() else {
        return call();
    };
    let hr = call();
    if hr >= 0
        && !want.is_null()
        && !closest.is_null()
        && let Some((vw, vh)) = crate::window::modes_for_caller()
    {
        let w = unsafe { (*want).dims() };
        let mut c = unsafe { (*closest).dims() };
        closest_in_pane(w, &mut c, vw, vh);
        unsafe { (*closest).set_dims(c.0, c.1) };
    }
    hr
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_get_modes(output: usize, format: u32, flags: u32, num_modes: *mut u32, desc: *mut ModeDesc) -> i32 {
        let real = OUTPUT_MODES.get().unwrap();
        unsafe { get_modes_impl("output", format, num_modes, desc, |n, d| real.call(output, format, flags, n, d)) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_get_modes1(output: usize, format: u32, flags: u32, num_modes: *mut u32, desc: *mut ModeDesc1) -> i32 {
        let real = OUTPUT_MODES1.get().unwrap();
        unsafe { get_modes_impl("output1", format, num_modes, desc, |n, d| real.call(output, format, flags, n, d)) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_find_closest(output: usize, want: *const ModeDesc, closest: *mut ModeDesc, dev: usize) -> i32 {
        let real = OUTPUT_CLOSEST.get().unwrap();
        unsafe { find_closest_impl(want, closest, || real.call(output, want, closest, dev)) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn output_find_closest1(output: usize, want: *const ModeDesc1, closest: *mut ModeDesc1, dev: usize) -> i32 {
        let real = OUTPUT_CLOSEST1.get().unwrap();
        unsafe { find_closest_impl(want, closest, || real.call(output, want, closest, dev)) }
    }
}

fn wanted(swap: usize, on: bool) {
    let empty = {
        let mut w = crate::sys::lock(&WANTED);
        if on {
            w.insert(swap);
        } else {
            w.remove(&swap);
        }
        let empty = w.is_empty();
        WANTED_ANY.store(!empty, Ordering::Release);
        empty
    };
    if empty && EXCLUSIVE_SIZE.load(Ordering::Relaxed) != 0 {
        set_exclusive_size(None);
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_fullscreen(swap: usize, fullscreen: i32, target: usize) -> i32 {
        let real = SET_FULLSCREEN.get().unwrap();
        if !keep_windowed() {
            return unsafe { real.call(swap, fullscreen, target) };
        }
        wanted(swap, fullscreen != 0);
        if fullscreen != 0 {
            told("SetFullscreenState");
        }
        // Shows whether the game re-applies its video mode (after its pane was resized, say).
        crate::log_throttled!(6, |n| {
            log!("video: the game sets its swap chain {} (SetFullscreenState, call {n}): it stays windowed in its pane", if fullscreen != 0 { "fullscreen" } else { "windowed" });
        });
        // Back to windowed if it went fullscreen before the copy was put in a pane.
        let mut now = 0i32;
        let Some(get) = GET_FULLSCREEN.get() else { return S_OK };
        if unsafe { get.call(swap, &mut now, std::ptr::null_mut()) } >= 0 && now != 0 {
            return unsafe { real.call(swap, 0, 0) };
        }
        S_OK
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_fullscreen(swap: usize, fullscreen: *mut i32, target: *mut usize) -> i32 {
        let hr = unsafe { GET_FULLSCREEN.get().unwrap().call(swap, fullscreen, target) };
        if hr < 0 || !keep_windowed() || !crate::sys::lock(&WANTED).contains(&swap) {
            return hr;
        }
        if !fullscreen.is_null() {
            unsafe { fullscreen.write(1) };
        }
        // The output a fullscreen swap chain would be on: the one its window is on.
        if !target.is_null() && unsafe { target.read() } == 0 {
            let mut out = 0usize;
            if vcall!(swap, 15, fn(*mut usize) -> i32, &mut out) >= 0 {
                unsafe { target.write(out) };
            }
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn resize_target(swap: usize, mode: usize) -> i32 {
        if keep_windowed() {
            if mode != 0 {
                let m = unsafe { *(mode as *const ModeDesc) };
                crate::log_throttled!(4, |n| {
                    log!("video: the game asks for its window or display mode at {}x{} (ResizeTarget, call {n}): left as it is, the pane sizes the window", m.width, m.height);
                });
            }
            return S_OK;
        }
        unsafe { RESIZE_TARGET.get().unwrap().call(swap, mode) }
    }
}

type MakeWindowAssociation = unsafe extern "system" fn(usize, usize, u32) -> i32;
static MAKE_ASSOCIATION: OnceLock<GenericDetour<MakeWindowAssociation>> = OnceLock::new();
/// `DXGI_MWA_NO_ALT_ENTER`.
const NO_ALT_ENTER: u32 = 2;

crate::sys::ffi::ffi_fn! {
    /// DXGI watches the game's window for Alt+Enter and switches the swap chain to
    /// fullscreen itself: in a pane that's turned off, as the game's own switch is.
    unsafe extern "system" fn make_window_association(factory: usize, hwnd: usize, flags: u32) -> i32 {
        let real = MAKE_ASSOCIATION.get().unwrap();
        if !keep_windowed() || hwnd == 0 || flags & NO_ALT_ENTER != 0 {
            return unsafe { real.call(factory, hwnd, flags) };
        }
        static TOLD_ALT: AtomicBool = AtomicBool::new(false);
        if !TOLD_ALT.swap(true, Ordering::Relaxed) {
            log!("video: DXGI's Alt+Enter switch to fullscreen is off for the game's window (0x{hwnd:x}): it stays in its pane");
        }
        unsafe { real.call(factory, hwnd, flags | NO_ALT_ENTER) }
    }
}

/// `DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH`.
const ALLOW_MODE_SWITCH: u32 = 0x2;

/// Strips `DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH` while the copy is kept windowed so
/// DXGI cannot change the display mode on a swap chain create or resize.
pub(super) fn keep_flags(flags: u32, windowed: bool) -> u32 {
    if windowed {
        flags & !ALLOW_MODE_SWITCH
    } else {
        flags
    }
}

/// Drops any remembered fullscreen wish for `swap` (when its window is destroyed), and
/// the size a window was held at for stretched frames: a new window is put in the pane
/// and looked at afresh.
/// Clears `swapchain_fit` oscillation tracking when `hwnd` is destroyed (so a recycled
/// HWND starts clean without letting an unrelated secondary window lift suppression).
pub(super) fn forget_window(hwnd: usize) {
    let mut fit = crate::sys::lock(&SWAPCHAIN_FIT);
    fit.forget_window(hwnd);
    HAS_PENDING_RESIZE.store(fit.has_pending(), Ordering::Release);
}

pub(super) fn forget_swap(swap: usize) {
    wanted(swap, false);
    cancel_pending_resize(swap);
    *crate::sys::lock(&MISMATCH) = None;
    if STRETCHED_SIZE.load(Ordering::Relaxed) != 0 {
        set_stretched(None, (0, 0));
    }
}

/// Records whether a Direct3D 9 device asked for exclusive fullscreen (kept windowed in a pane).
pub(super) fn note_d3d9_fullscreen(device: usize, fullscreen: bool) {
    if device != 0 {
        wanted(device, fullscreen);
    }
}

/// Records a virtual swapchain's fullscreen wish without calling into `dxgi.dll`.
pub(super) fn note_virtual_fullscreen(swap: usize, on: bool) {
    if !keep_windowed() {
        return;
    }
    wanted(swap, on);
    if on {
        told("SetFullscreenState");
    }
}

/// A swap chain was made: what's known of the one before at its address goes (a
/// fullscreen one's wish too: a windowed one made at the same address isn't it).
fn made_swap(swap: usize, device: usize) {
    wanted(swap, false);
    super::dxgi::forget(swap);
    super::d3d12::note_swap(swap, device);
}

/// Records a newly created swap chain, clearing stale state for its address before
/// recording whether the game asked for fullscreen so `made_swap` never wipes `want_fs`.
fn finish_create(swap: usize, device: usize, want_fs: bool, dims: Option<(u32, u32, usize)>) {
    made_swap(swap, device);
    if want_fs {
        wanted(swap, true);
    }
    if let Some((w, h, hwnd)) = dims {
        if want_fs {
            note_backbuffer_size(swap, w, h);
        } else {
            note_requested(swap, w, h, hwnd, "DXGI");
        }
    }
}

unsafe fn finish_virtual_create(
    out: *mut usize,
    swap: usize,
    device: usize,
    w: u32,
    h: u32,
    hwnd: usize,
    want_fs: bool,
) -> i32 {
    if want_fs {
        told("a fullscreen swap chain");
    }
    unsafe { out.write(swap) };
    finish_create(swap, device, want_fs, Some((w, h, hwnd)));
    S_OK
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_swap_chain(factory: usize, device: usize, desc: *mut SwapChainDesc, out: *mut usize) -> i32 {
        let real = CREATE_SWAP_CHAIN.get().unwrap();
        if !desc.is_null()
            && !out.is_null()
            && super::virtual_swapchain::should_try()
            && !super::lower_layer_presents(|| unsafe { (*desc).window })
        {
            let keep_win = keep_windowed();
            let want_fs = keep_win && unsafe { (*desc).windowed } == 0;
            if let Some((swap, w, h)) = unsafe { super::virtual_swapchain::try_create_swap_chain(factory, device, &*desc, keep_win) } {
                return unsafe { finish_virtual_create(out, swap, device, w, h, (*desc).window, want_fs) };
            }
        }
        if !keep_windowed() || desc.is_null() {
            let hr = unsafe { real.call(factory, device, desc, out) };
            if hr >= 0 && !out.is_null() {
                let dims = (!desc.is_null() && unsafe { (*desc).windowed } != 0)
                    .then(|| unsafe { ((*desc).width, (*desc).height, (*desc).window) });
                finish_create(unsafe { out.read() }, device, false, dims);
            }
            return hr;
        }
        let windowed_ptr = unsafe { &raw mut (*desc).windowed };
        let flags_ptr = unsafe { &raw mut (*desc).flags };
        let orig_windowed = unsafe { windowed_ptr.read() };
        let orig_flags = unsafe { flags_ptr.read() };
        let (req_w, req_h, req_hwnd) = unsafe { ((*desc).width, (*desc).height, (*desc).window) };
        let want_fs = orig_windowed == 0;
        crate::log_throttled!(3, |n| {
            log!("video: the game creates a DXGI swap chain {req_w}x{req_h} (windowed={orig_windowed}, hwnd=0x{req_hwnd:x}, call {n})");
        });
        let new_flags = keep_flags(orig_flags, true);
        if want_fs {
            told("a fullscreen swap chain");
            // The game's own description, windowed for the call and put back after.
            unsafe { windowed_ptr.write(1) };
        }
        if new_flags != orig_flags {
            unsafe { flags_ptr.write(new_flags) };
        }
        let hr = unsafe { real.call(factory, device, desc, out) };
        if want_fs {
            unsafe { windowed_ptr.write(orig_windowed) };
        }
        if new_flags != orig_flags {
            unsafe { flags_ptr.write(orig_flags) };
        }
        if hr >= 0 && !out.is_null() {
            let (w, h) = unsafe { ((*desc).width, (*desc).height) };
            finish_create(unsafe { out.read() }, device, want_fs, Some((w, h, req_hwnd)));
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_for_hwnd(
        factory: usize,
        device: usize,
        hwnd: usize,
        desc: usize,
        fs: *const FullscreenDesc,
        output: usize,
        out: *mut usize,
    ) -> i32 {
        let real = CREATE_FOR_HWND.get().unwrap();
        if desc != 0
            && !out.is_null()
            && output == 0
            && super::virtual_swapchain::should_try()
            && !super::lower_layer_presents(|| hwnd)
        {
            let keep_win = keep_windowed();
            let fs_val = (!fs.is_null()).then(|| unsafe { *fs });
            let want_fs = keep_win && fs_val.is_some_and(|f| f.windowed == 0);
            let desc_ref = unsafe { &*(desc as *const super::virtual_swapchain::SwapChainDesc1) };
            if let Some((swap, w, h)) = unsafe { super::virtual_swapchain::try_create_for_hwnd(factory, device, hwnd, desc_ref, fs_val, keep_win) } {
                return unsafe { finish_virtual_create(out, swap, device, w, h, hwnd, want_fs) };
            }
        }
        if !keep_windowed() {
            let hr = unsafe { real.call(factory, device, hwnd, desc, fs, output, out) };
            if hr >= 0 && !out.is_null() {
                let dims = (desc != 0 && (fs.is_null() || unsafe { (*fs).windowed } != 0)).then(|| {
                    let d = unsafe { *(desc as *const [u32; 2]) };
                    (d[0], d[1], hwnd)
                });
                finish_create(unsafe { out.read() }, device, false, dims);
            }
            return hr;
        }
        // Copy DXGI_SWAP_CHAIN_DESC1 (12 u32s, Flags at index 11) so we can strip mode switch
        // without mutating the caller's const struct.
        let desc1 = (desc != 0).then(|| {
            let mut d = unsafe { *(desc as *const [u32; 12]) };
            d[11] = keep_flags(d[11], true);
            d
        });
        let desc_arg = desc1.as_ref().map_or(0, |d| d.as_ptr() as usize);
        let want_fs = !fs.is_null() && unsafe { (*fs).windowed } == 0;
        if let Some(d) = desc1 {
            let (req_w, req_h) = (d[0], d[1]);
            crate::log_throttled!(3, |n| {
                log!("video: the game creates a DXGI swap chain for hwnd 0x{hwnd:x} at {req_w}x{req_h} (fullscreen={want_fs}, call {n})");
            });
        }
        let windowed = if want_fs {
            told("a fullscreen swap chain");
            let mut w = unsafe { *fs };
            w.windowed = 1;
            w
        } else {
            FullscreenDesc { refresh_num: 0, refresh_den: 0, scanline: 0, scaling: 0, windowed: 1 }
        };
        let fs_arg = if want_fs { &raw const windowed } else { fs };
        let hr = unsafe { real.call(factory, device, hwnd, desc_arg, fs_arg, output, out) };
        if hr >= 0 && !out.is_null() {
            finish_create(unsafe { out.read() }, device, want_fs, desc1.map(|d| (d[0], d[1], hwnd)));
        }
        hr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(w: u32, h: u32, num: u32, den: u32) -> ModeDesc {
        ModeDesc {
            width: w,
            height: h,
            refresh_num: num,
            refresh_den: den,
            format: 28,
            scanline: 1,
            scaling: 0,
        }
    }

    #[test]
    fn create_for_hwnd_keeps_fullscreen_wish_after_made_swap() {
        let swap = 0x5555_1230usize;
        // Creating a fullscreen swap chain must record it as wanted after clearing stale
        // state for that address (not wipe the wish immediately after setting it).
        finish_create(swap, 0, true, None);
        assert!(
            crate::sys::lock(&WANTED).contains(&swap),
            "fullscreen wish stays recorded"
        );
        // A later windowed swap chain at the same address clears the old wish.
        finish_create(swap, 0, false, None);
        assert!(
            !crate::sys::lock(&WANTED).contains(&swap),
            "windowed swap chain clears stale wish"
        );
        // Explicit cleanup on window destroy also removes the entry.
        finish_create(swap, 0, true, None);
        forget_swap(swap);
        assert!(!crate::sys::lock(&WANTED).contains(&swap));
    }

    #[test]
    fn allow_mode_switch_is_stripped_only_when_kept_windowed() {
        let flags = ALLOW_MODE_SWITCH | 0x40 | 0x800;
        assert_eq!(keep_flags(flags, true), 0x40 | 0x800);
        assert_eq!(keep_flags(flags, false), flags);
    }

    #[test]
    fn dxgi_struct_layouts_match_windows_abi() {
        assert_eq!(std::mem::size_of::<ModeDesc>(), 28);
        assert_eq!(std::mem::size_of::<ModeDesc1>(), 32);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<OutputDesc>(), 96);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(std::mem::size_of::<OutputDesc>(), 92);
        assert_eq!(std::mem::offset_of!(OutputDesc, desktop_left), 64);
        assert_eq!(std::mem::offset_of!(OutputDesc, monitor), 88);
    }

    #[test]
    fn pane_display_modes_list_only_the_pane_size() {
        let raw = vec![
            mode(720, 576, 60000, 1001),
            mode(1280, 720, 60000, 1001),
            mode(1280, 720, 100000, 1000),
            mode(1920, 1080, 100000, 1000),
            mode(3440, 1440, 100000, 1000),
        ];
        // Only the pane's size, once per refresh rate, in ascending order: a saved low mode
        // (720x576) or one from another layout has nothing smaller to land on.
        let got = pane_display_modes(&raw, 1720, 1440);
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|m| (m.width, m.height) == (1720, 1440)));
        assert_eq!((got[0].refresh_num, got[1].refresh_num), (60000, 100000));
        // A pane the size of a real mode lists it once per rate, not twice.
        let exact = pane_display_modes(&raw, 1280, 720);
        assert_eq!(exact.len(), 2);
        assert!(exact.iter().all(|m| (m.width, m.height) == (1280, 720)));
        // Empty (unsupported format) stays empty.
        assert!(pane_display_modes(&[], 1720, 1440).is_empty());
        let raw1: Vec<ModeDesc1> = raw
            .iter()
            .map(|m| ModeDesc1 {
                width: m.width,
                height: m.height,
                refresh_num: m.refresh_num,
                refresh_den: m.refresh_den,
                format: m.format,
                scanline: m.scanline,
                scaling: m.scaling,
                stereo: 0,
            })
            .collect();
        let got1 = pane_display_modes1(&raw1, 1793, 1440);
        assert_eq!(got1.len(), 2);
        assert!(got1.iter().all(|m| (m.width, m.height) == (1793, 1440)));
    }

    #[test]
    fn closest_mode_in_a_pane_is_the_pane() {
        // A saved low mode, one larger than the pane and "any size" all come back as the pane.
        for (want, real) in [
            ((720, 540), (720, 576)),
            ((2560, 1080), (2560, 1080)),
            ((0, 0), (3440, 1440)),
            ((1720, 1440), (1600, 1200)),
        ] {
            let mut c = real;
            closest_in_pane(want, &mut c, 1720, 1440);
            assert_eq!(c, (1720, 1440), "asked {want:?}");
        }
    }

    #[test]
    fn stretched_frames_size_the_window_only_when_they_differ() {
        let pane = (1720, 1440);
        // A game borderless at 1024x768: a window the pane's size, frames stretched.
        assert_eq!(
            stretch_decision((1024, 768), (1720, 1440), pane, None),
            Stretch::Mismatch
        );
        // Once held at the frames' size, nothing more to do, even if the game later sizes
        // its buffers to that window (ResizeBuffers(0, 0)).
        assert_eq!(
            stretch_decision((1024, 768), (1024, 768), pane, Some((1024, 768))),
            Stretch::Fits
        );
        // Another resolution picked while held: the window follows it.
        assert_eq!(
            stretch_decision((1280, 960), (1024, 768), pane, Some((1024, 768))),
            Stretch::Mismatch
        );
        // The pane's resolution again: back to the pane.
        assert_eq!(
            stretch_decision((1720, 1440), (1024, 768), pane, Some((1024, 768))),
            Stretch::Release
        );
        // Frames the pane's size, or the game's own smaller window drawn 1:1: fine as it is.
        assert_eq!(
            stretch_decision((1720, 1440), (1720, 1440), pane, None),
            Stretch::Fits
        );
        assert_eq!(
            stretch_decision((1280, 720), (1280, 720), pane, None),
            Stretch::Fits
        );
        // A throwaway or splash swap chain, or a minimized window, says nothing.
        assert_eq!(
            stretch_decision((64, 64), (1720, 1440), pane, None),
            Stretch::Fits
        );
        assert_eq!(
            stretch_decision((1024, 768), (0, 0), pane, None),
            Stretch::Fits
        );
        // Frames larger than the pane (a saved native resolution): the window takes them too.
        assert_eq!(
            stretch_decision((3440, 1440), (1720, 1440), pane, None),
            Stretch::Mismatch
        );
    }

    #[test]
    fn swapchain_fit_allows_single_resolution_change_and_return_to_pane() {
        let pane = (1720, 1440);
        let hwnd = 0x1001usize;
        let t0 = Instant::now();
        let mut fit = SwapchainFit::new();

        // Single non-pane resolution change (e.g. from settings menu) applies immediately.
        assert_eq!(
            fit.step(hwnd, (1920, 1080), pane, pane, None, t0),
            SwapchainAction::Apply(Some((1920, 1080)))
        );
        // Redundant requests for the already-held size are ignored and don't count as flips.
        for i in 1..=10 {
            let t = t0 + Duration::from_millis(i * 16);
            assert_eq!(
                fit.step(
                    hwnd,
                    (1920, 1080),
                    (1920, 1080),
                    pane,
                    Some((1920, 1080)),
                    t
                ),
                SwapchainAction::Ignore
            );
        }
        // Returning to the pane releases immediately.
        assert_eq!(
            fit.step(
                hwnd,
                pane,
                (1920, 1080),
                pane,
                Some((1920, 1080)),
                t0 + Duration::from_millis(500)
            ),
            SwapchainAction::Apply(None)
        );
        // Redundant pane requests while already at pane are ignored.
        assert_eq!(
            fit.step(
                hwnd,
                pane,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(520)
            ),
            SwapchainAction::Ignore
        );
        // Switching to another resolution still works.
        assert_eq!(
            fit.step(
                hwnd,
                (1280, 720),
                pane,
                pane,
                None,
                t0 + Duration::from_millis(600)
            ),
            SwapchainAction::Apply(Some((1280, 720)))
        );
    }

    #[test]
    fn swapchain_fit_backs_off_on_rapid_oscillation() {
        let pane = (1720, 1440);
        let alt = (1920, 1080);
        let hwnd = 0x2002usize;
        let t0 = Instant::now();
        let mut fit = SwapchainFit::new();

        // Simulate ~50 Hz ResizeBuffers <-> async SetWindowPos oscillation.
        assert_eq!(
            fit.step(hwnd, alt, pane, pane, None, t0),
            SwapchainAction::Apply(Some(alt))
        );
        assert_eq!(
            fit.step(
                hwnd,
                pane,
                pane,
                pane,
                Some(alt),
                t0 + Duration::from_millis(13)
            ),
            SwapchainAction::Apply(None)
        );
        assert_eq!(
            fit.step(hwnd, alt, pane, pane, None, t0 + Duration::from_millis(33)),
            SwapchainAction::Apply(Some(alt))
        );
        assert_eq!(
            fit.step(
                hwnd,
                pane,
                alt,
                pane,
                Some(alt),
                t0 + Duration::from_millis(53)
            ),
            SwapchainAction::BackOff
        );
        // Once backed off, further requests on the same window are ignored even after the window elapses.
        assert_eq!(
            fit.step(hwnd, alt, pane, pane, None, t0 + Duration::from_millis(73)),
            SwapchainAction::Ignore
        );
        assert_eq!(
            fit.step(hwnd, alt, pane, pane, None, t0 + Duration::from_secs(10)),
            SwapchainAction::Ignore
        );

        // Oscillation starting while already held at a non-pane size also triggers BackOff
        // (even when the 4th transition itself is a non-pane request).
        let mut fit2 = SwapchainFit::new();
        assert_eq!(
            fit2.step(hwnd, pane, alt, pane, Some(alt), t0),
            SwapchainAction::Apply(None)
        );
        assert_eq!(
            fit2.step(hwnd, alt, pane, pane, None, t0 + Duration::from_millis(20)),
            SwapchainAction::Apply(Some(alt))
        );
        assert_eq!(
            fit2.step(
                hwnd,
                pane,
                alt,
                pane,
                Some(alt),
                t0 + Duration::from_millis(40)
            ),
            SwapchainAction::Apply(None)
        );
        assert_eq!(
            fit2.step(hwnd, alt, pane, pane, None, t0 + Duration::from_millis(60)),
            SwapchainAction::BackOff
        );
    }

    #[test]
    fn swapchain_fit_allows_slow_back_and_forth() {
        let pane = (1720, 1440);
        let alt = (1920, 1080);
        let hwnd = 0x3003usize;
        let t0 = Instant::now();
        let mut fit = SwapchainFit::new();

        // Legitimate menu changes spaced outside OSCILLATION_WINDOW never suppress swapchain_fit.
        for cycle in 0..5u64 {
            let t_stretch = t0 + Duration::from_secs(cycle * 10);
            let t_release = t_stretch + Duration::from_secs(5);
            assert_eq!(
                fit.step(hwnd, alt, pane, pane, None, t_stretch),
                SwapchainAction::Apply(Some(alt))
            );
            assert_eq!(
                fit.step(hwnd, pane, alt, pane, Some(alt), t_release),
                SwapchainAction::Apply(None)
            );
        }
    }

    #[test]
    fn swapchain_fit_resets_only_for_new_or_destroyed_hwnd() {
        let pane = (1720, 1440);
        let alt = (1920, 1080);
        let t0 = Instant::now();
        let mut fit = SwapchainFit::new();

        // Suppress swapchain_fit on the first window.
        assert_eq!(
            fit.step(0x100, alt, pane, pane, None, t0),
            SwapchainAction::Apply(Some(alt))
        );
        assert_eq!(
            fit.step(
                0x100,
                pane,
                alt,
                pane,
                Some(alt),
                t0 + Duration::from_millis(20)
            ),
            SwapchainAction::Apply(None)
        );
        assert_eq!(
            fit.step(0x100, alt, pane, pane, None, t0 + Duration::from_millis(40)),
            SwapchainAction::Apply(Some(alt))
        );
        assert_eq!(
            fit.step(
                0x100,
                pane,
                alt,
                pane,
                Some(alt),
                t0 + Duration::from_millis(60)
            ),
            SwapchainAction::BackOff
        );

        // Destroying an unrelated secondary window does NOT lift suppression.
        fit.forget_window(0x999);
        assert_eq!(
            fit.step(0x100, alt, pane, pane, None, t0 + Duration::from_millis(80)),
            SwapchainAction::Ignore
        );

        // Destroying the tracked window clears suppression (even if Windows recycles the same HWND).
        fit.forget_window(0x100);
        assert_eq!(
            fit.step(
                0x100,
                alt,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(100)
            ),
            SwapchainAction::Apply(Some(alt))
        );

        // Re-suppress and verify a different HWND also starts clean.
        assert_eq!(
            fit.step(
                0x100,
                pane,
                alt,
                pane,
                Some(alt),
                t0 + Duration::from_millis(120)
            ),
            SwapchainAction::Apply(None)
        );
        assert_eq!(
            fit.step(
                0x100,
                alt,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(140)
            ),
            SwapchainAction::Apply(Some(alt))
        );
        assert_eq!(
            fit.step(
                0x100,
                pane,
                alt,
                pane,
                Some(alt),
                t0 + Duration::from_millis(160)
            ),
            SwapchainAction::BackOff
        );
        assert_eq!(
            fit.step(
                0x200,
                alt,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(180)
            ),
            SwapchainAction::Apply(Some(alt))
        );
    }

    #[test]
    fn swapchain_fit_ignores_transient_resize_and_cancels_cleanly() {
        let pane = (1720, 720);
        let alt = (1920, 1080);
        let hwnd = 0x4004usize;
        let chain = 0xA001usize;
        let t0 = Instant::now();
        let mut fit = SwapchainFit::new();

        // A non-pane request arms pending without resizing immediately.
        assert_eq!(
            fit.request(hwnd, chain, alt, pane, pane, None, "DXGI", t0),
            SwapchainAction::Ignore
        );
        assert!(fit.has_pending());
        // 1 present at the non-pane size is not enough to settle.
        assert_eq!(
            fit.on_present(
                hwnd,
                chain,
                alt,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(13)
            ),
            None
        );
        assert!(fit.has_pending());
        // Reverting to pane size via ResizeBuffers(pane) cancels cleanly.
        assert_eq!(
            fit.request(
                hwnd,
                chain,
                pane,
                pane,
                pane,
                None,
                "DXGI",
                t0 + Duration::from_millis(14)
            ),
            SwapchainAction::Ignore
        );
        assert!(!fit.has_pending());

        // Reverting via pane-sized present also cancels cleanly.
        assert_eq!(
            fit.request(
                hwnd,
                chain,
                alt,
                pane,
                pane,
                None,
                "DXGI",
                t0 + Duration::from_millis(100)
            ),
            SwapchainAction::Ignore
        );
        assert!(fit.has_pending());
        assert_eq!(
            fit.on_present(
                hwnd,
                chain,
                pane,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(113)
            ),
            None
        );
        assert!(!fit.has_pending());

        // Explicit cancel (e.g. ResizeBuffers(0, 0) or swap chain destroyed) only clears its own chain.
        assert_eq!(
            fit.request(
                hwnd,
                chain,
                alt,
                pane,
                pane,
                None,
                "DXGI",
                t0 + Duration::from_millis(200)
            ),
            SwapchainAction::Ignore
        );
        assert_eq!(fit.cancel_pending(0xDEAD), None);
        assert!(fit.has_pending());
        assert_eq!(fit.cancel_pending(chain), Some(alt));
        assert!(!fit.has_pending());
    }

    #[test]
    fn swapchain_fit_single_slow_frame_does_not_settle() {
        let pane = (1720, 720);
        let alt = (1920, 1080);
        let hwnd = 0x5005usize;
        let chain = 0xA002usize;
        let t0 = Instant::now();
        let mut fit = SwapchainFit::new();

        assert_eq!(
            fit.request(hwnd, chain, alt, pane, pane, None, "DXGI", t0),
            SwapchainAction::Ignore
        );
        // Even if frame 1 hitched past RESIZE_SETTLE, 1 present must NOT confirm.
        assert_eq!(
            fit.on_present(
                hwnd,
                chain,
                alt,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(500)
            ),
            None
        );
        assert!(fit.has_pending());
        // 2nd present is still below RESIZE_SETTLE_FRAMES (3).
        assert_eq!(
            fit.on_present(
                hwnd,
                chain,
                alt,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(516)
            ),
            None
        );
        // Reverting on the next frame cancels without ever resizing the window.
        assert_eq!(
            fit.on_present(
                hwnd,
                chain,
                pane,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(532)
            ),
            None
        );
        assert!(!fit.has_pending());
    }

    #[test]
    fn swapchain_fit_confirms_persistent_size_and_releases_immediately() {
        let pane = (1720, 720);
        let alt = (1280, 720);
        let hwnd = 0x6006usize;
        let chain = 0xA003usize;
        let t0 = Instant::now();
        let mut fit = SwapchainFit::new();

        assert_eq!(
            fit.request(hwnd, chain, alt, pane, pane, None, "DXGI", t0),
            SwapchainAction::Ignore
        );
        // Redundant identical request keeps the original pending timer.
        assert_eq!(
            fit.request(
                hwnd,
                chain,
                alt,
                pane,
                pane,
                None,
                "DXGI",
                t0 + Duration::from_millis(10)
            ),
            SwapchainAction::Ignore
        );
        // Presents before RESIZE_SETTLE elapses do not confirm even once >= 3 frames.
        assert_eq!(
            fit.on_present(
                hwnd,
                chain,
                alt,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(16)
            ),
            None
        );
        assert_eq!(
            fit.on_present(
                hwnd,
                chain,
                alt,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(32)
            ),
            None
        );
        assert_eq!(
            fit.on_present(
                hwnd,
                chain,
                alt,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(48)
            ),
            None
        );
        // Once both RESIZE_SETTLE and RESIZE_SETTLE_FRAMES are met, confirms and applies.
        assert_eq!(
            fit.on_present(hwnd, chain, alt, pane, pane, None, t0 + RESIZE_SETTLE),
            Some(("DXGI", SwapchainAction::Apply(Some(alt))))
        );
        assert!(!fit.has_pending());
        // Returning to pane size releases immediately without waiting.
        assert_eq!(
            fit.request(
                hwnd,
                chain,
                pane,
                alt,
                pane,
                Some(alt),
                "DXGI",
                t0 + Duration::from_secs(1)
            ),
            SwapchainAction::Apply(None)
        );
    }

    #[test]
    fn swapchain_fit_respects_pane_resize_grace_window() {
        let old_pane = (1720, 720);
        let mid_pane = (2000, 720);
        let new_pane = (2293, 720);
        let hwnd = 0x7007usize;
        let chain = 0xA004usize;
        let t0 = Instant::now();
        let mut fit = SwapchainFit::new();

        // Pending resize is cancelled when a live pane resize happens.
        assert_eq!(
            fit.request(hwnd, chain, old_pane, new_pane, new_pane, None, "DXGI", t0),
            SwapchainAction::Ignore
        );
        assert!(fit.has_pending());
        assert_eq!(
            fit.note_pane_resized(t0 + Duration::from_millis(20)),
            Some(old_pane)
        );
        assert!(!fit.has_pending());

        // Stale intermediate drag size during the grace window does not arm swapchain_fit.
        assert_eq!(
            fit.request(
                hwnd,
                chain,
                mid_pane,
                new_pane,
                new_pane,
                None,
                "DXGI",
                t0 + Duration::from_millis(50)
            ),
            SwapchainAction::Ignore
        );
        assert!(!fit.has_pending());

        // Returning to the new pane size still releases immediately even inside the grace window.
        assert_eq!(
            fit.request(
                hwnd,
                chain,
                new_pane,
                old_pane,
                new_pane,
                Some(old_pane),
                "DXGI",
                t0 + Duration::from_millis(100)
            ),
            SwapchainAction::Apply(None)
        );

        // Once the grace window elapses, normal presentation confirmation works again.
        let t_after = t0 + Duration::from_millis(20) + STRETCH_SETTLE;
        assert_eq!(
            fit.request(
                hwnd,
                chain,
                (1280, 720),
                new_pane,
                new_pane,
                None,
                "DXGI",
                t_after
            ),
            SwapchainAction::Ignore
        );
        assert!(fit.has_pending());
    }

    #[test]
    fn swapchain_fit_multi_swapchain_and_forget_window() {
        let pane = (1720, 720);
        let alt = (1920, 1080);
        let hwnd = 0x8008usize;
        let chain_a = 0xA010usize;
        let chain_b = 0xA020usize;
        let t0 = Instant::now();
        let mut fit = SwapchainFit::new();

        assert_eq!(
            fit.request(hwnd, chain_a, alt, pane, pane, None, "DXGI", t0),
            SwapchainAction::Ignore
        );
        // Presents on another swap chain at the same size do not count toward chain_a's settle.
        for i in 1..=5u64 {
            assert_eq!(
                fit.on_present(
                    hwnd,
                    chain_b,
                    alt,
                    pane,
                    pane,
                    None,
                    t0 + Duration::from_millis(i * 100)
                ),
                None
            );
        }
        assert!(fit.has_pending());
        // Another swap chain on the same HWND presenting pane size cancels pending cleanly.
        assert_eq!(
            fit.on_present(
                hwnd,
                chain_b,
                pane,
                pane,
                pane,
                None,
                t0 + Duration::from_millis(600)
            ),
            None
        );
        assert!(!fit.has_pending());

        // forget_window clears pending only for the destroyed HWND.
        assert_eq!(
            fit.request(
                hwnd,
                chain_a,
                alt,
                pane,
                pane,
                None,
                "Direct3D 9",
                t0 + Duration::from_secs(1)
            ),
            SwapchainAction::Ignore
        );
        fit.forget_window(0x9999);
        assert!(fit.has_pending());
        fit.forget_window(hwnd);
        assert!(!fit.has_pending());
    }

    #[test]
    fn dxgi_output_hooks_install_on_real_adapter() {
        let _ = com::load("dxgi.dll");
        let n = install_dxgi_output();
        // On a headless/software-only machine with no outputs this may be 0; whenever a
        // real output exists we must have hooked GetDesc + GetDisplayModeList + FindClosest.
        if OUTPUT_GET_DESC.get().is_some() {
            assert!(OUTPUT_MODES.get().is_some());
            assert!(OUTPUT_CLOSEST.get().is_some());
            let _ = n;
        }
    }
}
