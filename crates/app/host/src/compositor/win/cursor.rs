use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use peerparty_core::sync::Mutex;

use peerparty_protocol::input_shm::{POINTER_COMPOSITOR_FRONT, POINTER_LIVE_OS, PaneProjection};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::state::{
    CONFINED_POINTER, HIDE_POINTER, HostWindow, IDLE_HIDE_MS, LAST_MOUSE_MS, POINTER_CHANGED,
    PointerChange, STILL_MOVES, WindowData, client_size, in_dpi_of, input_queue, mono_ms,
    pointer_over_focused, set_pointer_change,
};
use crate::compositor::HIDDEN;

/// Native Win32 hardware cursor shape shown while the Unified Shell overlay is active.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellCursor {
    None = 0,
    Arrow = 1,
    Hand = 2,
    Move = 3,
    Text = 4,
    ResizeEw = 5,
    ResizeNs = 6,
    ResizeNwSe = 7,
    ResizeNeSw = 8,
    Crosshair = 9,
}

impl ShellCursor {
    fn from_icon(icon: Option<eframe::egui::CursorIcon>) -> ShellCursor {
        use eframe::egui::CursorIcon;
        match icon {
            None => ShellCursor::None,
            Some(CursorIcon::PointingHand | CursorIcon::Grab) => ShellCursor::Hand,
            Some(CursorIcon::Grabbing | CursorIcon::Move) => ShellCursor::Move,
            Some(CursorIcon::Text) => ShellCursor::Text,
            Some(
                CursorIcon::ResizeHorizontal
                | CursorIcon::ResizeEast
                | CursorIcon::ResizeWest
                | CursorIcon::ResizeColumn,
            ) => ShellCursor::ResizeEw,
            Some(
                CursorIcon::ResizeVertical
                | CursorIcon::ResizeNorth
                | CursorIcon::ResizeSouth
                | CursorIcon::ResizeRow,
            ) => ShellCursor::ResizeNs,
            Some(
                CursorIcon::ResizeNwSe | CursorIcon::ResizeNorthWest | CursorIcon::ResizeSouthEast,
            ) => ShellCursor::ResizeNwSe,
            Some(
                CursorIcon::ResizeNeSw | CursorIcon::ResizeNorthEast | CursorIcon::ResizeSouthWest,
            ) => ShellCursor::ResizeNeSw,
            Some(CursorIcon::Crosshair) => ShellCursor::Crosshair,
            Some(_) => ShellCursor::Arrow,
        }
    }

    fn from_u8(v: u8) -> ShellCursor {
        match v {
            1 => ShellCursor::Arrow,
            2 => ShellCursor::Hand,
            3 => ShellCursor::Move,
            4 => ShellCursor::Text,
            5 => ShellCursor::ResizeEw,
            6 => ShellCursor::ResizeNs,
            7 => ShellCursor::ResizeNwSe,
            8 => ShellCursor::ResizeNeSw,
            9 => ShellCursor::Crosshair,
            _ => ShellCursor::None,
        }
    }

    fn handle(self) -> HCURSOR {
        let (slot, id) = match self {
            ShellCursor::Hand => {
                static H: AtomicUsize = AtomicUsize::new(0);
                (&H, IDC_HAND)
            }
            ShellCursor::Move => {
                static H: AtomicUsize = AtomicUsize::new(0);
                (&H, IDC_SIZEALL)
            }
            ShellCursor::Text => {
                static H: AtomicUsize = AtomicUsize::new(0);
                (&H, IDC_IBEAM)
            }
            ShellCursor::ResizeEw => {
                static H: AtomicUsize = AtomicUsize::new(0);
                (&H, IDC_SIZEWE)
            }
            ShellCursor::ResizeNs => {
                static H: AtomicUsize = AtomicUsize::new(0);
                (&H, IDC_SIZENS)
            }
            ShellCursor::ResizeNwSe => {
                static H: AtomicUsize = AtomicUsize::new(0);
                (&H, IDC_SIZENWSE)
            }
            ShellCursor::ResizeNeSw => {
                static H: AtomicUsize = AtomicUsize::new(0);
                (&H, IDC_SIZENESW)
            }
            ShellCursor::Crosshair => {
                static H: AtomicUsize = AtomicUsize::new(0);
                (&H, IDC_CROSS)
            }
            ShellCursor::None | ShellCursor::Arrow => return arrow_cursor(),
        };
        load_cached_cursor(slot, id)
    }
}

