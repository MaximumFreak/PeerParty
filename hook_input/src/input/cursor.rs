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
        Some(unsafe { std::mem::transmute::<usize, SetThreadDpiCtxFn>(a) })
    });
    let prev = set.map_or(0, |s| unsafe { s(DPI_PER_MONITOR_V2) });
    let out = f();
    if let Some(s) = set
        && prev != 0
    {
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

/// Captures `HCURSOR`'s BGRA8 bitmap and hotspot in-process (handles both 32-bit ARGB /
/// color+mask cursors and 1-bit monochrome AND/XOR cursors, scaling down if > 64x64).
fn capture_cursor_bitmap(cursor: isize) -> Option<(u32, u32, i32, i32, Vec<u8>)> {
    use peerparty_protocol::input_shm::CURSOR_BITMAP_MAX_DIM;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    if cursor == 0 {
        return None;
    }
    let mut info: ICONINFO = unsafe { std::mem::zeroed() };
    if unsafe { GetIconInfo(cursor as HICON, &mut info) } == 0 {
        return None;
    }
    struct Guard(
        windows_sys::Win32::Graphics::Gdi::HBITMAP,
        windows_sys::Win32::Graphics::Gdi::HBITMAP,
    );
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                if !self.0.is_null() {
                    DeleteObject(self.0);
                }
                if !self.1.is_null() {
                    DeleteObject(self.1);
                }
            }
        }
    }
    let _g = Guard(info.hbmMask, info.hbmColor);
    let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
    if dc.is_null() {
        return None;
    }
    struct DcGuard(windows_sys::Win32::Graphics::Gdi::HDC);
    impl Drop for DcGuard {
        fn drop(&mut self) {
            unsafe { DeleteDC(self.0) };
        }
    }
    let _dcg = DcGuard(dc);

    let read_bgra =
        |hbm: windows_sys::Win32::Graphics::Gdi::HBITMAP, w: i32, h: i32| -> Option<Vec<u8>> {
            if hbm.is_null() || w <= 0 || h <= 0 || w > 512 || h > 512 {
                return None;
            }
            let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..unsafe { std::mem::zeroed() }
            };
            let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
            let lines = unsafe {
                GetDIBits(
                    dc,
                    hbm,
                    0,
                    h as u32,
                    buf.as_mut_ptr().cast(),
                    &mut bi,
                    DIB_RGB_COLORS,
                )
            };
            (lines > 0).then_some(buf)
        };

    let (raw_w, raw_h, mut pixels) = if !info.hbmColor.is_null() {
        let mut bm: BITMAP = unsafe { std::mem::zeroed() };
        if unsafe {
            GetObjectW(
                info.hbmColor,
                std::mem::size_of::<BITMAP>() as i32,
                (&mut bm as *mut BITMAP).cast(),
            )
        } == 0
        {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        let mut color = read_bgra(info.hbmColor, w, h)?;
        let has_alpha = color.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
        if !has_alpha {
            if let Some(mask) = read_bgra(info.hbmMask, w, h) {
                for (c, m) in color
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(mask.as_chunks::<4>().0)
                {
                    // In AND mask: 0 = opaque, 255 = transparent (unless XOR color is non-black).
                    c[3] = if m[0] == 0 || (c[0] | c[1] | c[2]) != 0 {
                        255
                    } else {
                        0
                    };
                }
            } else {
                for c in color.as_chunks_mut::<4>().0 {
                    c[3] = 255;
                }
            }
        }
        (w as u32, h as u32, color)
    } else if !info.hbmMask.is_null() {
        let mut bm: BITMAP = unsafe { std::mem::zeroed() };
        if unsafe {
            GetObjectW(
                info.hbmMask,
                std::mem::size_of::<BITMAP>() as i32,
                (&mut bm as *mut BITMAP).cast(),
            )
        } == 0
        {
            return None;
        }
        let w = bm.bmWidth;
        let full_h = bm.bmHeight.abs();
        let h = full_h / 2;
        if w <= 0 || h <= 0 {
            return None;
        }
        let mask = read_bgra(info.hbmMask, w, full_h)?;
        let half = (w as usize) * (h as usize) * 4;
        let (and_half, xor_half) = mask.split_at(half);
        let mut out = vec![0u8; half];
        for ((dst, a), x) in out
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(and_half.as_chunks::<4>().0)
            .zip(xor_half.as_chunks::<4>().0)
        {
            let and_bit = a[0] != 0;
            let xor_bit = x[0] != 0;
            *dst = match (and_bit, xor_bit) {
                (false, false) => [0, 0, 0, 255],
                (false, true) => [255, 255, 255, 255],
                (true, false) => [0, 0, 0, 0],
                (true, true) => [255, 255, 255, 255],
            };
        }
        (w as u32, h as u32, out)
    } else {
        return None;
    };

    let (mut w, mut h, mut hx, mut hy) = (raw_w, raw_h, info.xHotspot as i32, info.yHotspot as i32);
    let max_d = CURSOR_BITMAP_MAX_DIM as u32;
    if w > max_d || h > max_d {
        let scale = (max_d as f32 / w.max(h) as f32).min(1.0);
        let nw = ((w as f32 * scale).round() as u32).clamp(1, max_d);
        let nh = ((h as f32 * scale).round() as u32).clamp(1, max_d);
        let mut scaled = vec![0u8; (nw as usize) * (nh as usize) * 4];
        for y in 0..nh {
            let sy = ((y as u64 * h as u64) / nh as u64).min(h as u64 - 1) as usize;
            for x in 0..nw {
                let sx = ((x as u64 * w as u64) / nw as u64).min(w as u64 - 1) as usize;
                let src_off = (sy * w as usize + sx) * 4;
                let dst_off = (y as usize * nw as usize + x as usize) * 4;
                scaled[dst_off..dst_off + 4].copy_from_slice(&pixels[src_off..src_off + 4]);
            }
        }
        hx = ((hx as f32 * nw as f32 / w as f32).round() as i32).clamp(0, nw as i32 - 1);
        hy = ((hy as f32 * nh as f32 / h as f32).round() as i32).clamp(0, nh as i32 - 1);
        w = nw;
        h = nh;
        pixels = scaled;
    }
    Some((w, h, hx, hy, pixels))
}

