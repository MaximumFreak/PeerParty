use super::*;

pub(super) const WM_KEYDOWN: u32 = 0x0100;
pub(super) const WM_SYSKEYDOWN: u32 = 0x0104;

/// Pure helper: whether `TranslateMessage` should leave message `msg` alone: a key the
/// session's window forwarded (`session::FORWARDED_KEY`), which came with its character
/// already.
pub fn forwarded_key(msg: u32, lparam: isize) -> bool {
    matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN)
        && lparam & peerparty_protocol::session::FORWARDED_KEY != 0
}

crate::sys::ffi::ffi_fn! {
    /// A forwarded key isn't made into a second character; it's "translated" all the same
    /// (what `TranslateMessage` says for any key message).
    pub(super) unsafe extern "system" fn detour_translate_message(msg: *const Msg) -> i32 {
        if !msg.is_null() {
            // SAFETY: msg is non-null and points to a valid Win32 MSG provided by the caller.
            let (m, l) = unsafe { ((*msg).message, (*msg).lparam) };
            if forwarded_key(m, l) {
                return 1;
            }
        }
        TRANSLATE.get().map_or(0, |h| {
            // SAFETY: Forwarding original MSG pointer to the detoured TranslateMessage.
            unsafe { h.call(msg) }
        })
    }
}

pub(super) const TME_LEAVE: u32 = 0x0002;
pub(super) const TME_QUERY: u32 = 0x4000_0000;
pub(super) const TME_CANCEL: u32 = 0x8000_0000;

/// Pure helper: what's left of a `TrackMouseEvent` request in a split-screen copy: no
/// "the mouse left" notice (the real mouse is over the session's window, so Windows
/// would send it at once and the game would think the mouse is outside it). None when
/// nothing is left to ask for.
pub fn track_mouse_flags(flags: u32, focus_spoof: bool) -> Option<u32> {
    if !focus_spoof || flags & (TME_QUERY | TME_CANCEL) != 0 || flags & TME_LEAVE == 0 {
        return Some(flags);
    }
    let rest = flags & !TME_LEAVE;
    // TME_NONCLIENT alone qualifies TME_LEAVE / TME_HOVER: nothing left without them.
    (rest & 0x0001 != 0).then_some(rest)
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_track_mouse(t: *mut TrackMouse) -> i32 {
        let Some(h) = TRACK_MOUSE.get() else { return 0 };
        if t.is_null() {
            // SAFETY: Forwarding null pointer to TrackMouseEvent so it sets the standard error.
            return unsafe { h.call(t) };
        }
        // SAFETY: t is non-null and points to a caller-supplied TRACKMOUSEEVENT structure.
        let size = unsafe { (*t).size } as usize;
        if size != std::mem::size_of::<TrackMouse>() {
            // SAFETY: Forwarding original pointer with unexpected size to TrackMouseEvent.
            return unsafe { h.call(t) };
        }
        // SAFETY: t is non-null and its size matches TrackMouse.
        let flags = unsafe { (*t).flags };
        match track_mouse_flags(flags, STATE.focus_spoof.load(Ordering::Relaxed)) {
            Some(f) if f == flags => {
                // SAFETY: Forwarding unchanged TRACKMOUSEEVENT to the detoured TrackMouseEvent.
                unsafe { h.call(t) }
            }
            Some(f) => {
                // SAFETY: t is non-null and its size matches TrackMouse.
                let (hwnd, hover_time) = unsafe { ((*t).hwnd, (*t).hover_time) };
                let mut copy = TrackMouse {
                    size: std::mem::size_of::<TrackMouse>() as u32,
                    flags: f,
                    hwnd,
                    hover_time,
                };
                // SAFETY: copy is a valid local TrackMouse passed for the synchronous call.
                unsafe { h.call(&mut copy) }
            }
            None => 1,
        }
    }
}

/// What mouse and key input a split-screen copy's game window was handed
/// (`DispatchMessageW` / `DispatchMessageA`), for its log (`log_mouse`, with the frame
/// rate): plain mouse messages, pointer messages, "the mouse left", key downs, Raw Input,
/// and the last mouse position given.
struct MessageCounters {
    mouse_moves: AtomicUsize,
    mouse_buttons: AtomicUsize,
    pointer_msgs: AtomicUsize,
    mouse_leaves: AtomicUsize,
    key_downs: AtomicUsize,
    raw_msgs: AtomicUsize,
    last_move: AtomicUsize,
}