fn load_cached_cursor(slot: &AtomicUsize, id: windows_sys::core::PCWSTR) -> HCURSOR {
    let cached = slot.load(Ordering::Relaxed);
    if cached != 0 {
        return cached as HCURSOR;
    }
    // SAFETY: `id` is a valid system cursor resource identifier (`IDC_*`) with a null module handle.
    let h = unsafe { LoadCursorW(std::ptr::null_mut(), id) };
    if !h.is_null() {
        slot.store(h as usize, Ordering::Relaxed);
    }
    h
}
/// The cursor the focused pane's game set (`update_pointer`'s `shape`), copied for
/// this window (`CopyIcon`; 0: the arrow), and the `(handle, shape_gen)` it came from.
pub(super) static GAME_CURSOR: AtomicUsize = AtomicUsize::new(0);
static GAME_CURSOR_KEY: Mutex<(u64, u32)> = Mutex::new((0, 0));
/// Monotonic epoch incremented whenever `GAME_CURSOR_KEY` changes so steady-state
/// ticks with an unchanged cursor can skip locking `GAME_CURSOR_KEY`.
static CURSOR_KEY_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Returns `true` when `(shape, shape_gen)` and `current_epoch` match a cached entry.
pub(super) fn cursor_key_cache_hit(
    cached: ((u64, u32), u64),
    shape: u64,
    shape_gen: u32,
    current_epoch: u64,
) -> bool {
    cached.0 == (shape, shape_gen) && cached.1 == current_epoch
}

#[cfg(test)]
pub(super) fn cursor_key_epoch() -> u64 {
    CURSOR_KEY_EPOCH.load(Ordering::Acquire)
}
/// Active `borrowed` `HostWindow` count and the persistent `shell_win` HWND owning the UI thread.
/// While `BORROWED_WINDOWS > 0`, any session-thread cursor replacement (including on secondary
/// non-borrowed monitors) must defer `DestroyIcon` to the UI thread so it never UAFs the cursor.
static BORROWED_WINDOWS: AtomicUsize = AtomicUsize::new(0);
static BORROWED_HWND: AtomicUsize = AtomicUsize::new(0);

pub(super) fn register_borrowed_window(hwnd: HWND) {
    BORROWED_WINDOWS.fetch_add(1, Ordering::AcqRel);
    BORROWED_HWND.store(hwnd as usize, Ordering::Release);
}

pub(super) fn unregister_borrowed_window(hwnd: HWND) {
    let _ = BORROWED_HWND.compare_exchange(hwnd as usize, 0, Ordering::AcqRel, Ordering::Acquire);
    BORROWED_WINDOWS.fetch_sub(1, Ordering::AcqRel);
}

pub(super) fn has_borrowed_window() -> bool {
    BORROWED_WINDOWS.load(Ordering::Acquire) > 0
}

pub(super) fn post_borrowed_cursor_update() {
    let bh = BORROWED_HWND.load(Ordering::Acquire);
    if bh != 0 {
        // SAFETY: `bh` is a registered non-zero `shell_win` HWND; `PostMessageW` safely ignores invalid handles.
        unsafe { PostMessageW(bh as HWND, crate::shell_bridge::WM_APP_UPDATE_CURSOR, 0, 0) };
    }
}

/// The pointer over the focused pane when visible: the game's cursor, else the arrow.
fn shown_cursor() -> HCURSOR {
    match GAME_CURSOR.load(Ordering::Acquire) {
        0 => arrow_cursor(),
        c => c as HCURSOR,
    }
}

