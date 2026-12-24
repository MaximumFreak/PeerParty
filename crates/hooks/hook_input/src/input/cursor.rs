//! The cursor of a split-screen copy: the real one is the session's, over the session's
//! window, so a copy's game never steals or conflicts with it. Instead:
//!
//! - When this copy owns the live OS pointer (`PaneProjection::live_os`), `GetCursorPos`
//!   (and `GetPhysicalCursorPos`, `GetCursorInfo`, `GetMessagePos`, and refreshed
//!   coalesced `WM_MOUSEMOVE`) reads the real Windows hardware cursor directly in-process
//!   and projects it through the pane's screen rect and UV crop—zero IPC latency, exact
//!   solo-play freshness and DPI coordinates.
//! - A one-shot `SetCursorPos` (menu warp) inversely projects to the compositor's pane
//!   and moves the real pointer while the compositor is in front, keeping hardware and
//!   game cursors 1:1. Repeated `SetCursorPos` calls within `RECENTER_WINDOW` (an aiming
//!   game recentering every frame) switch into raw-delta anchor mode and notify the
//!   session (`CURSOR_RECENTERING`) so the real pointer stays confined and hidden without
//!   fighting it.
//! - `ClipCursor` confines the copy's own cursor and publishes its normalized rect into
//!   `CursorChannel` (plus `HookMsg::CursorLock` fallback), confining the real mouse in
//!   the pane without hiding a visible hardware cursor.
//! - `SetCursor` / `ShowCursor` / `DefWindowProc`'s class cursor publish into
//!   `CursorChannel` and wake the compositor immediately (`WM_APP_CURSOR`), holding a
//!   short-lived `CopyIcon` ring so `DestroyCursor` cannot race cross-process copying.
//!
//! A copy alone (no input block) has the real cursor, and its calls go through.
//!
//! ## Lock Discipline
//! `CursorState` owns two mutexes (`publish_lock` and `own`):
//! - **Strict lock order: `publish_lock` before `own`**: `publish_own` acquires
//!   `publish_lock` and then snapshots `own`. Callers must always release `own` before
//!   calling `publish_own` or `publish_bitmap_data`; never acquire `publish_lock` while
//!   holding `own`, and never invoke GDI/Win32 bitmap capture (`capture_cursor_bitmap`) or
//!   `DestroyIcon` while holding either lock.
//! - **Lock-free hot paths**: `locked`, `hidden`, `last_shape_raw`,
//!   `last_shape_destroy_gen`, `destroy_gen`, `recentering`, and `log_once` use relaxed
//!   atomics so `cursor_suppressed()`, `on_forwarded_mouse_move()`, `SetCursor` shape
//!   deduplication, and `DestroyCursor`/`DestroyIcon` run without taking locks.
//! - **Thread-local guards**: `SYNTH_SETCURSOR_HIT` and `IN_OWN_DESTROY`.

mod bitmap;
mod hooks;
#[cfg(test)]
mod tests;

use bitmap::{capture_cursor_bitmap, publish_bitmap, publish_bitmap_data};
pub(super) use hooks::hook;
use hooks::record_cursor_shape;
#[cfg(test)]
use hooks::{apply_virtual_cursor_info, should_convert_physical_cursor_pos, step_show_count};

use peerparty_base::sync::traced;
use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use peerparty_protocol::input_shm::{
    CURSOR_CLIPPED, CURSOR_HAS_CLIP_RECT, CURSOR_HAS_SHAPE, CURSOR_HIDDEN_SHAPE,
    CURSOR_HIDDEN_SHOW, CURSOR_RECENTERING, CursorFeedback, InputSnapshot, PaneProjection,
    WM_APP_CURSOR,
};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CopyIcon, DestroyIcon, GetClientRect, HICON, IDC_ARROW, LoadCursorW, PostMessageW,
};

use super::{Policy, arm_detour, module, policy, proc_addr, shm};
use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

type SetCursorPosFn = unsafe extern "system" fn(i32, i32) -> i32;
type ClipCursorFn = unsafe extern "system" fn(*const RECT) -> i32;
type GetClipCursorFn = unsafe extern "system" fn(*mut RECT) -> i32;
type GetMessagePosFn = unsafe extern "system" fn() -> u32;
type GetPhysicalCursorPosFn = unsafe extern "system" fn(*mut POINT) -> i32;
type GetCursorInfoFn = unsafe extern "system" fn(*mut CursorInfo) -> i32;
type ShowCursorFn = unsafe extern "system" fn(i32) -> i32;
type SetCursorFn = unsafe extern "system" fn(isize) -> isize;
type DestroyCursorFn = unsafe extern "system" fn(isize) -> i32;
type SetThreadDpiCtxFn = unsafe extern "system" fn(isize) -> isize;
type LogicalToPhysicalPointFn = unsafe extern "system" fn(HWND, *mut POINT) -> i32;

