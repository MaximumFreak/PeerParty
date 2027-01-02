//! Win32 cursor API detours and `hook()` installation.

use super::*;

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_cursor_pos(x: i32, y: i32) -> i32 {
        if !ours() {
            // SAFETY: `h` is the live detour target for `SetCursorPos`.
            return DETOURS.set_pos.call_or(0, |h| unsafe { h.call(x, y) });
        }
        let now = Instant::now();
        let snap = match super::super::kbm::cursor_policy() {
            super::super::kbm::CursorPolicy::Virtual(mouse, pane) if mouse.active => {
                Some((mouse, pane))
            }
            _ => None,
        };
        let (recenter, changed_recenter, first_recenter) = {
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
                let base = snap.map(|(m, _)| (m.delta_x, m.delta_y));
                own.anchor = Some(Anchor { x, y, base, at: now });
            } else {
                own.recentering = false;
                own.anchor = None;
            }
            STATE.recentering.store(own.recentering, Ordering::Relaxed);
            (recenter, was_recentering != own.recentering, first)
        };
        super::super::remember_cursor(x, y);
        if changed_recenter {
            publish_own();
        }
        if first_recenter {
            log!("input: the game recenters its cursor (SetCursorPos to ({x}, {y})): reading raw mouse deltas from there while it keeps recentering");
        }
        // One-shot warp (menu / UI): update `FastMouseBlock` in virtual-cursor mode (and
        // under Wine/Linux to avoid X11 hide/show flicker and Wayland focus-less no-ops),
        // or inversely map to the compositor's pane and move the real OS cursor on Windows.
        if !recenter
            && let Some((mouse, pane)) = snap
        {
            let hwnd = crate::window::game_window() as HWND;
            let is_wine = crate::sys::wine::is_wine();
            if should_update_fast_mouse_on_warp(mouse.virtual_cursor, is_wine) {
                let client_xy = if mouse.virtual_cursor && !hwnd.is_null() {
                    let mut pt = POINT { x, y };
                    // SAFETY: `hwnd` is non-null and `pt` is a valid writable `POINT`.
                    (unsafe { ScreenToClient(hwnd, &mut pt) != 0 }).then_some((pt.x, pt.y))
                } else {
                    None
                };
                if let Some((fx, fy)) =
                    fast_mouse_warp_coords(mouse.virtual_cursor, (x, y), client_xy)
                    && let Some(fm) = shm::fast_mouse()
                {
                    fm.set_cursor(fx, fy);
                }
            } else if !hwnd.is_null()
                && should_call_real_set_cursor_pos(
                    mouse.virtual_cursor,
                    pane.live_os(),
                    pane.compositor_front(),
                    is_wine,
                )
            {
                let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                let mut pt = POINT { x, y };
                // SAFETY: `hwnd` is non-null and `rc`/`pt` are valid writable out-params.
                if unsafe { GetClientRect(hwnd, &mut rc) != 0 && ScreenToClient(hwnd, &mut pt) != 0 } {
                    let (cw, ch) = ((rc.right - rc.left).max(0) as u32, (rc.bottom - rc.top).max(0) as u32);
                    if let Some((sx, sy)) = pane.unproject_from_client(pt.x, pt.y, cw, ch)
                        && let Some(real) = DETOURS.set_pos.get()
                    {
                        // SAFETY: `real` is the live detour target for `SetCursorPos`.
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
            // SAFETY: `h` is the live detour target for `ClipCursor`.
            return DETOURS.clip.call_or(0, |h| unsafe { h.call(r) });
        }
        // SAFETY: Non-null `r` is a readable `RECT` supplied by the caller of `ClipCursor`.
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
        let on = clip.is_some();
        let (changed, locked_changed) = {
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
            let locked_changed = STATE.locked.swap(on, Ordering::Relaxed) != on;
            (changed, locked_changed)
        };
        if pointer_lock
            && let Some(c) = clip
        {
            super::super::remember_cursor(c.left, c.top);
        }
        if changed {
            publish_own();
        }
        if locked_changed {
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
            // SAFETY: `h` is the live detour target for `GetClipCursor`.
            return DETOURS.get_clip.call_or(0, |h| unsafe { h.call(out) });
        }
        let clip = crate::sys::lock(&STATE.own).clip;
        // Unclipped, the whole of the screen the game is told it has.
        let r = clip.or_else(|| crate::window::virtual_size().map(|(w, h)| RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }));
        match r {
            Some(r) => {
                // SAFETY: Non-null `out` points to a writable `RECT` supplied by the caller.
                unsafe { *out = r };
                1
            }
            // SAFETY: `h` is the live detour target for `GetClipCursor`.
            None => DETOURS.get_clip.call_or(0, |h| unsafe { h.call(out) }),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_message_pos() -> u32 {
        if ours() {
            let mut pt = POINT { x: 0, y: 0 };
            // SAFETY: `pt` is a valid writable `POINT` on the stack.
            if unsafe { super::super::cursor_pos(&mut pt) } != 0 {
                return u32::from(pt.x as u16) | (u32::from(pt.y as u16) << 16);
            }
        }
        // SAFETY: `h` is the live detour target for `GetMessagePos`.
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
        // SAFETY: `LogicalToPhysicalPointForPerMonitorDPI` matches `LogicalToPhysicalPointFn`.
        Some(unsafe { std::mem::transmute::<usize, LogicalToPhysicalPointFn>(a) })
    });
    if let Some(f) = conv {
        // SAFETY: Caller passes a non-null `hwnd` and valid writable `pt`.
        unsafe { f(hwnd, pt) };
    }
}

/// Pure helper: whether `get_physical_cursor_pos` should convert `pt` from the caller's
/// logical screen space to physical screen space. Skips failed calls, null HWNDs, and
/// `OFF_WINDOW` sentinels.
pub(super) fn should_convert_physical_cursor_pos(rc: i32, pt: (i32, i32), has_hwnd: bool) -> bool {
    rc != 0 && has_hwnd && pt != super::super::kbm::OFF_WINDOW
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_physical_cursor_pos(pt: *mut POINT) -> i32 {
        if ours() {
            // SAFETY: Caller provides either null or a writable `POINT` to `GetPhysicalCursorPos`.
            let rc = unsafe { super::super::cursor_pos(pt) };
            if !pt.is_null() {
                let _err = LastErrorGuard::new();
                // SAFETY: Non-null `pt` is valid for reads after `cursor_pos`.
                let p = unsafe { *pt };
                let hwnd = crate::window::game_window() as HWND;
                if should_convert_physical_cursor_pos(rc, (p.x, p.y), !hwnd.is_null()) {
                    logical_to_physical_point(hwnd, pt);
                }
            }
            return rc;
        }
        // SAFETY: `h` is the live detour target for `GetPhysicalCursorPos`.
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
        // SAFETY: `h` is the live detour target for `GetCursorInfo`.
        let rc = DETOURS.cursor_info.call_or(0, |h| unsafe { h.call(ci) });
        if rc != 0 && ours() && !ci.is_null() {
            let _err = LastErrorGuard::new();
            let mut pt = POINT { x: 0, y: 0 };
            // SAFETY: `pt` is a valid writable `POINT` on the stack.
            if unsafe { super::super::cursor_pos(&mut pt) } != 0 {
                // SAFETY: Non-null `ci` points to a valid writable `CursorInfo`.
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
            // SAFETY: Non-null `ci` was populated by a successful `GetCursorInfo` call.
            let os_flags = unsafe { (*ci).flags };
            // SAFETY: Non-null `ci` was populated by a successful `GetCursorInfo` call.
            let os_cursor = unsafe { (*ci).cursor };
            let default_cursor = if os_cursor == 0
                && show_count >= 0
                && (!has_shape || (!hidden_shape && shape_handle == 0))
            {
                // SAFETY: Loading the standard system cursor `IDC_ARROW` with null instance.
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
            // SAFETY: Non-null `ci` points to a valid writable `CursorInfo`.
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
            // SAFETY: `h` is the live detour target for `ShowCursor`.
            return DETOURS.show_cursor.call_or(0, |h| unsafe { h.call(show) });
        }
        let (count, hidden) = {
            let mut own = crate::sys::lock(&STATE.own);
            step_show_count(&mut own.show_count, show != 0)
        };
        if STATE.hidden.swap(hidden, Ordering::Relaxed) != hidden {
            if !STATE.log_once.show_cursor.swap(true, Ordering::Relaxed) {
                log!("input: the game hides its cursor (ShowCursor): its own display count stays separate, and the session hides the pointer while its pane has focus");
            }
            publish_own();
            crate::ipc::send(peerparty_protocol::ipc::HookMsg::CursorHide { hidden });
        }
        count
    }
}

pub(super) fn record_cursor_shape(cursor: isize) {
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
        // SAFETY: `CopyIcon` safely returns null if `cursor` is not a valid icon/cursor handle.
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
            own.held_copies
                .get_mut(slot)
                .map_or(0, |entry| std::mem::replace(entry, held))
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
        // SAFETY: `evicted` is an owned duplicate previously created by `CopyIcon`.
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
        publish_own();
        crate::ipc::send(peerparty_protocol::ipc::HookMsg::CursorShape {
            handle: copy.shape_handle,
        });
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_cursor(cursor: isize) -> isize {
        SYNTH_SETCURSOR_HIT.with(|f| f.set(true));
        // SAFETY: `h` is the live detour target for `SetCursor`.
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
        // SAFETY: `h` is the live detour target for `DestroyCursor`.
        let rc = DETOURS.destroy_cursor.call_or(0, |h| unsafe { h.call(cursor) });
        if rc != 0 && !IN_OWN_DESTROY.with(Cell::get) {
            STATE.destroy_gen.fetch_add(1, Ordering::Relaxed);
        }
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn destroy_icon(icon: isize) -> i32 {
        // SAFETY: `h` is the live detour target for `DestroyIcon`.
        let rc = DETOURS.destroy_icon.call_or(0, |h| unsafe { h.call(icon) });
        if rc != 0 && !IN_OWN_DESTROY.with(Cell::get) {
            STATE.destroy_gen.fetch_add(1, Ordering::Relaxed);
        }
        rc
    }
}

/// The cursor calls, in user32 (`hook_kbm`).
pub(in crate::input) fn hook() -> usize {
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