fn arrow_cursor() -> HCURSOR {
    static H: AtomicUsize = AtomicUsize::new(0);
    load_cached_cursor(&H, IDC_ARROW)
}

/// The cursor to show over `hwnd`'s client area right now: hidden for overlay/idle,
/// focused game's cursor/hide state over its drawn frames, and the standard arrow
/// over other panes or letterbox bars.
pub fn desired_cursor_at(hwnd: HWND, wd: Option<&WindowData>) -> HCURSOR {
    if wd.is_some_and(|d| d.overlay_owns_pointer.load(Ordering::Relaxed)) {
        return std::ptr::null_mut();
    }
    let sc = ShellCursor::from_u8(wd.map_or(0, |d| d.shell_cursor.load(Ordering::Relaxed)));
    if sc != ShellCursor::None {
        return sc.handle();
    }
    if wd.is_some_and(|d| d.idle_hide_pointer.load(Ordering::Relaxed)) {
        return std::ptr::null_mut();
    }
    if pointer_over_focused(hwnd, wd) {
        if HIDE_POINTER.load(Ordering::Relaxed) {
            std::ptr::null_mut()
        } else {
            shown_cursor()
        }
    } else {
        arrow_cursor()
    }
}

/// Reconstructs a native 32-bit BGRA Win32 `HCURSOR` in the compositor process from
/// the hook's in-process captured `CursorBitmapSlot` (fallback whenever cross-process
/// `CopyIcon` fails on custom game cursors).
fn cursor_from_bitmap(slot: &peerparty_protocol::input_shm::CursorBitmapSlot) -> usize {
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};

    thread_local! {
        static PIXEL_SCRATCH: std::cell::RefCell<Vec<u8>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    PIXEL_SCRATCH.with_borrow_mut(|pixels| {
        pixels.clear();
        let Some(meta) = slot.read_into(pixels) else {
            return 0;
        };
        let (w, h) = (meta.width as i32, meta.height as i32);
        let expected = (meta.width as usize)
            .checked_mul(meta.height as usize)
            .and_then(|n| n.checked_mul(4));
        if w <= 0 || h <= 0 || expected != Some(pixels.len()) {
            return 0;
        }
        // SAFETY: `BITMAPINFO` is plain-old-data where all zeroes is a valid initial value.
        let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down DIB matching `CursorBitmapSlot`
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            // SAFETY: `BITMAPINFOHEADER` is plain-old-data where all zeroes is a valid initial value.
            ..unsafe { std::mem::zeroed() }
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: `bi` is initialized for a top-down 32-bit DIB and `&mut bits` is a valid out-pointer.
        let color = unsafe {
            CreateDIBSection(
                std::ptr::null_mut(),
                &bi,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            )
        };
        if color.is_null() || bits.is_null() {
            if !color.is_null() {
                // SAFETY: `color` is a non-null owned GDI bitmap handle returned by `CreateDIBSection`.
                unsafe { DeleteObject(color) };
            }
            return 0;
        }
        // SAFETY: `CreateDIBSection` allocated `w * h * 4` bytes matching `pixels.len()` from `CursorBitmapSlot`.
        unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len()) };
        // All-zero 1-bit mask lets Windows use the 32-bit DIB's alpha channel directly.
        let mask_stride = ((w as usize).div_ceil(16) * 2).max(2);
        let mask_len = mask_stride * h as usize;
        let mask_stack = [0u8; 512];
        let mask_vec: Vec<u8>;
        let mask_bytes: &[u8] = if let Some(s) = mask_stack.get(..mask_len) {
            s
        } else {
            mask_vec = vec![0u8; mask_len];
            &mask_vec
        };
        // SAFETY: `mask_bytes` is properly sized for a `w x h` 1-bit monochrome bitmap.
        let mask = unsafe { CreateBitmap(w, h, 1, 1, mask_bytes.as_ptr().cast()) };
        if mask.is_null() {
            // SAFETY: `color` is a non-null owned GDI bitmap handle.
            unsafe { DeleteObject(color) };
            return 0;
        }
        let info = ICONINFO {
            fIcon: 0, // cursor
            xHotspot: meta.hotspot_x.clamp(0, w - 1) as u32,
            yHotspot: meta.hotspot_y.clamp(0, h - 1) as u32,
            hbmMask: mask,
            hbmColor: color,
        };
        // SAFETY: `info` references valid live `mask` and `color` GDI bitmaps.
        let hcur = unsafe { CreateIconIndirect(&info) } as usize;
        // SAFETY: `CreateIconIndirect` copies the bitmaps, so we must delete our owned handles.
        unsafe {
            DeleteObject(mask);
            DeleteObject(color);
        }
        hcur
    })
}