struct CursorDetours {
    set_pos: DetourSlot<SetCursorPosFn>,
    clip: DetourSlot<ClipCursorFn>,
    get_clip: DetourSlot<GetClipCursorFn>,
    message_pos: DetourSlot<GetMessagePosFn>,
    physical_pos: DetourSlot<GetPhysicalCursorPosFn>,
    cursor_info: DetourSlot<GetCursorInfoFn>,
    show_cursor: DetourSlot<ShowCursorFn>,
    set_cursor: DetourSlot<SetCursorFn>,
    destroy_cursor: DetourSlot<DestroyCursorFn>,
    destroy_icon: DetourSlot<DestroyCursorFn>,
    set_thread_dpi_ctx: OnceLock<Option<SetThreadDpiCtxFn>>,
    logical_to_physical: OnceLock<Option<LogicalToPhysicalPointFn>>,
}

impl CursorDetours {
    const fn new() -> Self {
        Self {
            set_pos: DetourSlot::new(),
            clip: DetourSlot::new(),
            get_clip: DetourSlot::new(),
            message_pos: DetourSlot::new(),
            physical_pos: DetourSlot::new(),
            cursor_info: DetourSlot::new(),
            show_cursor: DetourSlot::new(),
            set_cursor: DetourSlot::new(),
            destroy_cursor: DetourSlot::new(),
            destroy_icon: DetourSlot::new(),
            set_thread_dpi_ctx: OnceLock::new(),
            logical_to_physical: OnceLock::new(),
        }
    }
}

static DETOURS: CursorDetours = CursorDetours::new();

/// Win32 `CURSORINFO`.
#[repr(C)]
pub(super) struct CursorInfo {
    size: u32,
    flags: u32,
    cursor: isize,
    pos: POINT,
}

const CURSOR_SHOWING: u32 = 0x0000_0001;

/// How long after the game last recentered its cursor it still reads raw motion from the
/// anchor before returning to live pointer coordinates.
const HELD_FOR: Duration = Duration::from_millis(500);
/// Synchronous `SetCursorPos` bursts shorter than this (e.g. SDL3's `WIN_SetCursorPos`
/// issuing 3 back-to-back calls for a single warp) preserve the current recentering state
/// instead of falsely entering recentering mouselook.
const RECENTER_MIN_GAP: Duration = Duration::from_millis(2);
/// Two `SetCursorPos` calls at least `RECENTER_MIN_GAP` and less than this apart indicate
/// a recentering mouselook loop rather than a one-shot menu warp.
const RECENTER_WINDOW: Duration = Duration::from_millis(250);

/// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
const DPI_PER_MONITOR_V2: isize = -4;

/// Where the game last put its cursor during recentering (`SetCursorPos`), and the
/// session mouse's motion totals then (None until the copy next has the mouse).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Anchor {
    pub x: i32,
    pub y: i32,
    pub base: Option<(i32, i32)>,
    pub at: Instant,
}

/// The game's own cursor state: recentering anchor, clip, `ShowCursor` display count,
/// last `SetCursor` shape and short-lived `CopyIcon` copies kept alive for the host.
#[derive(Clone, Copy, Default)]
pub(super) struct Own {
    pub anchor: Option<Anchor>,
    pub last_set: Option<Instant>,
    pub recentering: bool,
    pub pointer_lock: bool,
    pub clip: Option<RECT>,
    pub clip_norm: Option<[f32; 4]>,
    pub show_count: i32,
    pub has_shape: bool,
    pub shape_handle: u64,
    pub hidden_shape: bool,
    pub shape_gen: u32,
    pub held_copies: [isize; 2],
    pub held_next: usize,
}

/// One-shot and bounded diagnostic log guards for cursor hooks.
struct CursorLogOnce {
    shifted_clip: AtomicBool,
    show_cursor: AtomicBool,
    set_cursor_count: AtomicUsize,
}

impl CursorLogOnce {
    const fn new() -> Self {
        Self {
            shifted_clip: AtomicBool::new(false),
            show_cursor: AtomicBool::new(false),
            set_cursor_count: AtomicUsize::new(0),
        }
    }
}