/// Captures and publishes `cursor`'s bitmap into `CursorBitmapSlot` (or clears when 0).
fn publish_bitmap_data(bmp: Option<(u32, u32, i32, i32, Vec<u8>)>, shape_gen: u32) {
    let Some(slot) = shm::cursor_bitmap() else {
        return;
    };
    let mut last_gen = super::lock_state(&STATE.publish_lock, "cursor::publish_lock");
    if shape_gen.wrapping_sub(*last_gen) > u32::MAX / 2 {
        return;
    }
    *last_gen = shape_gen;
    if let Some((w, h, hx, hy, bgra)) = bmp {
        slot.publish(shape_gen, w, h, hx, hy, &bgra);
    } else {
        slot.clear(shape_gen);
    }
}

fn publish_bitmap(cursor: isize, shape_gen: u32) {
    let bmp = if cursor != 0 {
        capture_cursor_bitmap(cursor)
    } else {
        None
    };
    publish_bitmap_data(bmp, shape_gen);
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
        unsafe { ClientToScreen(h, &mut pt) };
        super::remember_cursor(pt.x, pt.y);
        return pack_mouse_lparam(gx, gy);
    }
    if !snap.pane.live_os() {
        let gx = (lparam & 0xffff) as i16 as i32;
        let gy = ((lparam >> 16) & 0xffff) as i16 as i32;
        let mut pt = POINT { x: gx, y: gy };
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

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_cursor_pos(x: i32, y: i32) -> i32 {
        if !ours() {
            return DETOURS.set_pos.call_or(0, |h| unsafe { h.call(x, y) });
        }
        let now = Instant::now();
        let snap = match policy() {
            Policy::Virtual(s) if s.mouse.active => Some(s),
            _ => None,
        };
        let (recenter, changed_recenter, first_recenter, copy_for_publish) = {
            let mut own = crate::sys::lock(&STATE.own);
            let was_recentering = own.recentering;
            let (recenter, update_last_set) =
                classify_set_cursor_pos(own.last_set, was_recentering, now);
            if update_last_set {
                own.last_set = Some(now);
            }
            let first = recenter && own.anchor.is_none();
            if recenter {
                own.recentering = true;
                let base = snap.map(|s| (s.mouse.delta_x, s.mouse.delta_y));
                own.anchor = Some(Anchor { x, y, base, at: now });
            } else {
                own.recentering = false;
                own.anchor = None;
            }
            STATE.recentering.store(own.recentering, Ordering::Relaxed);
            (recenter, was_recentering != own.recentering, first, *own)
        };
        super::remember_cursor(x, y);
        if changed_recenter {
            publish_own(&copy_for_publish);
        }
        if first_recenter {
            log!("input: the game recenters its cursor (SetCursorPos to ({x}, {y})): reading raw mouse deltas from there while it keeps recentering");
        }
        // One-shot warp (menu / UI): update `FastMouseBlock` in virtual-cursor mode (and
        // under Wine/Linux to avoid X11 hide/show flicker and Wayland focus-less no-ops),
        // or inversely map to the compositor's pane and move the real OS cursor on Windows.
        if !recenter
            && let Some(s) = snap
        {
            let hwnd = crate::window::game_window() as HWND;
            let is_wine = crate::sys::wine::is_wine();
            if should_update_fast_mouse_on_warp(s.mouse.virtual_cursor, is_wine) {
                let client_xy = if s.mouse.virtual_cursor && !hwnd.is_null() {
                    let mut pt = POINT { x, y };
                    (unsafe { ScreenToClient(hwnd, &mut pt) != 0 }).then_some((pt.x, pt.y))
                } else {
                    None
                };
                if let Some((fx, fy)) =
                    fast_mouse_warp_coords(s.mouse.virtual_cursor, (x, y), client_xy)
                    && let Some(fm) = shm::fast_mouse()
                {
                    fm.set_cursor(fx, fy);
                }
            } else if !hwnd.is_null()
                && should_call_real_set_cursor_pos(
                    s.mouse.virtual_cursor,
                    s.pane.live_os(),
                    s.pane.compositor_front(),
                    is_wine,
                )
            {
                let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                let mut pt = POINT { x, y };
                if unsafe { GetClientRect(hwnd, &mut rc) != 0 && ScreenToClient(hwnd, &mut pt) != 0 } {
                    let (cw, ch) = ((rc.right - rc.left).max(0) as u32, (rc.bottom - rc.top).max(0) as u32);
                    if let Some((sx, sy)) = s.pane.unproject_from_client(pt.x, pt.y, cw, ch)
                        && let Some(real) = DETOURS.set_pos.get()
                    {
                        with_per_monitor_v2(|| unsafe { real.call(sx, sy) });
                    }
                }
            }
        }
        1
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn clip_cursor(r: *const RECT) -> i32 {
        if !ours() {
            return DETOURS.clip.call_or(0, |h| unsafe { h.call(r) });
        }
        let (clip, pointer_lock) = match (!r.is_null()).then(|| unsafe { *r }).map(fit_clip_to_window) {
            Some((rect, lock)) => (Some(rect), lock),
            None => (None, false),
        };
        let clip_norm = clip.and_then(normalize_clip);
        let rect_eq = |a: Option<RECT>, b: Option<RECT>| match (a, b) {
            (Some(x), Some(y)) => x.left == y.left && x.top == y.top && x.right == y.right && x.bottom == y.bottom,
            (None, None) => true,
            _ => false,
        };
        let (changed, copy) = {
            let mut own = crate::sys::lock(&STATE.own);
            let changed = !rect_eq(own.clip, clip)
                || own.clip_norm != clip_norm
                || own.pointer_lock != pointer_lock;
            if changed {
                own.clip = clip;
                own.clip_norm = clip_norm;
                own.pointer_lock = pointer_lock;
            }
            STATE.pointer_lock.store(pointer_lock, Ordering::Relaxed);
            (changed, *own)
        };
        if pointer_lock
            && let Some(c) = clip
        {
            super::remember_cursor(c.left, c.top);
        }
        if changed {
            publish_own(&copy);
        }
        let on = clip.is_some();
        if STATE.locked.swap(on, Ordering::Relaxed) != on {
            match clip {
                Some(c) => log!("input: the game confined its cursor to ({}, {})-({}, {}): the session confines the mouse to its pane (visibility unchanged)", c.left, c.top, c.right, c.bottom),
                None => log!("input: the game let its cursor go"),
            }
            crate::ipc::send(peerparty_protocol::ipc::HookMsg::CursorLock { on });
        }
        1
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_clip_cursor(out: *mut RECT) -> i32 {
        if !ours() || out.is_null() {
            return DETOURS.get_clip.call_or(0, |h| unsafe { h.call(out) });
        }
        let clip = crate::sys::lock(&STATE.own).clip;
        // Unclipped, the whole of the screen the game is told it has.
        let r = clip.or_else(|| crate::window::virtual_size().map(|(w, h)| RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }));
        match r {
            Some(r) => {
                unsafe { *out = r };
                1
            }
            None => DETOURS.get_clip.call_or(0, |h| unsafe { h.call(out) }),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_message_pos() -> u32 {
        if ours() {
            let mut pt = POINT { x: 0, y: 0 };
            if unsafe { super::cursor_pos(&mut pt) } != 0 {
                return u32::from(pt.x as u16) | (u32::from(pt.y as u16) << 16);
            }
        }
        DETOURS.message_pos.call_or(0, |h| unsafe { h.call() })
    }
}

/// Converts `pt` from the calling thread's logical screen coordinates into physical
/// screen coordinates for `hwnd` (no-op for Per-Monitor V2 processes or when the Win8.1+
/// export is unavailable).
fn logical_to_physical_point(hwnd: HWND, pt: *mut POINT) {
    let conv = *DETOURS.logical_to_physical.get_or_init(|| {
        let m = module("user32.dll")?;
        let a = proc_addr(m, c"LogicalToPhysicalPointForPerMonitorDPI".as_ptr().cast())?;
        Some(unsafe { std::mem::transmute::<usize, LogicalToPhysicalPointFn>(a) })
    });
    if let Some(f) = conv {
        unsafe { f(hwnd, pt) };
    }
}

/// Pure helper: whether `get_physical_cursor_pos` should convert `pt` from the caller's
/// logical screen space to physical screen space. Skips failed calls, null HWNDs, and
/// `OFF_WINDOW` sentinels.
pub(super) fn should_convert_physical_cursor_pos(rc: i32, pt: (i32, i32), has_hwnd: bool) -> bool {
    rc != 0 && has_hwnd && pt != super::kbm::OFF_WINDOW
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_physical_cursor_pos(pt: *mut POINT) -> i32 {
        if ours() {
            let rc = unsafe { super::cursor_pos(pt) };
            if !pt.is_null() {
                let _err = LastErrorGuard::new();
                let p = unsafe { *pt };
                let hwnd = crate::window::game_window() as HWND;
                if should_convert_physical_cursor_pos(rc, (p.x, p.y), !hwnd.is_null()) {
                    logical_to_physical_point(hwnd, pt);
                }
            }
            return rc;
        }
        DETOURS.physical_pos.call_or(0, |h| unsafe { h.call(pt) })
    }
}

/// Pure helper: patches `CURSORINFO::{flags, hCursor}` with this copy's virtual
/// `ShowCursor` / `SetCursor` state so host or other-pane cursor visibility never leaks
/// through `GetCursorInfo`.
pub(super) fn apply_virtual_cursor_info(
    flags: u32,
    cursor: isize,
    default_cursor: isize,
    show_count: i32,
    has_shape: bool,
    hidden_shape: bool,
    shape_handle: u64,
) -> (u32, isize) {
    if show_count < 0 || (has_shape && hidden_shape) {
        let next_cursor = if has_shape && hidden_shape {
            0
        } else if has_shape && shape_handle != 0 {
            shape_handle as usize as isize
        } else {
            cursor
        };
        (flags & !CURSOR_SHOWING, next_cursor)
    } else {
        let next_cursor = if has_shape && shape_handle != 0 {
            shape_handle as usize as isize
        } else if cursor != 0 {
            cursor
        } else {
            default_cursor
        };
        (flags | CURSOR_SHOWING, next_cursor)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_cursor_info(ci: *mut CursorInfo) -> i32 {
        let rc = DETOURS.cursor_info.call_or(0, |h| unsafe { h.call(ci) });
        if rc != 0 && ours() && !ci.is_null() {
            let _err = LastErrorGuard::new();
            let mut pt = POINT { x: 0, y: 0 };
            if unsafe { super::cursor_pos(&mut pt) } != 0 {
                unsafe { (*ci).pos = pt };
            }
            let (show_count, has_shape, hidden_shape, shape_handle) = {
                let own = crate::sys::lock(&STATE.own);
                (
                    own.show_count,
                    own.has_shape,
                    own.hidden_shape,
                    own.shape_handle,
                )
            };
            let os_flags = unsafe { (*ci).flags };
            let os_cursor = unsafe { (*ci).cursor };
            let default_cursor = if os_cursor == 0
                && show_count >= 0
                && (!has_shape || (!hidden_shape && shape_handle == 0))
            {
                unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) as isize }
            } else {
                0
            };
            let (flags, cursor) = apply_virtual_cursor_info(
                os_flags,
                os_cursor,
                default_cursor,
                show_count,
                has_shape,
                hidden_shape,
                shape_handle,
            );
            unsafe {
                (*ci).flags = flags;
                (*ci).cursor = cursor;
            }
        }
        rc
    }
}

/// Pure helper: steps a copy's virtual `ShowCursor` display count (`show != 0` adds 1,
/// else subtracts 1) and returns `(new_count, hidden)`.
pub(super) fn step_show_count(count: &mut i32, show: bool) -> (i32, bool) {
    *count = if show {
        count.saturating_add(1)
    } else {
        count.saturating_sub(1)
    };
    (*count, *count < 0)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn show_cursor(show: i32) -> i32 {
        if !ours() {
            return DETOURS.show_cursor.call_or(0, |h| unsafe { h.call(show) });
        }
        let (count, hidden, copy) = {
            let mut own = crate::sys::lock(&STATE.own);
            let (count, hidden) = step_show_count(&mut own.show_count, show != 0);
            (count, hidden, *own)
        };
        if STATE.hidden.swap(hidden, Ordering::Relaxed) != hidden {
            if !STATE.log_once.show_cursor.swap(true, Ordering::Relaxed) {
                log!("input: the game hides its cursor (ShowCursor): its own display count stays separate, and the session hides the pointer while its pane has focus");
            }
            publish_own(&copy);
            crate::ipc::send(peerparty_protocol::ipc::HookMsg::CursorHide { hidden });
        }
        count
    }
}

fn record_cursor_shape(cursor: isize) {
    let dgen = STATE.destroy_gen.load(Ordering::Relaxed);
    if STATE.last_shape_raw.load(Ordering::Relaxed) == cursor as usize
        && STATE.last_shape_destroy_gen.load(Ordering::Relaxed) == dgen
    {
        return;
    }
    let held = if cursor == 0 {
        0isize
    } else {
        // Keep an owned copy alive in this process so a subsequent `DestroyCursor` by
        // the game cannot invalidate the handle before the compositor copies it.
        let dup = unsafe { CopyIcon(cursor as HICON) } as isize;
        if dup != 0 { dup } else { cursor }
    };
    // Snapshot `ours()` once so a concurrent `shm::attach` cannot skip capture and then
    // publish `None` (clearing a valid cursor); `on_shm_attached()` will flush `OWN` instead.
    let is_ours = ours();
    // Capture the GDI bitmap before inserting `held` into `held_copies`, so a concurrent
    // `SetCursor` on another thread cannot evict and destroy `held` mid-capture.
    let bmp = if is_ours && held != 0 {
        capture_cursor_bitmap(held)
    } else {
        None
    };
    let (evicted, copy) = {
        let mut own = crate::sys::lock(&STATE.own);
        let evicted = if held != 0 && held != cursor {
            let slot = own.held_next % own.held_copies.len();
            own.held_next = own.held_next.wrapping_add(1);
            let old = own.held_copies[slot];
            own.held_copies[slot] = held;
            old
        } else {
            0
        };
        own.has_shape = true;
        own.shape_handle = held as usize as u64;
        own.hidden_shape = cursor == 0;
        own.shape_gen = own.shape_gen.wrapping_add(1);
        STATE
            .last_shape_raw
            .store(cursor as usize, Ordering::Relaxed);
        STATE.last_shape_destroy_gen.store(dgen, Ordering::Relaxed);
        (evicted, *own)
    };
    if evicted != 0 {
        IN_OWN_DESTROY.with(|f| f.set(true));
        unsafe { DestroyIcon(evicted as HICON) };
        IN_OWN_DESTROY.with(|f| f.set(false));
    }
    if is_ours {
        if STATE
            .log_once
            .set_cursor_count
            .fetch_add(1, Ordering::Relaxed)
            < 4
        {
            if cursor == 0 {
                log!(
                    "input: the game hides its cursor (SetCursor(NULL)): the session hides the pointer over its pane"
                );
            } else {
                log!(
                    "input: the game sets its cursor (SetCursor 0x{cursor:x}): the session's pointer takes it over its pane"
                );
            }
        }
        publish_bitmap_data(bmp, copy.shape_gen);
        publish_own(&copy);
        crate::ipc::send(peerparty_protocol::ipc::HookMsg::CursorShape {
            handle: copy.shape_handle,
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_cursor(cursor: isize) -> isize {
        SYNTH_SETCURSOR_HIT.with(|f| f.set(true));
        let prev = DETOURS.set_cursor.call_or(0, |h| unsafe { h.call(cursor) });
        if ours() || crate::window::focus_spoofed() {
            let _err = LastErrorGuard::new();
            record_cursor_shape(cursor);
        }
        prev
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn destroy_cursor(cursor: isize) -> i32 {
        let rc = DETOURS.destroy_cursor.call_or(0, |h| unsafe { h.call(cursor) });
        if rc != 0 && !IN_OWN_DESTROY.with(Cell::get) {
            STATE.destroy_gen.fetch_add(1, Ordering::Relaxed);
        }
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn destroy_icon(icon: isize) -> i32 {
        let rc = DETOURS.destroy_icon.call_or(0, |h| unsafe { h.call(icon) });
        if rc != 0 && !IN_OWN_DESTROY.with(Cell::get) {
            STATE.destroy_gen.fetch_add(1, Ordering::Relaxed);
        }
        rc
    }
}

/// The cursor calls, in user32 (`hook_kbm`).
pub(super) fn hook() -> usize {
    let Some(m) = module("user32.dll") else {
        return 0;
    };
    let mut n = 0;
    macro_rules! one {
        ($cell:expr, $sym:literal, $ty:ty, $detour:expr) => {
            if let Some(a) = proc_addr(m, $sym.as_ptr().cast()) {
                n += arm_detour(&$cell, a, $detour as $ty, $sym.to_str().unwrap_or(""));
            }
        };
    }
    one!(
        DETOURS.set_pos,
        c"SetCursorPos",
        SetCursorPosFn,
        set_cursor_pos
    );
    one!(DETOURS.clip, c"ClipCursor", ClipCursorFn, clip_cursor);
    one!(
        DETOURS.get_clip,
        c"GetClipCursor",
        GetClipCursorFn,
        get_clip_cursor
    );
    one!(
        DETOURS.message_pos,
        c"GetMessagePos",
        GetMessagePosFn,
        get_message_pos
    );
    one!(
        DETOURS.physical_pos,
        c"GetPhysicalCursorPos",
        GetPhysicalCursorPosFn,
        get_physical_cursor_pos
    );
    one!(
        DETOURS.cursor_info,
        c"GetCursorInfo",
        GetCursorInfoFn,
        get_cursor_info
    );
    one!(
        DETOURS.show_cursor,
        c"ShowCursor",
        ShowCursorFn,
        show_cursor
    );
    one!(DETOURS.set_cursor, c"SetCursor", SetCursorFn, set_cursor);
    one!(
        DETOURS.destroy_cursor,
        c"DestroyCursor",
        DestroyCursorFn,
        destroy_cursor
    );
    one!(
        DETOURS.destroy_icon,
        c"DestroyIcon",
        DestroyCursorFn,
        destroy_icon
    );
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::input_shm::{InputMode, VirtualMouse};

    fn snap(cursor: (i32, i32), totals: (i32, i32)) -> InputSnapshot {
        InputSnapshot {
            mode: InputMode::Virtual,
            mouse: VirtualMouse {
                active: true,
                cursor_x: cursor.0,
                cursor_y: cursor.1,
                delta_x: totals.0,
                delta_y: totals.1,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// An aiming game puts its cursor in the middle each frame and reads the mouse's
    /// motion from there; once it stops, the cursor returns to the live pointer (even
    /// if a clip rect is active, as strategy/ARPG games confine visible cursors).
    #[test]
    fn a_game_that_recentres_reads_the_motion() {
        let t0 = Instant::now();
        let mut own = Own::default();
        assert!(
            !is_recentering_call(None, t0),
            "first call is a one-shot warp"
        );
        assert!(
            is_recentering_call(Some(t0), t0 + Duration::from_millis(16)),
            "second frame call is recentering"
        );
        assert!(
            !is_recentering_call(Some(t0), t0 + RECENTER_WINDOW + Duration::from_millis(1)),
            "far-apart call is a one-shot warp"
        );
        // Synchronous burst (e.g. SDL3 WIN_SetCursorPos issuing 3 calls < 2ms apart)
        // must preserve existing recentering state without advancing last_set.
        assert_eq!(
            classify_set_cursor_pos(Some(t0), false, t0 + Duration::from_micros(50)),
            (false, false),
            "one-shot warp burst stays non-recentering"
        );
        assert_eq!(
            classify_set_cursor_pos(Some(t0), true, t0 + Duration::from_micros(50)),
            (true, false),
            "burst during active recentering preserves recentering"
        );
        assert_eq!(
            classify_set_cursor_pos(Some(t0), false, t0 + Duration::from_millis(16)),
            (true, true),
            "next-frame call enters recentering and advances last_set"
        );

        assert_eq!(
            position(&snap((10, 20), (100, 100)), &mut own, t0),
            (10, 20),
            "the session's mouse"
        );
        own.recentering = true;
        own.anchor = Some(Anchor {
            x: 640,
            y: 360,
            base: None,
            at: t0,
        });
        assert_eq!(
            position(&snap((10, 20), (100, 100)), &mut own, t0),
            (640, 360),
            "from where it put it"
        );
        assert_eq!(
            position(&snap((15, 20), (107, 95)), &mut own, t0),
            (647, 355),
            "moved by the motion since"
        );
        own.anchor = Some(Anchor {
            x: 640,
            y: 360,
            base: Some((107, 95)),
            at: t0,
        });
        assert_eq!(
            position(&snap((15, 20), (107, 95)), &mut own, t0),
            (640, 360)
        );
        let later = t0 + HELD_FOR + Duration::from_millis(1);
        // Even with a clip rect set, stopping recentering returns to live/session coords clamped to clip.
        own.clip = Some(RECT {
            left: 600,
            top: 300,
            right: 700,
            bottom: 400,
        });
        let (pos, expired) = position_with_live(
            &snap((15, 20), (200, 95)),
            Some((650, 350)),
            &mut own,
            later,
        );
        assert!(expired && !own.recentering);
        assert_eq!(pos, (650, 350), "live pointer inside clip");
        let (clamped, _) =
            position_with_live(&snap((15, 20), (0, 0)), Some((10, 20)), &mut own, later);
        assert_eq!(clamped, (600, 300), "live pointer clamped to clip");
    }

    /// A clip rect of the window's size off the window (where the game thinks its window
    /// is) is moved onto it; one inside it, or of another size, is the game's.
    #[test]
    fn a_clip_off_the_window_of_its_size_is_moved_onto_it() {
        let r = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        let client = r(1720, 0, 3440, 1440);
        let s = shifted_clip(r(0, 0, 1720, 1440), client).unwrap();
        assert_eq!((s.left, s.top, s.right, s.bottom), (1720, 0, 3440, 1440));
        assert!(
            shifted_clip(r(1800, 100, 1900, 200), client).is_none(),
            "inside the window"
        );
        assert!(
            shifted_clip(r(0, 0, 800, 600), client).is_none(),
            "another size"
        );
        assert!(
            shifted_clip(r(1720, 0, 3440, 1440), client).is_none(),
            "already the window"
        );
    }

    /// 1x1 `ClipCursor` pointer locks (e.g. `winit`'s `CursorGrabMode::Locked`) are
    /// detected as pointer locks; out-of-pane locks (including those derived from
    /// `OFF_WINDOW = (-32000, -32000)` on an unentered pane) anchor to the pane center
    /// instead of clamping to `(0, 0)`, while in-pane 1x1 locks stay at their lock point.
    #[test]
    fn pointer_lock_clip_centers_off_window_and_preserves_in_pane() {
        let r = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        let client = r(1720, 0, 3440, 1440);

        // Detection of 1x1 and 0-area pointer locks vs normal/inverted rects.
        assert!(is_pointer_lock_clip(r(2000, 400, 2001, 401)));
        assert!(is_pointer_lock_clip(r(2000, 400, 2000, 400)));
        assert!(!is_pointer_lock_clip(r(2000, 400, 2002, 401)));
        assert!(!is_pointer_lock_clip(r(2000, 400, 1999, 400)));
        assert!(!is_pointer_lock_clip(client));

        // OFF_WINDOW 1x1 lock from an unentered pane anchors to pane center.
        let (ox, oy) = super::super::kbm::OFF_WINDOW;
        let off_lock = r(ox, oy, ox + 1, oy + 1);
        let (fitted, pointer_lock, repositioned) = fit_clip_rect(off_lock, client);
        assert!(pointer_lock);
        assert!(repositioned);
        assert_eq!(
            (fitted.left, fitted.top, fitted.right, fitted.bottom),
            (2580, 720, 2581, 721)
        );
        let norm = normalize_clip_in_client(fitted, client).expect("valid client");
        assert!(
            (norm[0] - 0.5).abs() < 1e-4 && (norm[1] - 0.5).abs() < 1e-4,
            "centered lock normalizes near 0.5, not top-left: {norm:?}"
        );
        assert_eq!(clamp_clip((0, 0), Some(fitted)), (2580, 720));

        // In-pane 1x1 lock preserves the requested lock point and still marks pointer_lock.
        let in_pane = r(2150, 360, 2151, 361);
        let (fitted_in, pointer_lock_in, repositioned_in) = fit_clip_rect(in_pane, client);
        assert!(pointer_lock_in);
        assert!(!repositioned_in);
        assert_eq!(
            (
                fitted_in.left,
                fitted_in.top,
                fitted_in.right,
                fitted_in.bottom
            ),
            (2150, 360, 2151, 361)
        );
        let norm_in = normalize_clip_in_client(fitted_in, client).expect("valid client");
        assert!((norm_in[0] - 0.25).abs() < 1e-4);
        assert!((norm_in[1] - 0.25).abs() < 1e-4);

        // Full-window off-pane clip is shifted without setting pointer_lock.
        let (shifted, is_lock, was_moved) = fit_clip_rect(r(0, 0, 1720, 1440), client);
        assert!(!is_lock);
        assert!(was_moved);
        assert_eq!(
            (shifted.left, shifted.top, shifted.right, shifted.bottom),
            (1720, 0, 3440, 1440)
        );
    }

    #[test]
    fn wine_one_shot_warp_updates_fast_mouse_without_calling_real_set_cursor_pos() {
        // Windows: virtual cursor updates FastMouseBlock; live OS front compositor calls real SetCursorPos.
        assert!(should_update_fast_mouse_on_warp(true, false));
        assert!(!should_update_fast_mouse_on_warp(false, false));
        assert!(should_call_real_set_cursor_pos(false, true, true, false));
        assert!(!should_call_real_set_cursor_pos(true, true, true, false));
        assert!(!should_call_real_set_cursor_pos(false, false, true, false));
        assert!(!should_call_real_set_cursor_pos(false, true, false, false));

        // Wine: always updates FastMouseBlock and never calls Wine's flickering SetCursorPos.
        assert!(should_update_fast_mouse_on_warp(false, true));
        assert!(should_update_fast_mouse_on_warp(true, true));
        assert!(!should_call_real_set_cursor_pos(false, true, true, true));
        assert!(!should_call_real_set_cursor_pos(true, true, true, true));

        // Virtual-cursor mode stores client-relative coordinates in FastMouseBlock.
        assert_eq!(
            fast_mouse_warp_coords(true, (1200, 300), Some((240, 300))),
            Some((240, 300))
        );
        assert_eq!(fast_mouse_warp_coords(true, (1200, 300), None), None);

        // Non-virtual-cursor mode (single-mouse Wine) stores screen coordinates directly,
        // matching the host's screen-space FastMouseBlock contract for panes not at (0, 0).
        assert_eq!(
            fast_mouse_warp_coords(false, (1200, 300), Some((240, 300))),
            Some((1200, 300))
        );
        assert_eq!(
            fast_mouse_warp_coords(false, (1200, 300), None),
            Some((1200, 300))
        );
    }

    #[test]
    fn show_cursor_tracks_display_count() {
        let mut c = 0;
        assert_eq!(step_show_count(&mut c, false), (-1, true));
        assert_eq!(step_show_count(&mut c, false), (-2, true));
        assert_eq!(step_show_count(&mut c, true), (-1, true));
        assert_eq!(step_show_count(&mut c, true), (0, false));
        assert_eq!(step_show_count(&mut c, true), (1, false));
    }

    #[test]
    fn cursor_info_is_windows_layout() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            (
                std::mem::size_of::<CursorInfo>(),
                std::mem::offset_of!(CursorInfo, pos)
            ),
            (24, 16)
        );
        #[cfg(target_pointer_width = "32")]
        assert_eq!(
            (
                std::mem::size_of::<CursorInfo>(),
                std::mem::offset_of!(CursorInfo, pos)
            ),
            (20, 12)
        );
    }

    #[test]
    fn capture_cursor_bitmap_reads_standard_arrow() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IDC_ARROW, LoadCursorW};
        let cur = unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) } as isize;
        assert_ne!(cur, 0);
        let (w, h, _hx, _hy, pixels) =
            capture_cursor_bitmap(cur).expect("captures system arrow cursor");
        assert!((16..=64).contains(&w) && (16..=64).contains(&h), "{w}x{h}");
        assert_eq!(pixels.len(), (w * h * 4) as usize);
        assert!(
            pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0),
            "at least some visible pixels"
        );
    }

    #[test]
    fn forwarded_mouse_move_recentering_uses_anchor_relative_pos_and_packs_i16() {
        let snap = |cursor: (i32, i32), delta: (i32, i32)| InputSnapshot {
            mouse: peerparty_protocol::input_shm::VirtualMouse {
                active: true,
                cursor_x: cursor.0,
                cursor_y: cursor.1,
                delta_x: delta.0,
                delta_y: delta.1,
                ..Default::default()
            },
            ..Default::default()
        };
        let t0 = Instant::now();

        // Non-recentering returns (None, false) so on_forwarded_mouse_move uses live/virtual path.
        let mut own = Own::default();
        assert_eq!(
            recentered_move_screen_pos(&snap((50, 60), (10, 20)), &mut own, t0),
            (None, false)
        );

        // Active recentering returns anchor-relative screen coords matching GetCursorPos.
        own.recentering = true;
        own.anchor = Some(Anchor {
            x: 1920 + 640,
            y: 360,
            base: Some((100, 200)),
            at: t0,
        });
        assert_eq!(
            recentered_move_screen_pos(&snap((10, 20), (112, 195)), &mut own, t0),
            (Some((1920 + 652, 355)), false)
        );
        assert!(own.recentering);

        // Expired recentering clears own.recentering and signals (None, true).
        let later = t0 + HELD_FOR + Duration::from_millis(1);
        assert_eq!(
            recentered_move_screen_pos(&snap((10, 20), (130, 190)), &mut own, later),
            (None, true)
        );
        assert!(!own.recentering);

        // pack_mouse_lparam packs signed 16-bit client coordinates and clamps out-of-range values.
        let lp = pack_mouse_lparam(652, 355);
        assert_eq!((lp as u16 as i16, (lp >> 16) as u16 as i16), (652, 355));
        let neg = pack_mouse_lparam(-12, -34);
        assert_eq!((neg as u16 as i16, (neg >> 16) as u16 as i16), (-12, -34));
        let clamped = pack_mouse_lparam(50_000, -50_000);
        assert_eq!(
            (clamped as u16 as i16, (clamped >> 16) as u16 as i16),
            (i16::MAX, i16::MIN)
        );
    }

    #[test]
    fn reset_anchor_base_prevents_delta_jump_after_inactive_motion() {
        let _turn = crate::overlay::test_turn();
        let t0 = Instant::now();
        {
            let mut own = crate::sys::lock(&STATE.own);
            own.recentering = true;
            own.anchor = Some(Anchor {
                x: 640,
                y: 360,
                base: Some((100, 200)),
                at: t0,
            });
            STATE.recentering.store(true, Ordering::Relaxed);
        }

        // Simulates overlay open / BlockAll / pane deactivation clearing the baseline.
        reset_anchor_base();

        // Accumulated delta while inactive (100 -> 450, 200 -> 50) must re-latch at (450, 50)
        // and report the anchor position (640, 360) instead of jumping by (+350, -150).
        let snap = InputSnapshot {
            mouse: peerparty_protocol::input_shm::VirtualMouse {
                active: true,
                delta_x: 450,
                delta_y: 50,
                ..Default::default()
            },
            ..Default::default()
        };
        let pos = {
            let mut own = crate::sys::lock(&STATE.own);
            assert!(own.recentering);
            assert_eq!(own.anchor.as_ref().and_then(|a| a.base), None);
            let res = recentered_move_screen_pos(&snap, &mut own, t0);
            own.recentering = false;
            own.anchor = None;
            STATE.recentering.store(false, Ordering::Relaxed);
            res
        };
        assert_eq!(pos, (Some((640, 360)), false));
    }

    #[test]
    fn physical_cursor_pos_conversion_skips_errors_null_hwnd_and_off_window() {
        assert!(should_convert_physical_cursor_pos(1, (640, 360), true));
        assert!(!should_convert_physical_cursor_pos(0, (640, 360), true));
        assert!(!should_convert_physical_cursor_pos(1, (640, 360), false));
        assert!(!should_convert_physical_cursor_pos(
            1,
            super::super::kbm::OFF_WINDOW,
            true
        ));
    }

    #[test]
    fn get_cursor_info_applies_virtual_visibility_and_shape() {
        // Host cursor hidden (flags=0), copy visible (show_count=0) with default shape:
        // sets CURSOR_SHOWING and preserves the OS cursor handle.
        assert_eq!(
            apply_virtual_cursor_info(0, 0x1234, 0x9999, 0, false, false, 0),
            (CURSOR_SHOWING, 0x1234)
        );
        // Host cursor hidden via SetCursor(NULL) (flags=0, hCursor=0), copy visible with
        // default shape: sets CURSOR_SHOWING and supplies the default arrow handle so
        // callers never observe CURSOR_SHOWING with a null hCursor.
        assert_eq!(
            apply_virtual_cursor_info(0, 0, 0x9999, 0, false, false, 0),
            (CURSOR_SHOWING, 0x9999)
        );
        // Copy explicitly set a custom cursor handle: replaces OS handle.
        assert_eq!(
            apply_virtual_cursor_info(0, 0x1234, 0x9999, 0, true, false, 0x5678),
            (CURSOR_SHOWING, 0x5678)
        );
        // Host cursor showing, copy hid via ShowCursor(FALSE) (show_count < 0):
        // clears CURSOR_SHOWING while preserving non-CURSOR_SHOWING flags.
        assert_eq!(
            apply_virtual_cursor_info(CURSOR_SHOWING | 2, 0x1234, 0x9999, -1, false, false, 0),
            (2, 0x1234)
        );
        // Copy set a custom cursor handle and also hid via ShowCursor(FALSE):
        // clears CURSOR_SHOWING and preserves the copy's own handle instead of leaking OS handle.
        assert_eq!(
            apply_virtual_cursor_info(CURSOR_SHOWING, 0x1234, 0x9999, -1, true, false, 0x5678),
            (0, 0x5678)
        );
        // Copy hid via SetCursor(NULL): clears CURSOR_SHOWING and zeroes hCursor.
        assert_eq!(
            apply_virtual_cursor_info(CURSOR_SHOWING, 0x1234, 0x9999, 0, true, true, 0),
            (0, 0)
        );
    }
}