/// Takes the game's cursor `(shape, shape_gen)` (`shape == 0`: none to take, the arrow
/// then), skipping `GAME_CURSOR_KEY` locking when `cache` matches the current epoch.
/// Falls back to reconstructing a native `HCURSOR` from `cursor_bmp` whenever cross-process
/// `CopyIcon` fails on custom cursors. Returns the replaced copy to destroy.
pub(super) fn take_game_cursor_cached(
    shape: u64,
    shape_gen: u32,
    cursor_bmp: Option<&peerparty_protocol::input_shm::CursorBitmapSlot>,
    cache: Option<&mut ((u64, u32), u64)>,
) -> Option<usize> {
    if let Some(c) = cache.as_ref() {
        let epoch = CURSOR_KEY_EPOCH.load(Ordering::Acquire);
        if cursor_key_cache_hit(**c, shape, shape_gen, epoch) {
            return None;
        }
    }
    let next_epoch = {
        let mut key = GAME_CURSOR_KEY.lock();
        if *key == (shape, shape_gen) {
            let epoch = CURSOR_KEY_EPOCH.load(Ordering::Acquire);
            if let Some(c) = cache {
                *c = ((shape, shape_gen), epoch);
            }
            return None;
        }
        *key = (shape, shape_gen);
        CURSOR_KEY_EPOCH
            .fetch_add(1, Ordering::Release)
            .wrapping_add(1)
    };
    if let Some(c) = cache {
        *c = ((shape, shape_gen), next_epoch);
    }
    let mut copy = if shape == 0 {
        0
    } else {
        // SAFETY: `shape` is a non-zero cursor handle reported by the hook; `CopyIcon` returns null on failure.
        (unsafe { CopyIcon(shape as usize as HICON) }) as usize
    };
    if shape != 0 && copy == 0 {
        // SAFETY: `GetLastError` takes no arguments and reads this thread's last Win32 error.
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        if let Some(slot) = cursor_bmp {
            copy = cursor_from_bitmap(slot);
        }
        if copy != 0 {
            static TOLD_BMP: AtomicBool = AtomicBool::new(false);
            if !TOLD_BMP.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "peerparty: session: cross-process CopyIcon failed (error {err}); rebuilt hardware cursor from SHM bitmap"
                );
            }
        } else {
            eprintln!(
                "peerparty: session: the game's cursor 0x{shape:x} couldn't be copied (error {err}): the pointer stays the arrow"
            );
        }
    }
    Some(GAME_CURSOR.swap(copy, Ordering::AcqRel))
}

pub(super) fn take_game_cursor(
    shape: u64,
    shape_gen: u32,
    cursor_bmp: Option<&peerparty_protocol::input_shm::CursorBitmapSlot>,
) -> Option<usize> {
    take_game_cursor_cached(shape, shape_gen, cursor_bmp, None)
}

pub(super) fn drop_game_cursor(old: usize) {
    if old != 0 {
        // SAFETY: `old` is an owned non-zero cursor copy returned by `CopyIcon` or `CreateIconIndirect`.
        unsafe { DestroyIcon(old as HICON) };
    }
}

fn deferred_cursors() -> &'static Mutex<Vec<usize>> {
    static Q: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(Vec::new()))
}