/// Consolidated process-global cursor state: virtual cursor model (`own`), seqlock
/// publication serializer (`publish_lock`), lock-free hot-path flags, and log guards.
struct CursorState {
    /// Serializes single-writer seqlock writes to `CursorChannel` and `CursorBitmapSlot`
    /// across the window and render/input threads, tracking the highest published `shape_gen`.
    publish_lock: traced::Mutex<u32>,
    own: traced::Mutex<Own>,
    /// The session was told the cursor is locked (`HookMsg::CursorLock`, pipe fallback).
    locked: AtomicBool,
    /// The session was told the cursor is hidden (`HookMsg::CursorHide`, pipe fallback).
    hidden: AtomicBool,
    /// Fast-path deduplication for `SetCursor` / `observe_thread_cursor`.
    last_shape_raw: AtomicUsize,
    last_shape_destroy_gen: AtomicU32,
    /// Bumped whenever the game destroys a cursor/icon so reused handle values are noticed.
    destroy_gen: AtomicU32,
    /// Whether the game is currently in recentering mouselook mode (fast lock-free check).
    recentering: AtomicBool,
    /// Whether the game currently holds a 1x1 `ClipCursor` pointer lock (fast lock-free check).
    pointer_lock: AtomicBool,
    log_once: CursorLogOnce,
}

impl CursorState {
    const fn new() -> Self {
        Self {
            publish_lock: traced::Mutex::new("input.cursor.publish_lock", 0),
            own: traced::Mutex::new(
                "input.cursor.own",
                Own {
                    anchor: None,
                    last_set: None,
                    recentering: false,
                    pointer_lock: false,
                    clip: None,
                    clip_norm: None,
                    show_count: 0,
                    has_shape: false,
                    shape_handle: 0,
                    hidden_shape: false,
                    shape_gen: 0,
                    held_copies: [0; 2],
                    held_next: 0,
                },
            ),
            locked: AtomicBool::new(false),
            hidden: AtomicBool::new(false),
            last_shape_raw: AtomicUsize::new(usize::MAX),
            last_shape_destroy_gen: AtomicU32::new(0),
            destroy_gen: AtomicU32::new(0),
            recentering: AtomicBool::new(false),
            pointer_lock: AtomicBool::new(false),
            log_once: CursorLogOnce::new(),
        }
    }
}

static STATE: CursorState = CursorState::new();