impl MessageCounters {
    const fn new() -> Self {
        Self {
            mouse_moves: AtomicUsize::new(0),
            mouse_buttons: AtomicUsize::new(0),
            pointer_msgs: AtomicUsize::new(0),
            mouse_leaves: AtomicUsize::new(0),
            key_downs: AtomicUsize::new(0),
            raw_msgs: AtomicUsize::new(0),
            last_move: AtomicUsize::new(usize::MAX),
        }
    }
}

static COUNTERS: MessageCounters = MessageCounters::new();

pub(super) fn count_dispatched(msg: *const Msg) {
    if STATE.focus_spoof.load(Ordering::Relaxed) && !msg.is_null() {
        // SAFETY: msg is non-null and points to a valid Win32 MSG provided by DispatchMessage.
        let (m, l) = unsafe { ((*msg).message, (*msg).lparam) };
        match m {
            0x0200 => {
                COUNTERS.mouse_moves.fetch_add(1, Ordering::Relaxed);
                COUNTERS
                    .last_move
                    .store(l as u32 as usize, Ordering::Relaxed);
            }
            0x0201..=0x020D => {
                COUNTERS.mouse_buttons.fetch_add(1, Ordering::Relaxed);
            }
            0x0241..=0x0251 => {
                COUNTERS.pointer_msgs.fetch_add(1, Ordering::Relaxed);
            }
            0x02A3 => {
                COUNTERS.mouse_leaves.fetch_add(1, Ordering::Relaxed);
            }
            0x0100 | 0x0104 => {
                COUNTERS.key_downs.fetch_add(1, Ordering::Relaxed);
            }
            0x00FF => {
                COUNTERS.raw_msgs.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

fn dispatch_impl(cell: &DetourSlot<DispatchMessageFn>, msg: *const Msg) -> isize {
    if !msg.is_null() {
        // SAFETY: msg is non-null and points to a valid Win32 MSG provided by the caller.
        let (message, wparam) = unsafe { ((*msg).message, (*msg).wparam) };
        if crate::input::should_suppress_key_msg(message, wparam) {
            return 0;
        }
    }
    count_dispatched(msg);
    cell.call_or(0, |h| {
        // SAFETY: Forwarding original MSG pointer to the detoured DispatchMessageA/W.
        unsafe { h.call(msg) }
    })
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_dispatch_w(msg: *const Msg) -> isize {
        dispatch_impl(&DISPATCH_W, msg)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_dispatch_a(msg: *const Msg) -> isize {
        dispatch_impl(&DISPATCH_A, msg)
    }
}

pub(super) const PM_REMOVE: u32 = 0x0001;
pub(super) const WM_MOUSEMOVE_ID: u32 = 0x0200;

thread_local! {
    /// Last `(hwnd, lparam)` refreshed by `refresh_dequeued_mouse_move` on this thread so
    /// `focus_proc` skips a redundant second `on_forwarded_mouse_move` when the same
    /// `WM_MOUSEMOVE` goes straight into `DispatchMessage`.
    static LAST_DEQUEUED_MOVE: std::cell::Cell<Option<(usize, isize)>> =
        const { std::cell::Cell::new(None) };
}

/// Returns `true` if the exact same `(hwnd, lparam)` `WM_MOUSEMOVE` was just refreshed
/// on dequeue on this thread, and always clears the cached entry.
pub(super) fn take_dequeued_mouse_move(hwnd: usize, lparam: isize) -> bool {
    LAST_DEQUEUED_MOVE.with(|c| c.take() == Some((hwnd, lparam)))
}

/// Clears any cached dequeued `WM_MOUSEMOVE` on this thread so a stale entry never
/// suppresses a later `WM_MOUSEMOVE` with matching coordinates.
pub(super) fn clear_dequeued_mouse_move() {
    LAST_DEQUEUED_MOVE.with(|c| {
        if c.get().is_some() {
            c.set(None);
        }
    });
}

/// When a split-screen game consumes `WM_MOUSEMOVE` directly in `PeekMessage` / `GetMessage`
/// (bypassing `DispatchMessage` / `focus_proc`), acknowledge `CursorChannel` and refresh
/// `lparam` from the live projected cursor so coalescing never stalls.
///
/// # Safety
/// If non-null, `msg` must be valid for reads and writes of a `Msg`.
pub(super) unsafe fn refresh_dequeued_mouse_move(msg: *mut Msg) {
    if !STATE.focus_spoof.load(Ordering::Relaxed) || msg.is_null() {
        clear_dequeued_mouse_move();
        return;
    }
    // SAFETY: Caller guarantees non-null msg is valid for read and write.
    let m = unsafe { &mut *msg };
    if m.message == WM_MOUSEMOVE_ID && m.hwnd != 0 {
        let _err = LastErrorGuard::new();
        m.lparam = crate::input::on_forwarded_mouse_move(m.hwnd, m.lparam);
        LAST_DEQUEUED_MOVE.with(|c| c.set(Some((m.hwnd as usize, m.lparam))));
    } else {
        clear_dequeued_mouse_move();
    }
}

fn peek_message_impl(
    cell: &DetourSlot<PeekMessageFn>,
    msg: *mut Msg,
    hwnd: isize,
    min: u32,
    max: u32,
    remove: u32,
) -> i32 {
    let rc = cell.call_or(0, |h| {
        // SAFETY: Forwarding original arguments to the detoured PeekMessageA/W.
        unsafe { h.call(msg, hwnd, min, max, remove) }
    });
    if rc != 0 && (remove & PM_REMOVE) != 0 {
        // SAFETY: PeekMessage returned nonzero, so msg was populated by Win32.
        unsafe { refresh_dequeued_mouse_move(msg) };
    }
    rc
}

fn get_message_impl(
    cell: &DetourSlot<GetMessageFn>,
    msg: *mut Msg,
    hwnd: isize,
    min: u32,
    max: u32,
) -> i32 {
    let rc = cell.call_or(-1, |h| {
        // SAFETY: Forwarding original arguments to the detoured GetMessageA/W.
        unsafe { h.call(msg, hwnd, min, max) }
    });
    if rc > 0 {
        // SAFETY: GetMessage returned > 0, so msg was populated by Win32.
        unsafe { refresh_dequeued_mouse_move(msg) };
    }
    rc
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_peek_message_w(msg: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> i32 {
        peek_message_impl(&PEEK_MSG_W, msg, hwnd, min, max, remove)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_peek_message_a(msg: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> i32 {
        peek_message_impl(&PEEK_MSG_A, msg, hwnd, min, max, remove)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_message_w(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32 {
        get_message_impl(&GET_MSG_W, msg, hwnd, min, max)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_message_a(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32 {
        get_message_impl(&GET_MSG_A, msg, hwnd, min, max)
    }
}

/// Pure helper: whether `pt` lies inside `rect` (Win32 right/bottom exclusive).
pub(super) fn point_in_rect(pt: POINT, r: RECT) -> bool {
    pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
}

crate::sys::ffi::ffi_fn! {
    /// In split screen, the session compositor window sits in front of the game window, so
    /// `WindowFromPoint(GetCursorPos())` would return the compositor HWND instead of the game's
    /// own window. Games that gate hover/cursor rendering on `WindowFromPoint` then ignore the
    /// mouse. Return the game's primary window whenever `pt` lands inside its screen rect.
    pub(super) unsafe extern "system" fn detour_window_from_point(pt: POINT) -> isize {
        if STATE.focus_spoof.load(Ordering::Relaxed) {
            let game = live_primary();
            if game != 0 {
                let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                // SAFETY: r is a valid local output RECT; game is validated by live_primary().
                let got_rect = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(game as HWND, &mut r) };
                if got_rect != 0 && point_in_rect(pt, r) {
                    crate::log_throttled!(1, |_| {
                        log!("window: WindowFromPoint({}, {}) spoofed to game window 0x{game:x} (compositor sits in front)", pt.x, pt.y);
                    });
                    return game;
                }
            }
        }
        WINDOW_FROM_POINT.get().map_or(0, |h| {
            // SAFETY: Forwarding original POINT to the detoured WindowFromPoint.
            unsafe { h.call(pt) }
        })
    }
}

pub(super) fn spoof_child_hit(parent: isize, pt: POINT, real: isize) -> isize {
    if real != 0 || !STATE.focus_spoof.load(Ordering::Relaxed) || parent == 0 {
        return real;
    }
    let game = live_primary();
    if parent == game {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: r is a valid local output RECT; parent matches live_primary().
        let got_rect = unsafe { GetClientRect(parent as HWND, &mut r) };
        if got_rect != 0 && point_in_rect(pt, r) {
            return parent;
        }
    }
    real
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_child_window_from_point(parent: isize, pt: POINT) -> isize {
        let real = CHILD_WINDOW_FROM_POINT.get().map_or(0, |h| {
            // SAFETY: Forwarding original arguments to the detoured ChildWindowFromPoint.
            unsafe { h.call(parent, pt) }
        });
        spoof_child_hit(parent, pt, real)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_child_window_from_point_ex(parent: isize, pt: POINT, flags: u32) -> isize {
        let real = CHILD_WINDOW_FROM_POINT_EX.get().map_or(0, |h| {
            // SAFETY: Forwarding original arguments to the detoured ChildWindowFromPointEx.
            unsafe { h.call(parent, pt, flags) }
        });
        spoof_child_hit(parent, pt, real)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_real_child_window_from_point(parent: isize, pt: POINT) -> isize {
        let real = REAL_CHILD_WINDOW_FROM_POINT.get().map_or(0, |h| {
            // SAFETY: Forwarding original arguments to the detoured RealChildWindowFromPoint.
            unsafe { h.call(parent, pt) }
        });
        spoof_child_hit(parent, pt, real)
    }
}

crate::sys::ffi::ffi_fn! {
    /// `SetCapture` fails silently for background windows when the compositor holds foreground,
    /// breaking click-and-hold movement and dragging. Track virtual capture per thread (matching
    /// Win32's thread-local capture semantics) while focus-spoofing is active.
    pub(super) unsafe extern "system" fn detour_set_capture(hwnd: isize) -> isize {
        if hwnd == 0 {
            // Clear virtual capture before calling Win32 so synchronous WM_CAPTURECHANGED(0)
            // passes through and re-entrant SetCapture in the handler isn't clobbered.
            let prev = VIRTUAL_CAPTURE.with(|c| c.replace(0));
            let real = SET_CAPTURE.get().map_or(0, |h| {
                // SAFETY: Forwarding null HWND to the detoured SetCapture.
                unsafe { h.call(0) }
            });
            if !STATE.focus_spoof.load(Ordering::Relaxed) {
                return real;
            }
            return if real != 0 { real } else { prev };
        }
        let real = SET_CAPTURE.get().map_or(0, |h| {
            // SAFETY: Forwarding original HWND to the detoured SetCapture.
            unsafe { h.call(hwnd) }
        });
        if !STATE.focus_spoof.load(Ordering::Relaxed) {
            return real;
        }
        // SAFETY: IsWindow safely validates whether hwnd refers to a live window.
        if real == 0 && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(hwnd as HWND) } == 0 {
            return 0;
        }
        let prev = VIRTUAL_CAPTURE.with(|c| c.replace(hwnd));
        if real != 0 { real } else { prev }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_capture() -> isize {
        let real = GET_CAPTURE.get().map_or(0, |h| {
            // SAFETY: Forwarding call to the detoured GetCapture.
            unsafe { h.call() }
        });
        if real != 0 || !STATE.focus_spoof.load(Ordering::Relaxed) {
            return real;
        }
        let h = VIRTUAL_CAPTURE.with(|c| c.get());
        // SAFETY: IsWindow safely validates whether h refers to a live window.
        if h != 0 && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(h as HWND) } == 0 {
            VIRTUAL_CAPTURE.with(|c| c.set(0));
            return 0;
        }
        h
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_release_capture() -> i32 {
        // Clear virtual capture before calling Win32 so synchronous WM_CAPTURECHANGED(0)
        // passes through and re-entrant SetCapture in the handler isn't clobbered.
        let had = VIRTUAL_CAPTURE.with(|c| c.replace(0)) != 0;
        let real = RELEASE_CAPTURE.get().map_or(0, |h| {
            // SAFETY: Forwarding call to the detoured ReleaseCapture.
            unsafe { h.call() }
        });
        if !STATE.focus_spoof.load(Ordering::Relaxed) {
            return real;
        }
        if real != 0 || had { 1 } else { 0 }
    }
}

/// Into the log: the mouse and key input the game window was handed since the last time,
/// where the last mouse move said the mouse is, and where the game finds the cursor.
pub fn log_mouse() {
    if !STATE.focus_spoof.load(Ordering::Relaxed) {
        return;
    }
    let take = |a: &AtomicUsize| a.swap(0, Ordering::Relaxed);
    let (moves, buttons, pointer, leaves, keys, raw) = (
        take(&COUNTERS.mouse_moves),
        take(&COUNTERS.mouse_buttons),
        take(&COUNTERS.pointer_msgs),
        take(&COUNTERS.mouse_leaves),
        take(&COUNTERS.key_downs),
        take(&COUNTERS.raw_msgs),
    );
    let last = COUNTERS.last_move.load(Ordering::Relaxed);
    let at = if last == usize::MAX {
        "none".to_string()
    } else {
        format!("({}, {})", last as u16 as i16, (last >> 16) as u16 as i16)
    };
    let mut cursor = POINT_ZERO;
    // SAFETY: cursor is a valid local output POINT for GetCursorPos.
    let got =
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cursor) } != 0;
    let hwnd = STATE.primary_hwnd.load(Ordering::Relaxed);
    let mut client = POINT_ZERO;
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if hwnd != 0 {
        // SAFETY: client and rc are valid local output buffers; Win32 validates hwnd.
        unsafe {
            windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd as HWND, &mut client);
            GetClientRect(hwnd as HWND, &mut rc);
        }
    }
    log!(
        "window: the game window got {moves} mouse moves (the last at {at}), {buttons} mouse buttons, {pointer} pointer messages, {leaves} mouse-left notices, {keys} key downs, {raw} Raw Input messages; GetCursorPos says {} and its client area is {}x{} at ({}, {})",
        if got {
            format!("({}, {})", cursor.x, cursor.y)
        } else {
            "nothing".into()
        },
        rc.right,
        rc.bottom,
        client.x,
        client.y
    );
}

const WM_KEYUP_ID: u32 = 0x0101;
const WM_LBUTTONDOWN_ID: u32 = 0x0201;
const WM_LBUTTONUP_ID: u32 = 0x0202;
const WM_RBUTTONDOWN_ID: u32 = 0x0204;
const WM_RBUTTONUP_ID: u32 = 0x0205;
const WM_MBUTTONDOWN_ID: u32 = 0x0207;
const WM_MBUTTONUP_ID: u32 = 0x0208;
const WM_MOUSEWHEEL_ID: u32 = 0x020A;
const WM_XBUTTONDOWN_ID: u32 = 0x020B;
const WM_XBUTTONUP_ID: u32 = 0x020C;

/// Converts PeerParty `MOUSE_*` button bits into Win32 `MK_*` `wParam` flags.
pub(crate) fn mk_wparam(buttons: u32) -> usize {
    use peerparty_protocol::input_shm::{
        MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2,
    };
    let mut mk = 0usize;
    if buttons & MOUSE_LEFT != 0 {
        mk |= 0x0001; // MK_LBUTTON
    }
    if buttons & MOUSE_RIGHT != 0 {
        mk |= 0x0002; // MK_RBUTTON
    }
    if buttons & MOUSE_MIDDLE != 0 {
        mk |= 0x0010; // MK_MBUTTON
    }
    if buttons & MOUSE_X1 != 0 {
        mk |= 0x0020; // MK_XBUTTON1
    }
    if buttons & MOUSE_X2 != 0 {
        mk |= 0x0040; // MK_XBUTTON2
    }
    mk
}

/// Clamps an `i32` value to `i16` range so large coordinates or wheel deltas saturate
/// instead of wrapping and flipping sign when packed into Win32 `WPARAM`/`LPARAM`.
pub(crate) fn clamp_i16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// Packs signed `(x, y)` coordinates into a Win32 mouse message `LPARAM`.
pub(crate) fn point_lparam(x: i32, y: i32) -> isize {
    ((clamp_i16(x) as u16 as u32) | ((clamp_i16(y) as u16 as u32) << 16)) as isize
}

/// Maps a PeerParty `MOUSE_*` button bit + press/release state to `(WM_*BUTTON*, extra_wparam)`.
pub(crate) fn mouse_button_msg(bit: u32, down: bool) -> Option<(u32, usize)> {
    use peerparty_protocol::input_shm::{
        MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2,
    };
    match bit {
        MOUSE_LEFT => Some((
            if down {
                WM_LBUTTONDOWN_ID
            } else {
                WM_LBUTTONUP_ID
            },
            0,
        )),
        MOUSE_RIGHT => Some((
            if down {
                WM_RBUTTONDOWN_ID
            } else {
                WM_RBUTTONUP_ID
            },
            0,
        )),
        MOUSE_MIDDLE => Some((
            if down {
                WM_MBUTTONDOWN_ID
            } else {
                WM_MBUTTONUP_ID
            },
            0,
        )),
        MOUSE_X1 => Some((
            if down {
                WM_XBUTTONDOWN_ID
            } else {
                WM_XBUTTONUP_ID
            },
            1 << 16,
        )),
        MOUSE_X2 => Some((
            if down {
                WM_XBUTTONDOWN_ID
            } else {
                WM_XBUTTONUP_ID
            },
            2 << 16,
        )),
        _ => None,
    }
}

/// Maps sided modifier virtual-key codes (`VK_LSHIFT`/`VK_RSHIFT`, etc.) to their generic
/// `WM_KEYDOWN`/`WM_KEYUP` `wParam` equivalents (`VK_SHIFT`/`VK_CONTROL`/`VK_MENU`).
pub(crate) fn key_wparam(vk: u8) -> usize {
    match vk {
        0xA0 | 0xA1 => 0x10, // VK_SHIFT
        0xA2 | 0xA3 => 0x11, // VK_CONTROL
        0xA4 | 0xA5 => 0x12, // VK_MENU
        _ => usize::from(vk),
    }
}

/// Builds a Win32 `WM_KEYDOWN` / `WM_KEYUP` `LPARAM` from a virtual key and scan code.
/// Leaves `FORWARDED_KEY` clear so `TranslateMessage` still generates `WM_CHAR`.
pub(crate) fn key_lparam(vk: u8, scan: u32, down: bool) -> isize {
    let extended = matches!(
        vk,
        0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C | 0x6F | 0xA3 | 0xA5
    );
    let mut lp = 1u32 | ((scan & 0xff) << 16);
    if extended {
        lp |= 1 << 24;
    }
    if !down {
        lp |= (1 << 30) | (1 << 31);
    }
    lp as usize as isize
}

/// Injects mouse or keyboard input forwarded by a non-Windows compositor (Linux X11/Wayland)
/// into the primary game window's Win32 message queue (`PostMessageW`).
pub fn post_forwarded_input(ev: peerparty_protocol::ipc::WinInput) {
    use peerparty_protocol::ipc::WinInput;
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::MapVirtualKeyW;
    use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

    let hwnd = live_primary();
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    match ev {
        WinInput::MouseMove { x, y, buttons } => {
            // SAFETY: PostMessageW validates the HWND; mouse move carries no pointers.
            unsafe { PostMessageW(h, WM_MOUSEMOVE_ID, mk_wparam(buttons), point_lparam(x, y)) };
        }
        WinInput::MouseButton {
            x,
            y,
            bit,
            down,
            buttons,
        } => {
            if let Some((msg, extra)) = mouse_button_msg(bit, down) {
                // SAFETY: PostMessageW validates the HWND; mouse button message carries no pointers.
                unsafe { PostMessageW(h, msg, mk_wparam(buttons) | extra, point_lparam(x, y)) };
            }
        }
        WinInput::MouseWheel {
            x,
            y,
            delta,
            buttons,
        } => {
            let mut pt = POINT { x, y };
            // SAFETY: pt is a valid local POINT; ClientToScreen validates h.
            unsafe { ClientToScreen(h, &mut pt) };
            let wp = (((clamp_i16(delta) as u16) as usize) << 16) | mk_wparam(buttons);
            // SAFETY: PostMessageW validates the HWND; mouse wheel message carries no pointers.
            unsafe { PostMessageW(h, WM_MOUSEWHEEL_ID, wp, point_lparam(pt.x, pt.y)) };
        }
        WinInput::Key { vk, down } => {
            // SAFETY: MapVirtualKeyW takes integer parameters and cannot dereference memory.
            let scan = unsafe { MapVirtualKeyW(u32::from(vk), 0) };
            let msg = if down { WM_KEYDOWN } else { WM_KEYUP_ID };
            // SAFETY: PostMessageW validates the HWND; key message carries no pointers.
            unsafe { PostMessageW(h, msg, key_wparam(vk), key_lparam(vk, scan, down)) };
        }
    }
}