pub(super) fn defer_drop_game_cursor(old: usize) {
    if old != 0 {
        deferred_cursors().lock().push(old);
    }
}

fn drain_deferred_cursors_with(active: usize, mut destroy: impl FnMut(usize)) {
    let to_drop: Vec<usize> = {
        let mut q = deferred_cursors().lock();
        if q.is_empty() {
            return;
        }
        if active == 0 {
            std::mem::take(&mut *q)
        } else {
            let mut drop_list = Vec::with_capacity(q.len());
            q.retain(|&h| {
                if h == active {
                    true
                } else {
                    drop_list.push(h);
                    false
                }
            });
            drop_list
        }
    };
    for h in to_drop {
        destroy(h);
    }
}

/// Destroys all deferred game cursor copies except `active` (call on the UI thread).
pub fn drain_deferred_cursors_except(active: usize) {
    drain_deferred_cursors_with(active, drop_game_cursor);
}

/// Destroys all deferred game cursor copies immediately (call on the UI thread).
pub fn drain_deferred_cursors() {
    drain_deferred_cursors_except(0);
}

#[cfg(test)]
pub(super) fn defer_and_drain_test_access(old: usize, active: usize, destroy: impl FnMut(usize)) {
    defer_drop_game_cursor(old);
    drain_deferred_cursors_with(active, destroy);
}

#[cfg(test)]
pub(super) fn set_test_game_cursor(handle: usize, from: u64, shape_gen: u32) {
    GAME_CURSOR.store(handle, Ordering::Release);
    let mut key = GAME_CURSOR_KEY.lock();
    *key = (from, shape_gen);
    CURSOR_KEY_EPOCH.fetch_add(1, Ordering::Release);
}

fn mouse_idle() -> bool {
    let last = LAST_MOUSE_MS.load(Ordering::Relaxed);
    last == 0 || mono_ms().saturating_sub(last) >= IDLE_HIDE_MS
}

pub(super) fn reset_session_pointer_statics_with(
    mut destroy: impl FnMut(usize),
    mut post_update: impl FnMut(),
) {
    HIDE_POINTER.store(false, Ordering::Relaxed);
    CONFINED_POINTER.store(false, Ordering::Relaxed);
    let borrowed = has_borrowed_window();
    if let Some(old) = take_game_cursor(0, 0, None) {
        if borrowed {
            defer_drop_game_cursor(old);
            if old != 0 {
                post_update();
            }
        } else {
            destroy(old);
        }
    }
    if !borrowed {
        drain_deferred_cursors_with(0, destroy);
    }
    LAST_MOUSE_MS.store(0, Ordering::Relaxed);
    STILL_MOVES.store(0, Ordering::Relaxed);
    set_pointer_change(PointerChange::None);
    input_queue().lock().clear();
}

pub(super) fn reset_session_pointer_statics() {
    reset_session_pointer_statics_with(drop_game_cursor, post_borrowed_cursor_update);
}

impl HostWindow {
    /// Where the mouse is in copy `i`'s window, on screen as the game counts it: where
    /// it last was over its pane, else the middle of its window (a pane given the
    /// keyboard and mouse by Ctrl+Alt+1-4 hasn't had the mouse over it yet).
    pub fn pointer_into(&self, i: usize) -> bool {
        let Some(d) = self
            .shown
            .get(i)
            .and_then(|s| s.as_ref())
            .map(|s| s.dest)
            .filter(|d| d.width > 0 && d.height > 0)
        else {
            return false;
        };
        let mut tl = POINT { x: d.x, y: d.y };
        let mut at = POINT { x: 0, y: 0 };
        // SAFETY: `self.hwnd` is a live compositor window handle and `&mut tl`/`&mut at` are valid `POINT`s.
        unsafe {
            ClientToScreen(self.hwnd, &mut tl);
            GetCursorPos(&mut at);
        }
        let (w, h) = (d.width as i32, d.height as i32);
        if (tl.x..tl.x.saturating_add(w)).contains(&at.x)
            && (tl.y..tl.y.saturating_add(h)).contains(&at.y)
        {
            return false;
        }
        // SAFETY: `SetCursorPos` takes integer screen coordinates with no preconditions.
        unsafe { SetCursorPos(tl.x.saturating_add(w / 2), tl.y.saturating_add(h / 2)) };
        true
    }