thread_local! {
    /// Set inside `set_cursor` so `focus_proc` knows whether synthetic `WM_SETCURSOR`
    /// already called `SetCursor` directly.
    static SYNTH_SETCURSOR_HIT: Cell<bool> = const { Cell::new(false) };
    /// Guard so our own `DestroyIcon` on evicted `held_copies` doesn't bump `STATE.destroy_gen`.
    static IN_OWN_DESTROY: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f` with Per-Monitor V2 DPI awareness on this thread so `GetCursorPos` /
/// `SetCursorPos` operate in physical monitor pixels matching `PaneProjection::dest_*`,
/// even in DPI-unaware games.
fn with_per_monitor_v2<T>(f: impl FnOnce() -> T) -> T {
    let set = *DETOURS.set_thread_dpi_ctx.get_or_init(|| {
        let m = module("user32.dll")?;
        let a = proc_addr(m, c"SetThreadDpiAwarenessContext".as_ptr().cast())?;
        // SAFETY: `SetThreadDpiAwarenessContext` matches `SetThreadDpiCtxFn`.
        Some(unsafe { std::mem::transmute::<usize, SetThreadDpiCtxFn>(a) })
    });
    // SAFETY: `DPI_PER_MONITOR_V2` is a valid Win32 `DPI_AWARENESS_CONTEXT` handle constant.
    let prev = set.map_or(0, |s| unsafe { s(DPI_PER_MONITOR_V2) });
    let out = f();
    if let Some(s) = set
        && prev != 0
    {
        // SAFETY: Restoring the previous `DPI_AWARENESS_CONTEXT` returned by the same API.
        unsafe { s(prev) };
    }
    out
}

/// Pure helper: whether a `SetCursorPos` at `now` is part of a continuous recentering
/// loop rather than a one-shot warp or synchronous multi-call burst.
#[cfg(test)]
pub(super) fn is_recentering_call(prev_set: Option<Instant>, now: Instant) -> bool {
    prev_set.is_some_and(|t| {
        let dt = now.saturating_duration_since(t);
        dt >= RECENTER_MIN_GAP && dt < RECENTER_WINDOW
    })
}

/// Pure helper: classifies a `SetCursorPos` call at `now`, returning `(recenter, update_last_set)`.
/// Synchronous bursts (`dt < RECENTER_MIN_GAP`, such as SDL3's 3-call `WIN_SetCursorPos`)
/// preserve `was_recentering` without advancing `last_set`.
pub(super) fn classify_set_cursor_pos(
    prev_set: Option<Instant>,
    was_recentering: bool,
    now: Instant,
) -> (bool, bool) {
    match prev_set {
        Some(t) => {
            let dt = now.saturating_duration_since(t);
            if dt < RECENTER_MIN_GAP {
                (was_recentering, false)
            } else {
                (dt < RECENTER_WINDOW, true)
            }
        }
        None => (false, true),
    }
}

/// Pure helper: clamps `(x, y)` inside `clip` (Win32 clip right/bottom are exclusive).
fn clamp_clip((x, y): (i32, i32), clip: Option<RECT>) -> (i32, i32) {
    match clip {
        Some(r) => (
            x.clamp(r.left, (r.right - 1).max(r.left)),
            y.clamp(r.top, (r.bottom - 1).max(r.top)),
        ),
        None => (x, y),
    }
}

/// Pure helper: the copy's cursor from snapshot `snap` (the copy has the mouse:
/// `snap.mouse.active`), an optional live-projected screen position `live`, and its own
/// state at `now`. Moved by raw mouse deltas only while actively recentering; otherwise
/// uses the live hardware pointer projection (or the snapshot's cursor fallback), inside
/// any `ClipCursor` rect either way. Returns `(pos, recentering_expired)`.
pub(super) fn position_with_live(
    snap: &InputSnapshot,
    live: Option<(i32, i32)>,
    own: &mut Own,
    now: Instant,
) -> ((i32, i32), bool) {
    let mut expired = false;
    let totals = (snap.mouse.delta_x, snap.mouse.delta_y);
    let pos = if own.recentering {
        match own.anchor.as_mut() {
            Some(a) if now.saturating_duration_since(a.at) < HELD_FOR => {
                let (bx, by) = *a.base.get_or_insert(totals);
                (
                    a.x.saturating_add(totals.0.wrapping_sub(bx)),
                    a.y.saturating_add(totals.1.wrapping_sub(by)),
                )
            }
            _ => {
                own.recentering = false;
                own.anchor = None;
                expired = true;
                live.unwrap_or((snap.mouse.cursor_x, snap.mouse.cursor_y))
            }
        }
    } else {
        live.unwrap_or((snap.mouse.cursor_x, snap.mouse.cursor_y))
    };
    (clamp_clip(pos, own.clip), expired)
}

/// Pure helper for tests: `position_with_live` with no live OS pointer.
#[cfg(test)]
pub(super) fn position(snap: &InputSnapshot, own: &mut Own, now: Instant) -> (i32, i32) {
    position_with_live(snap, None, own, now).0
}

/// Projects the real OS hardware pointer directly into `hwnd`'s client pixels in-process.
fn live_client_pos(pane: &PaneProjection, hwnd: HWND) -> Option<(i32, i32)> {
    if hwnd.is_null() || !pane.live_os() {
        return None;
    }
    let mut phys = POINT { x: 0, y: 0 };
    if with_per_monitor_v2(|| super::real_cursor_pos(&mut phys)) == 0 {
        return None;
    }
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `hwnd` is non-null and `rc` is a valid writable `RECT`.
    if unsafe { GetClientRect(hwnd, &mut rc) } == 0 {
        return None;
    }
    let (cw, ch) = (
        (rc.right - rc.left).max(0) as u32,
        (rc.bottom - rc.top).max(0) as u32,
    );
    pane.project_to_client(phys.x, phys.y, cw, ch)
}

/// Projects the real OS hardware pointer directly into the game window's screen coords
/// (in the game's own DPI context).
fn live_screen_pos(pane: &PaneProjection) -> Option<(i32, i32)> {
    let hwnd = crate::window::game_window() as HWND;
    let (gx, gy) = live_client_pos(pane, hwnd)?;
    let mut pt = POINT { x: gx, y: gy };
    // SAFETY: `live_client_pos` confirmed `hwnd` is non-null; `pt` is writable.
    unsafe { ClientToScreen(hwnd, &mut pt) };
    Some((pt.x, pt.y))
}

/// Builds the `CursorFeedback` value from `own` and publishes it into `CursorChannel`,
/// then wakes the compositor window immediately via `WM_APP_CURSOR`.
fn publish_own(_own: &Own) {
    let Some(ch) = shm::cursor_channel() else {
        return;
    };
    let mut last_gen = super::lock_state(&STATE.publish_lock, "cursor::publish_lock");
    let own = *crate::sys::lock(&STATE.own);
    if own.shape_gen.wrapping_sub(*last_gen) > u32::MAX / 2 {
        return;
    }
    *last_gen = own.shape_gen;
    let mut flags = 0u32;
    if own.has_shape {
        flags |= CURSOR_HAS_SHAPE;
    }
    if own.show_count < 0 {
        flags |= CURSOR_HIDDEN_SHOW;
    }
    if own.hidden_shape {
        flags |= CURSOR_HIDDEN_SHAPE;
    }
    if own.clip.is_some() {
        flags |= CURSOR_CLIPPED;
    }
    if own.recentering || own.pointer_lock {
        flags |= CURSOR_RECENTERING;
    }
    let clip_bits = match own.clip_norm {
        Some(r) => {
            flags |= CURSOR_HAS_CLIP_RECT;
            r.map(f32::to_bits)
        }
        None => [0; 4],
    };
    let fb = CursorFeedback {
        seq: 0,
        handle: own.shape_handle,
        flags,
        clip_bits,
    };
    ch.publish_feedback(&fb, own.shape_gen);
    let comp = shm::compositor_hwnd();
    if comp != 0 {
        // SAFETY: `PostMessageW` safely handles invalid/stale HWNDs by returning 0.
        unsafe { PostMessageW(comp as usize as HWND, WM_APP_CURSOR, 0, 0) };
    }
}

/// Flushes any cursor state captured before `shm::attach` finished.
pub(super) fn on_shm_attached() {
    let own = *crate::sys::lock(&STATE.own);
    if own.has_shape
        || own.show_count < 0
        || own.clip.is_some()
        || own.recentering
        || own.pointer_lock
    {
        if own.has_shape {
            publish_bitmap(own.shape_handle as usize as isize, own.shape_gen);
        }
        publish_own(&own);
    }
}

/// The copy's cursor now, for `GetCursorPos` (the copy has the mouse).
pub(super) fn now(snap: &InputSnapshot) -> (i32, i32) {
    // In virtual-cursor mode (multi-mouse), `snap.mouse.(cursor_x, cursor_y)` holds
    // zero-age client coordinates written lock-free by the dedicated Raw Input thread.
    // Otherwise project the live OS hardware pointer directly in-process.
    let live = if !STATE.recentering.load(Ordering::Relaxed) {
        if snap.mouse.virtual_cursor {
            let hwnd = crate::window::game_window() as HWND;
            if !hwnd.is_null() {
                let mut pt = POINT {
                    x: snap.mouse.cursor_x,
                    y: snap.mouse.cursor_y,
                };
                // SAFETY: `hwnd` is non-null and `pt` is a valid writable `POINT`.
                unsafe { ClientToScreen(hwnd, &mut pt) };
                Some((pt.x, pt.y))
            } else {
                Some((snap.mouse.cursor_x, snap.mouse.cursor_y))
            }
        } else if snap.pane.live_os() {
            live_screen_pos(&snap.pane)
        } else {
            None
        }
    } else {
        None
    };
    let mut guard = crate::sys::lock(&STATE.own);
    let (mut pos, expired) = position_with_live(snap, live, &mut guard, Instant::now());
    let use_virtual = snap.mouse.virtual_cursor && live.is_none() && !guard.recentering;
    let clip = guard.clip;
    let expired_copy = expired.then(|| {
        STATE.recentering.store(false, Ordering::Relaxed);
        *guard
    });
    drop(guard);
    if use_virtual {
        let hwnd = crate::window::game_window() as HWND;
        let raw = if !hwnd.is_null() {
            let mut pt = POINT {
                x: snap.mouse.cursor_x,
                y: snap.mouse.cursor_y,
            };
            // SAFETY: `hwnd` is non-null and `pt` is a valid writable `POINT`.
            unsafe { ClientToScreen(hwnd, &mut pt) };
            (pt.x, pt.y)
        } else {
            (snap.mouse.cursor_x, snap.mouse.cursor_y)
        };
        pos = clamp_clip(raw, clip);
    }
    if let Some(copy) = expired_copy {
        publish_own(&copy);
    }
    pos
}

/// Lock-free check: true while the game is actively recentering its cursor (`SetCursorPos`
/// mouselook loop) or hiding it (`ShowCursor(FALSE)`). Used to skip redundant synchronous
/// `WM_SETCURSOR` synthesis on `WM_MOUSEMOVE` during 3D camera aim.
pub fn cursor_suppressed() -> bool {
    STATE.recentering.load(Ordering::Relaxed)
        || STATE.pointer_lock.load(Ordering::Relaxed)
        || STATE.hidden.load(Ordering::Relaxed)
}

/// Clears the latched raw-delta baseline on an active recentering anchor without exiting
/// recentering mode, so mouse motion accumulated while the overlay is open or another
/// pane has focus cannot cause a camera jump when focus returns.
pub(super) fn reset_anchor_base() {
    if !STATE.recentering.load(Ordering::Relaxed) {
        return;
    }
    let mut own = crate::sys::lock(&STATE.own);
    if let Some(a) = own.anchor.as_mut() {
        a.base = None;
    }
}

/// Packs signed client `(x, y)` coordinates into a `WM_MOUSEMOVE` `lParam`, clamping to
/// `i16` bounds so out-of-range coordinates never wrap.
pub(super) fn pack_mouse_lparam(x: i32, y: i32) -> isize {
    let cx = x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16 as u16 as u32;
    let cy = y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16 as u16 as u32;
    (cx | (cy << 16)) as isize
}

/// Pure helper: computes the anchor-relative screen position for a forwarded `WM_MOUSEMOVE`
/// while `own.recentering` is active. Returns `(Some(screen_pos), false)` when recentering
/// is active, `(None, true)` when recentering just expired (clearing `own.recentering`),
/// or `(None, false)` when not recentering.
pub(super) fn recentered_move_screen_pos(
    snap: &InputSnapshot,
    own: &mut Own,
    now: Instant,
) -> (Option<(i32, i32)>, bool) {
    if !own.recentering {
        return (None, false);
    }
    let (pos, expired) = position_with_live(snap, None, own, now);
    if expired {
        (None, true)
    } else {
        (Some(pos), false)
    }
}

/// Called from `window.rs` `focus_proc` when a forwarded `WM_MOUSEMOVE` arrives:
/// acknowledges the coalesced move in `CursorChannel` and substitutes the anchor-relative
/// position while recentering (`SetCursorPos` mouselook loops) or the live-projected
/// hardware / virtual cursor position otherwise so the game always sees zero-age coords.
pub fn on_forwarded_mouse_move(hwnd: isize, lparam: isize) -> isize {
    let ch = shm::cursor_channel();
    let seq = ch.map(|c| c.ack_latest_move());
    if !ours() {
        return lparam;
    }
    let Policy::Virtual(snap) = policy() else {
        reset_anchor_base();
        return lparam;
    };
    if !snap.mouse.active {
        reset_anchor_base();
        return lparam;
    }
    let h = hwnd as HWND;
    if STATE.recentering.load(Ordering::Relaxed) {
        let (screen_pos, expired_copy) = {
            let mut guard = crate::sys::lock(&STATE.own);
            let (pos, expired) = recentered_move_screen_pos(&snap, &mut guard, Instant::now());
            let expired_copy = expired.then(|| {
                STATE.recentering.store(false, Ordering::Relaxed);
                *guard
            });
            (pos, expired_copy)
        };
        if let Some(copy) = expired_copy {
            publish_own(&copy);
        }
        if let Some((sx, sy)) = screen_pos {
            if !h.is_null() {
                let mut pt = POINT { x: sx, y: sy };
                // SAFETY: `h` is non-null and `pt` is a valid writable `POINT`.
                if unsafe { ScreenToClient(h, &mut pt) } != 0 {
                    super::remember_cursor(sx, sy);
                    return pack_mouse_lparam(pt.x, pt.y);
                }
            }
            return lparam;
        }
    }
    if snap.mouse.virtual_cursor {
        let (gx, gy) = (snap.mouse.cursor_x, snap.mouse.cursor_y);
        let mut pt = POINT { x: gx, y: gy };
        // SAFETY: `ClientToScreen` safely returns 0 if `h` is null or invalid; `pt` is writable.
        unsafe { ClientToScreen(h, &mut pt) };
        super::remember_cursor(pt.x, pt.y);
        return pack_mouse_lparam(gx, gy);
    }
    if !snap.pane.live_os() {
        let gx = (lparam & 0xffff) as i16 as i32;
        let gy = ((lparam >> 16) & 0xffff) as i16 as i32;
        let mut pt = POINT { x: gx, y: gy };
        // SAFETY: `ClientToScreen` safely returns 0 if `h` is null or invalid; `pt` is writable.
        unsafe { ClientToScreen(h, &mut pt) };
        super::remember_cursor(pt.x, pt.y);
        return lparam;
    }
    let mut pos = live_client_pos(&snap.pane, h);
    // If another move arrived concurrently right after our ack, ack again and re-read
    // once so the final stop position can never be missed.
    if let (Some(c), Some(s)) = (ch, seq)
        && c.move_seq.load(Ordering::SeqCst) != s
    {
        c.ack_latest_move();
        if let Some(newer) = live_client_pos(&snap.pane, h) {
            pos = Some(newer);
        }
    }
    if let Some((gx, gy)) = pos {
        let mut pt = POINT { x: gx, y: gy };
        // SAFETY: `live_client_pos` confirmed `h` is non-null; `pt` is writable.
        unsafe { ClientToScreen(h, &mut pt) };
        super::remember_cursor(pt.x, pt.y);
        return ((gx as u16 as u32) | ((gy as u16 as u32) << 16)) as isize;
    }
    lparam
}

/// Brackets `focus_proc`'s synthetic `WM_SETCURSOR` dispatch so it knows whether the
/// game's own handler called `SetCursor` directly.
pub fn begin_synth_setcursor() {
    SYNTH_SETCURSOR_HIT.with(|f| f.set(false));
}

/// Ends a synthetic `WM_SETCURSOR` bracket and returns whether `SetCursor` was called.
pub fn end_synth_setcursor() -> bool {
    SYNTH_SETCURSOR_HIT.with(|f| f.replace(false))
}

/// Observes the thread's cursor after synthetic `WM_SETCURSOR` (catches `WNDCLASS.hCursor`
/// and `SetClassLongPtr(GCLP_HCURSOR)` set inside `DefWindowProc` via `NtUserSetCursor`).
pub fn observe_thread_cursor(cursor: isize) {
    if ours() && cursor != 0 {
        record_cursor_shape(cursor);
    }
}

/// Whether this copy's cursor calls are answered for it (a split-screen copy).
fn ours() -> bool {
    shm::attached()
}

/// Pure helper: normalizes a rect `r` relative to `client` (both in the same coordinate
/// space) into `0.0..=1.0` pane coordinates.
pub(super) fn normalize_clip_in_client(r: RECT, client: RECT) -> Option<[f32; 4]> {
    let cw = (client.right - client.left) as f32;
    let ch = (client.bottom - client.top) as f32;
    if cw <= 1.0 || ch <= 1.0 {
        return None;
    }
    Some([
        ((r.left - client.left) as f32 / cw).clamp(0.0, 1.0),
        ((r.top - client.top) as f32 / ch).clamp(0.0, 1.0),
        ((r.right - client.left) as f32 / cw).clamp(0.0, 1.0),
        ((r.bottom - client.top) as f32 / ch).clamp(0.0, 1.0),
    ])
}

/// Normalizes a screen `RECT` against the game window's client rect (`0.0..=1.0`).
fn normalize_clip(r: RECT) -> Option<[f32; 4]> {
    let hwnd = crate::window::game_window() as HWND;
    if hwnd.is_null() {
        return None;
    }
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `hwnd` is non-null and `rc` is a valid writable `RECT`.
    if unsafe { GetClientRect(hwnd, &mut rc) } == 0 {
        return None;
    }
    let mut tl = POINT {
        x: r.left,
        y: r.top,
    };
    let mut br = POINT {
        x: r.right,
        y: r.bottom,
    };
    // SAFETY: `hwnd` is non-null and `tl`/`br` are valid writable `POINT`s.
    unsafe {
        ScreenToClient(hwnd, &mut tl);
        ScreenToClient(hwnd, &mut br);
    }
    normalize_clip_in_client(
        RECT {
            left: tl.x,
            top: tl.y,
            right: br.x,
            bottom: br.y,
        },
        rc,
    )
}

/// Pure helper: whether `c` is a 1x1 (or degenerate 0-area) pointer-lock clip rect,
/// as used by toolkits like `winit` (`CursorGrabMode::Locked`) to pin the OS cursor
/// to a single pixel while reading Raw Input deltas.
pub(super) fn is_pointer_lock_clip(c: RECT) -> bool {
    let w = c.right.saturating_sub(c.left);
    let h = c.bottom.saturating_sub(c.top);
    (0..=1).contains(&w) && (0..=1).contains(&h)
}

/// Pure helper: a `ClipCursor` rect wholly off window client area `client` (screen
/// coordinates) but its size is the client area's own: the game confines the cursor to
/// its window as it thinks it is placed (its window kept in a pane elsewhere), so it's
/// taken as the window where it is. Any other rect is as the game gave it.
pub(super) fn shifted_clip(c: RECT, client: RECT) -> Option<RECT> {
    let off = c.right <= client.left
        || c.left >= client.right
        || c.bottom <= client.top
        || c.top >= client.bottom;
    let same = ((c.right - c.left) - (client.right - client.left)).abs() <= 2
        && ((c.bottom - c.top) - (client.bottom - client.top)).abs() <= 2;
    if !off || !same || client.right - client.left <= 1 || client.bottom - client.top <= 1 {
        return None;
    }
    let (dx, dy) = (client.left - c.left, client.top - c.top);
    Some(RECT {
        left: c.left + dx,
        top: c.top + dy,
        right: c.right + dx,
        bottom: c.bottom + dy,
    })
}

/// Pure helper: fits a `ClipCursor` rect against `client` (screen coordinates), returning
/// `(fitted_rect, is_pointer_lock, was_repositioned)`.
///
/// - 1x1 (or 0-area) pointer-lock rects are flagged with `is_pointer_lock = true`. If the
///   lock point lies outside `client` (e.g. derived from `OFF_WINDOW = (-32000, -32000)`
///   on an unentered pane), it is anchored to `client`'s center rather than clamping to
///   the top-left corner `(0, 0)`.
/// - Larger rects wholly off `client` with matching dimensions are shifted onto `client`
///   via `shifted_clip`.
pub(super) fn fit_clip_rect(c: RECT, client: RECT) -> (RECT, bool, bool) {
    if is_pointer_lock_clip(c) {
        let valid_client = client.right > client.left && client.bottom > client.top;
        let in_client = valid_client
            && c.left >= client.left
            && c.left < client.right
            && c.top >= client.top
            && c.top < client.bottom;
        if in_client || !valid_client {
            return (c, true, false);
        }
        let cx = client.left.saturating_add((client.right - client.left) / 2);
        let cy = client.top.saturating_add((client.bottom - client.top) / 2);
        return (
            RECT {
                left: cx,
                top: cy,
                right: cx.saturating_add(1),
                bottom: cy.saturating_add(1),
            },
            true,
            true,
        );
    }
    match shifted_clip(c, client) {
        Some(s) => (s, false, true),
        None => (c, false, false),
    }
}

/// Fits a `ClipCursor` rect against the game's window as it is now, returning
/// `(fitted_rect, is_pointer_lock)`.
fn fit_clip_to_window(c: RECT) -> (RECT, bool) {
    let hwnd = crate::window::game_window() as HWND;
    if hwnd.is_null() {
        return (c, is_pointer_lock_clip(c));
    }
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let mut tl = POINT { x: 0, y: 0 };
    // SAFETY: `hwnd` is non-null and `rc`/`tl` are valid writable out-parameters.
    if unsafe { GetClientRect(hwnd, &mut rc) == 0 || ClientToScreen(hwnd, &mut tl) == 0 } {
        return (c, is_pointer_lock_clip(c));
    }
    let client = RECT {
        left: tl.x,
        top: tl.y,
        right: tl.x + rc.right - rc.left,
        bottom: tl.y + rc.bottom - rc.top,
    };
    let (fitted, pointer_lock, repositioned) = fit_clip_rect(c, client);
    if repositioned && !STATE.log_once.shifted_clip.swap(true, Ordering::Relaxed) {
        if pointer_lock {
            log!(
                "input: the game locked its cursor to an off-window 1x1 rect ({}, {})-({}, {}): anchoring to pane center ({}, {})-({}, {})",
                c.left,
                c.top,
                c.right,
                c.bottom,
                fitted.left,
                fitted.top,
                fitted.right,
                fitted.bottom
            );
        } else {
            log!(
                "input: the game confines its cursor to ({}, {})-({}, {}), its window's size but off it (it's at ({}, {})-({}, {})): taken as its window",
                c.left,
                c.top,
                c.right,
                c.bottom,
                client.left,
                client.top,
                client.right,
                client.bottom
            );
        }
    }
    (fitted, pointer_lock)
}

/// Pure helper: whether a one-shot `SetCursorPos` warp should update `FastMouseBlock`
/// directly. Enabled in virtual-cursor mode and under Wine/Linux, where calling Wine's
/// real `SetCursorPos` causes X11 `XFixesHideCursor`/`ShowCursor` flicker and fails
/// silently under `winewayland.drv` when the Wine surface lacks pointer focus.
pub(super) fn should_update_fast_mouse_on_warp(virtual_cursor: bool, is_wine: bool) -> bool {
    virtual_cursor || is_wine
}

/// Pure helper: chooses the coordinate pair written to `FastMouseBlock::set_cursor` on a
/// one-shot `SetCursorPos(screen_x, screen_y)` warp.
///
/// - In virtual-cursor mode (`virtual_cursor == true`), `FastMouseBlock` stores
///   client-relative coordinates (which `cursor::now` converts back via `ClientToScreen`).
/// - In non-virtual-cursor mode (`virtual_cursor == false`, e.g. single-mouse Wine),
///   `FastMouseBlock` stores screen coordinates (matching the host's `cursor_screen` and
///   `position_with_live`), so `SetCursorPos`'s screen coordinates are written directly.
pub(super) fn fast_mouse_warp_coords(
    virtual_cursor: bool,
    screen_xy: (i32, i32),
    client_xy: Option<(i32, i32)>,
) -> Option<(i32, i32)> {
    if virtual_cursor {
        client_xy
    } else {
        Some(screen_xy)
    }
}

/// Pure helper: whether a one-shot `SetCursorPos` warp should inversely project to the
/// compositor's pane and call the real OS `SetCursorPos`. Disabled under Wine/Linux.
pub(super) fn should_call_real_set_cursor_pos(
    virtual_cursor: bool,
    live_os: bool,
    compositor_front: bool,
    is_wine: bool,
) -> bool {
    !virtual_cursor && !is_wine && live_os && compositor_front
}