    /// Returns the last cursor position for copy `i` in screen coordinates, or its client center.
    pub fn cursor_for(&self, i: usize) -> Option<(i32, i32)> {
        if let Some(p) = self.cursor_screen.get(i).copied().flatten() {
            return Some(p);
        }
        let src = self.shown.get(i)?.as_ref()?.source as HWND;
        Some(in_dpi_of(src, || {
            let (w, h) = client_size(src);
            let mut pt = POINT {
                x: (w / 2) as i32,
                y: (h / 2) as i32,
            };
            // SAFETY: `src` is a tracked game window handle and `&mut pt` is a valid `POINT`.
            unsafe { ClientToScreen(src, &mut pt) };
            (pt.x, pt.y)
        }))
    }

    /// Computes the screen-space projection rect and UV crop for pane `i`.
    pub fn pane_projection(&self, i: usize, live_os: bool, front: bool) -> PaneProjection {
        let hwnd = self.hwnd as usize as u64;
        let Some(s) = self.shown.get(i).and_then(|s| s.as_ref()) else {
            return PaneProjection {
                compositor_hwnd: hwnd,
                ..Default::default()
            };
        };
        let d = s.dest;
        if d.width == 0 || d.height == 0 {
            return PaneProjection {
                compositor_hwnd: hwnd,
                ..Default::default()
            };
        }
        let mut tl = POINT { x: d.x, y: d.y };
        // SAFETY: `self.hwnd` is a live compositor window handle and `&mut tl` is a valid `POINT`.
        unsafe { ClientToScreen(self.hwnd, &mut tl) };
        let flags = if live_os { POINTER_LIVE_OS } else { 0 }
            | if front { POINTER_COMPOSITOR_FRONT } else { 0 }
            | PaneProjection::rotation_flags(s.rotation);
        PaneProjection {
            dest_x: tl.x,
            dest_y: tl.y,
            dest_w: d.width,
            dest_h: d.height,
            uv_bits: PaneProjection::uv_to_bits(s.uv),
            compositor_hwnd: hwnd,
            flags,
        }
    }

    /// Returns and clears whether a `WM_APP_CURSOR` notification was received.
    pub fn take_cursor_dirty(&self) -> bool {
        self.data().cursor_dirty.swap(false, Ordering::AcqRel)
    }

    /// Keeps the real cursor inside copy `confine`'s frames (mapped to `clip_norm` when
    /// provided; None: lets it go), and updates the hardware pointer over the focused
    /// pane's drawn frames (hiding when `overlay_owns`, `game_hide`, or idle; never
    /// force-hiding just because `ClipCursor` is active). Returns whether confinement changed.
    pub(in crate::compositor) fn update_pointer(
        &mut self,
        u: &crate::compositor::surface::FocusedPointerUpdate<'_>,
    ) -> bool {
        let &crate::compositor::surface::FocusedPointerUpdate {
            focus,
            confine,
            clip_norm,
            overlay_owns,
            game_hide,
            idle_hide,
            shape,
            shape_gen,
            cursor_bmp,
        } = u;
        let focus_dest = self
            .shown
            .get(focus)
            .and_then(|s| s.as_ref())
            .map(|s| s.dest)
            .unwrap_or(HIDDEN);
        let d = self.data();
        let dest_changed = d.focused_dest[0].swap(focus_dest.x, Ordering::Relaxed) != focus_dest.x
            || d.focused_dest[1].swap(focus_dest.y, Ordering::Relaxed) != focus_dest.y
            || d.focused_dest[2].swap(focus_dest.width as i32, Ordering::Relaxed)
                != focus_dest.width as i32
            || d.focused_dest[3].swap(focus_dest.height as i32, Ordering::Relaxed)
                != focus_dest.height as i32;

        let mut cursor_cache = (self.last_cursor_key, self.last_cursor_epoch);
        let replaced =
            take_game_cursor_cached(shape, shape_gen, cursor_bmp, Some(&mut cursor_cache));
        (self.last_cursor_key, self.last_cursor_epoch) = cursor_cache;
        let confine_shown = confine
            .and_then(|i| self.shown.get(i)?.as_ref())
            .filter(|s| s.dest.width > 0 && s.dest.height > 0);
        let i = confine.filter(|_| confine_shown.is_some());
        let confine_changed = i != self.confined;
        if let Some(s) = confine_shown {
            let d = s.dest;
            let mut tl = POINT { x: d.x, y: d.y };
            // SAFETY: `self.hwnd` is a live compositor window handle and `&mut tl` is a valid `POINT`.
            unsafe { ClientToScreen(self.hwnd, &mut tl) };
            let full = RECT {
                left: tl.x,
                top: tl.y,
                right: tl.x.saturating_add(d.width as i32),
                bottom: tl.y.saturating_add(d.height as i32),
            };
            let proj = PaneProjection {
                dest_x: tl.x,
                dest_y: tl.y,
                dest_w: d.width,
                dest_h: d.height,
                uv_bits: PaneProjection::uv_to_bits(s.uv),
                compositor_hwnd: 0,
                flags: PaneProjection::rotation_flags(s.rotation),
            };
            // Map a sub-window clip rect when large enough to be a real visible cursor
            // confinement; tiny 1x1 mouselook clips keep the whole pane.
            let r = clip_norm
                .and_then(|n| proj.project_clip_rect(n))
                .filter(|c| c[2].saturating_sub(c[0]) >= 16 && c[3].saturating_sub(c[1]) >= 16)
                .map_or(full, |c| RECT {
                    left: c[0],
                    top: c[1],
                    right: c[2],
                    bottom: c[3],
                });
            let now = std::time::Instant::now();
            let same_clip = self.last_clip.is_some_and(|(prev, at)| {
                prev.left == r.left
                    && prev.top == r.top
                    && prev.right == r.right
                    && prev.bottom == r.bottom
                    && now.saturating_duration_since(at) < std::time::Duration::from_millis(500)
            });
            if confine_changed || dest_changed || !same_clip {
                // Re-apply periodically (500 ms) or on change: Windows lets a clip go when
                // another window takes the foreground for a moment.
                // SAFETY: `&r` is a valid `RECT` on the stack for the duration of `ClipCursor`.
                unsafe { ClipCursor(&r) };
                self.last_clip = Some((r, now));
            }
        }
        if confine_changed {
            if confine_shown.is_none() {
                self.last_clip = None;
                // SAFETY: Passing null to `ClipCursor` releases any active cursor confinement.
                unsafe { ClipCursor(std::ptr::null()) };
            }
            self.confined = i;
        }
        CONFINED_POINTER.store(i.is_some(), Ordering::Relaxed);

        let force_hide = overlay_owns || game_hide;
        let d = self.data();
        let prev_overlay = d.overlay_owns_pointer.swap(overlay_owns, Ordering::Relaxed);
        d.lifecycle.transition(
            peerparty_display::lifecycle::LifecycleEvent::SetOverlayActive(overlay_owns),
        );
        let prev_hide = HIDE_POINTER.swap(game_hide, Ordering::Relaxed);
        let want_idle = !force_hide && idle_hide && mouse_idle();
        let prev_idle = d.idle_hide_pointer.swap(want_idle, Ordering::Relaxed);
        if prev_idle != want_idle && !force_hide {
            set_pointer_change(if want_idle {
                PointerChange::Hid
            } else {
                PointerChange::Showed
            });
        }
        let visual_changed = dest_changed
            || prev_overlay != overlay_owns
            || prev_hide != game_hide
            || prev_idle != want_idle
            || (replaced.is_some() && !game_hide && !overlay_owns);
        if self.borrowed {
            let mut flush_hidden = false;
            if let Some(old) = replaced {
                defer_drop_game_cursor(old);
                flush_hidden = !visual_changed && old != 0 && deferred_cursors().lock().len() >= 16;
            }
            if visual_changed || flush_hidden {
                self.refresh_cursor();
            }
        } else {
            if visual_changed {
                self.refresh_cursor();
            }
            if let Some(old) = replaced {
                if has_borrowed_window() {
                    defer_drop_game_cursor(old);
                    if old != 0 {
                        post_borrowed_cursor_update();
                    }
                } else {
                    drop_game_cursor(old);
                }
            }
        }
        confine_changed
    }

    fn refresh_cursor(&self) {
        if self.borrowed {
            // `SetCursor` has Win32 thread affinity: post to the owning main thread
            // so cursor changes take effect immediately without waiting for mouse move.
            // SAFETY: `self.hwnd` is a live borrowed compositor HWND.
            unsafe {
                PostMessageW(self.hwnd, crate::shell_bridge::WM_APP_UPDATE_CURSOR, 0, 0);
            }
        } else {
            // Apply immediately on the compositor's thread without calling SetCursorPos
            // (which nudges the live mouse and injects synthetic WM_MOUSEMOVE).
            let mut pt = POINT { x: 0, y: 0 };
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            // SAFETY: `&mut pt` and `&mut rc` are valid writable structs and `self.hwnd` is a live HWND.
            unsafe {
                if GetCursorPos(&mut pt) != 0
                    && ScreenToClient(self.hwnd, &mut pt) != 0
                    && GetClientRect(self.hwnd, &mut rc) != 0
                    && pt.x >= rc.left
                    && pt.y >= rc.top
                    && pt.x < rc.right
                    && pt.y < rc.bottom
                {
                    SetCursor(desired_cursor_at(self.hwnd, Some(self.data())));
                }
            }
        }
    }

    /// Updates per-window overlay-owned and idle-hide pointer flags on a non-focused
    /// monitor (e.g. Monitor 1 hosting `ShellUi` while Monitor 0 has focus, or idle-hiding
    /// a parked desktop cursor during controller play) and refreshes the Win32 cursor when changed.
    pub fn set_window_pointer_flags(&mut self, overlay_owns: bool, idle_hide: bool) {
        let d = self.data();
        let prev_overlay = d.overlay_owns_pointer.swap(overlay_owns, Ordering::Relaxed);
        d.lifecycle.transition(
            peerparty_display::lifecycle::LifecycleEvent::SetOverlayActive(overlay_owns),
        );
        let want_idle = !overlay_owns && idle_hide && mouse_idle();
        let prev_idle = d.idle_hide_pointer.swap(want_idle, Ordering::Relaxed);
        if prev_overlay != overlay_owns || prev_idle != want_idle {
            self.refresh_cursor();
        }
    }

    /// Sets (or clears) the native Win32 hardware cursor shape used while the Unified
    /// Shell overlay is active on this monitor.
    pub fn set_shell_cursor(&mut self, icon: Option<eframe::egui::CursorIcon>) {
        let code = ShellCursor::from_icon(icon) as u8;
        if self.data().shell_cursor.swap(code, Ordering::Relaxed) != code {
            self.refresh_cursor();
        }
    }

    /// Whether the pointer hid (true) or showed (false) for the mouse sitting idle or
    /// moving since the last look, and the moves left out as not moving meanwhile.
    pub fn take_pointer_change(&mut self) -> Option<(bool, u64)> {
        match PointerChange::from_u8(
            POINTER_CHANGED.swap(PointerChange::None as u8, Ordering::Relaxed),
        ) {
            PointerChange::None => None,
            PointerChange::Hid => Some((true, STILL_MOVES.swap(0, Ordering::Relaxed))),
            PointerChange::Showed => Some((false, STILL_MOVES.swap(0, Ordering::Relaxed))),
        }
    }
}
