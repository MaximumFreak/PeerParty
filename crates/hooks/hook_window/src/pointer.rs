//! The mouse as pointer messages, for a split-screen copy whose game turned it on
//! (`EnableMouseInPointer`, which Unity games call). Played alone, Windows hands such a
//! game the mouse as WM_POINTER* messages, which it reads back with `GetPointerInfo`, and
//! its menus follow those. In split screen the real mouse is over the session's window,
//! which forwards plain mouse messages (WM_MOUSEMOVE, WM_LBUTTONDOWN...): Windows makes
//! no pointer messages from posted ones, and a game told it can't have pointer messages
//! didn't go back to plain ones (its menus had no mouse at all).
//!
//! So the copy is told pointer messages are on (without asking Windows), and its game
//! window's procedure (window.rs `focus_proc`) gets each forwarded mouse message as the
//! pointer message Windows would have sent; `GetPointerInfo` (and its frame and history
//! forms), `GetPointerType` and `GetPointerCursorId` answer for that pointer as it was
//! at the message being handled.

use peerparty_core::sync::traced::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::sys::win::LastErrorGuard;

/// The pointer's id: the system mouse's own.
pub const MOUSE_ID: u32 = 1;
/// `PT_MOUSE`.
const PT_MOUSE: u32 = 4;

pub const WM_POINTERUPDATE: u32 = 0x0245;
pub const WM_POINTERDOWN: u32 = 0x0246;
pub const WM_POINTERUP: u32 = 0x0247;
pub const WM_POINTERENTER: u32 = 0x0249;
pub const WM_POINTERWHEEL: u32 = 0x024E;
pub const WM_POINTERHWHEEL: u32 = 0x024F;

// POINTER_FLAG_*.
const NEW: u32 = 0x1;
const INRANGE: u32 = 0x2;
const INCONTACT: u32 = 0x4;
const FIRSTBUTTON: u32 = 0x10;
const PRIMARY: u32 = 0x2000;
const DOWN: u32 = 0x1_0000;
const UPDATE: u32 = 0x2_0000;
const UP: u32 = 0x4_0000;
const WHEEL: u32 = 0x8_0000;
const HWHEEL: u32 = 0x10_0000;

const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_RBUTTONDBLCLK: u32 = 0x0206;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MBUTTONUP: u32 = 0x0208;
const WM_MBUTTONDBLCLK: u32 = 0x0209;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_XBUTTONDOWN: u32 = 0x020B;
const WM_XBUTTONUP: u32 = 0x020C;
const WM_XBUTTONDBLCLK: u32 = 0x020D;
const WM_MOUSEHWHEEL: u32 = 0x020E;

/// Whether forwarded mouse messages go to the game as pointer messages.
pub fn on() -> bool {
    STATE.on.load(Ordering::Relaxed)
}

/// The pointer as the forwarded mouse messages left it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pointer {
    /// On screen.
    pub x: i32,
    pub y: i32,
    /// Buttons down: left, right, middle, X1, X2 (bits 0 to 4).
    pub buttons: u32,
    /// `POINTER_FLAGS` of the last message.
    pub flags: u32,
    /// `POINTER_BUTTON_CHANGE_TYPE` of the last message.
    pub change: u32,
    /// The wheel's delta of the last message (0 when it wasn't the wheel's).
    pub wheel: i32,
    pub frame: u32,
    /// A pointer message has been made (the first one says the pointer entered).
    pub entered: bool,
    /// Shift and Ctrl as the mouse message had them (`MK_SHIFT`, `MK_CONTROL`: the same
    /// bits as `POINTER_MOD_SHIFT`, `POINTER_MOD_CTRL`).
    pub keys: u32,
}

/// `MK_SHIFT | MK_CONTROL`.
const MODS: usize = 0x4 | 0x8;

/// Which button a mouse message is about (0 left .. 4 X2), and whether it went down.
fn button_of(m: u32, w: usize) -> Option<(u32, bool)> {
    let x = if (w >> 16) & 0xffff == 2 { 4 } else { 3 };
    Some(match m {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => (0, true),
        WM_LBUTTONUP => (0, false),
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => (1, true),
        WM_RBUTTONUP => (1, false),
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => (2, true),
        WM_MBUTTONUP => (2, false),
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => (x, true),
        WM_XBUTTONUP => (x, false),
        _ => return None,
    })
}

/// Whether `m` is a mouse message pointer mode makes pointer messages of.
fn is_mouse(m: u32, w: usize) -> bool {
    matches!(m, WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_MOUSEHWHEEL) || button_of(m, w).is_some()
}

/// Fixed-capacity stack buffer for pointer messages produced from a single Win32 mouse
/// message (at most `WM_POINTERENTER` followed by the event message).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranslatedMsgs {
    items: [(u32, usize, isize, Pointer); 2],
    len: usize,
}

impl TranslatedMsgs {
    const fn new() -> Self {
        Self {
            items: [(0, 0, 0, NO_POINTER); 2],
            len: 0,
        }
    }

    fn push(&mut self, item: (u32, usize, isize, Pointer)) {
        if let Some(slot) = self.items.get_mut(self.len) {
            *slot = item;
            self.len += 1;
        }
    }

    pub fn as_slice(&self) -> &[(u32, usize, isize, Pointer)] {
        self.items.get(..self.len).unwrap_or(&[])
    }
}

/// Pure helper: the pointer messages mouse message `m` (`w`, at screen point `(x, y)`)
/// becomes, as Windows sends them for a mouse in pointer mode, each with the pointer as
/// `GetPointerInfo` reads it while that message is handled, with `p` moved on. None for
/// a message that isn't the mouse's.
pub fn translate(p: &mut Pointer, m: u32, w: usize, x: i32, y: i32) -> Option<TranslatedMsgs> {
    let is_wheel = matches!(m, WM_MOUSEWHEEL | WM_MOUSEHWHEEL);
    if !is_mouse(m, w) {
        return None;
    }
    let mut out = TranslatedMsgs::new();
    // The wheel's low word has the keys too, as the buttons' do.
    p.keys = (w & MODS) as u32;
    let cx = x.clamp(i16::MIN as i32, i16::MAX as i32) as i16 as u16 as u32;
    let cy = y.clamp(i16::MIN as i32, i16::MAX as i32) as i16 as u16 as u32;
    let lp = (cx | (cy << 16)) as isize;
    let mut first = 0;
    if !p.entered {
        p.entered = true;
        first = NEW;
    }
    p.x = x;
    p.y = y;
    p.frame = p.frame.wrapping_add(1);
    p.wheel = 0;
    p.change = 0;
    let before = p.buttons;
    let msg = if let Some((b, down)) = button_of(m, w) {
        if down {
            p.buttons |= 1 << b;
        } else {
            p.buttons &= !(1 << b);
        }
        // POINTER_CHANGE_FIRSTBUTTON_DOWN is 1, its UP 2, then the second's...
        if p.buttons != before {
            p.change = b * 2 + if down { 1 } else { 2 };
        }
        if before == 0 && p.buttons != 0 {
            WM_POINTERDOWN
        } else if before != 0 && p.buttons == 0 {
            WM_POINTERUP
        } else {
            WM_POINTERUPDATE
        }
    } else if is_wheel {
        p.wheel = i32::from(((w >> 16) & 0xffff) as u16 as i16);
        if m == WM_MOUSEWHEEL {
            WM_POINTERWHEEL
        } else {
            WM_POINTERHWHEEL
        }
    } else {
        WM_POINTERUPDATE
    };
    let held = (0..5)
        .filter(|b| p.buttons & (1 << b) != 0)
        .fold(0, |a, b| a | (FIRSTBUTTON << b));
    let contact = if p.buttons != 0 { INCONTACT } else { 0 };
    let kind = match msg {
        WM_POINTERDOWN => DOWN,
        WM_POINTERUP => UP,
        WM_POINTERWHEEL => WHEEL,
        WM_POINTERHWHEEL => HWHEEL,
        _ => UPDATE,
    };
    p.flags = first | INRANGE | PRIMARY | contact | held | kind;
    if first != 0 {
        // Entering: in range, nothing down or changing yet (the message after says that).
        let enter = Pointer {
            flags: first | INRANGE | PRIMARY,
            buttons: before,
            change: 0,
            wheel: 0,
            ..*p
        };
        out.push((
            WM_POINTERENTER,
            (MOUSE_ID as usize) | (((first | INRANGE | PRIMARY) as usize) << 16),
            lp,
            enter,
        ));
    }
    let high = if is_wheel {
        (p.wheel as u16) as usize
    } else {
        (p.flags & 0xffff) as usize
    };
    out.push((msg, (MOUSE_ID as usize) | (high << 16), lp, *p));
    Some(out)
}

const NO_POINTER: Pointer = Pointer {
    x: 0,
    y: 0,
    buttons: 0,
    flags: 0,
    change: 0,
    wheel: 0,
    frame: 0,
    entered: false,
    keys: 0,
};
/// Consolidated runtime state for mouse-to-pointer message translation.
///
/// Lock discipline:
/// - `pointer` and `shown` are independent leaf mutexes (`pointer.pointer` and
///   `pointer.shown`); never hold both at the same time, and never call into Win32 or
///   window procedures while holding either.
/// - `on` and `target` are lock-free atomics (`Relaxed`) on the window-message hot path.
struct PointerState {
    /// The game asked for pointer messages and was told it has them.
    on: AtomicBool,
    /// The pointer as the forwarded messages moved it on.
    pointer: Mutex<Pointer>,
    /// The pointer as the message being handled has it (`show`): what `GetPointerInfo` says.
    shown: Mutex<Pointer>,
    target: AtomicUsize,
}

impl PointerState {
    const fn new() -> Self {
        Self {
            on: AtomicBool::new(false),
            pointer: Mutex::new("pointer.pointer", NO_POINTER),
            shown: Mutex::new("pointer.shown", NO_POINTER),
            target: AtomicUsize::new(0),
        }
    }
}

static STATE: PointerState = PointerState::new();

/// The game window is about to handle a pointer message made with pointer `p`.
pub fn show(p: Pointer) {
    *lock_ordered(&STATE.shown, LockLevel::Input, "pointer.shown") = p;
}

/// Mouse message `m` the game window `h` got as the pointer messages it stands for
/// (its point is in `h`'s client area, the wheel's on screen), each with the pointer
/// to `show` while it's handled. None: hand it on as it is.
pub fn convert(
    h: windows_sys::Win32::Foundation::HWND,
    m: u32,
    w: usize,
    l: isize,
) -> Option<TranslatedMsgs> {
    // Every message the window gets comes here: the cheap checks first.
    if !on() || !is_mouse(m, w) {
        return None;
    }
    let mut pt = windows_sys::Win32::Foundation::POINT {
        x: i32::from(l as u16 as i16),
        y: i32::from((l >> 16) as u16 as i16),
    };
    if !matches!(m, WM_MOUSEWHEEL | WM_MOUSEHWHEEL) {
        // SAFETY: pt is a valid local POINT; ClientToScreen validates h.
        unsafe { windows_sys::Win32::Graphics::Gdi::ClientToScreen(h, &mut pt) };
    }
    STATE.target.store(h as usize, Ordering::Relaxed);
    translate(
        &mut lock_ordered(&STATE.pointer, LockLevel::Input, "pointer.pointer"),
        m,
        w,
        pt.x,
        pt.y,
    )
}

/// Win32 `POINTER_INFO`.
#[repr(C)]
struct PointerInfo {
    kind: u32,
    id: u32,
    frame: u32,
    flags: u32,
    device: isize,
    hwnd: isize,
    pixel: [i32; 2],
    himetric: [i32; 2],
    pixel_raw: [i32; 2],
    himetric_raw: [i32; 2],
    time: u32,
    history: u32,
    input_data: i32,
    key_states: u32,
    performance_count: u64,
    change: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
}

type GetInfo = unsafe extern "system" fn(u32, *mut PointerInfo) -> i32;
/// `GetPointerFrameInfo` / `GetPointerInfoHistory`: an id, a count in and out, the array.
type GetMany = unsafe extern "system" fn(u32, *mut u32, *mut PointerInfo) -> i32;
type GetCursorId = unsafe extern "system" fn(u32, *mut u32) -> i32;
type GetType = unsafe extern "system" fn(u32, *mut u32) -> i32;
type GetOther = unsafe extern "system" fn(u32, *mut u8) -> i32;
type Enable = unsafe extern "system" fn(i32) -> i32;
type IsOn = unsafe extern "system" fn() -> i32;

/// Armed `user32` pointer API detours (`DetourSlot`, write-once during `arm`, lock-free on read).
struct PointerHooks {
    get_info: DetourSlot<GetInfo>,
    get_frame: DetourSlot<GetMany>,
    get_history: DetourSlot<GetMany>,
    get_cursor_id: DetourSlot<GetCursorId>,
    get_type: DetourSlot<GetType>,
    get_pen: DetourSlot<GetOther>,
    get_touch: DetourSlot<GetOther>,
    enable: DetourSlot<Enable>,
    is_on: DetourSlot<IsOn>,
}

impl PointerHooks {
    const fn new() -> Self {
        Self {
            get_info: DetourSlot::new(),
            get_frame: DetourSlot::new(),
            get_history: DetourSlot::new(),
            get_cursor_id: DetourSlot::new(),
            get_type: DetourSlot::new(),
            get_pen: DetourSlot::new(),
            get_touch: DetourSlot::new(),
            enable: DetourSlot::new(),
            is_on: DetourSlot::new(),
        }
    }
}

static HOOKS: PointerHooks = PointerHooks::new();

crate::sys::ffi::ffi_fn! {
    /// A split-screen copy (`window::focus_spoofed`) asking for pointer messages is told it
    /// has them, and gets them made from the forwarded mouse.
    unsafe extern "system" fn enable(on: i32) -> i32 {
        if crate::window::focus_spoofed() {
            let _err = LastErrorGuard::new();
            let was = STATE.on.swap(on != 0, Ordering::Relaxed);
            if on != 0 && !was {
                log!("window: the game takes the mouse as pointer messages: the session's forwarded mouse reaches it as those");
            } else if on == 0 && was {
                *lock_ordered(&STATE.pointer, LockLevel::Input, "pointer.pointer") = NO_POINTER;
                log!("window: the game turned pointer messages off: the forwarded mouse reaches it as mouse messages again");
            }
            return 1;
        }
        HOOKS.enable.call_or(0, |h| {
            // SAFETY: Forwarding original argument to the detoured EnableMouseInPointer.
            unsafe { h.call(on) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn is_on() -> i32 {
        if crate::window::focus_spoofed() {
            return i32::from(on());
        }
        HOOKS.is_on.call_or(0, |h| {
            // SAFETY: Forwarding call to the detoured IsMouseInPointerEnabled.
            unsafe { h.call() }
        })
    }
}

/// The mouse pointer's `POINTER_INFO` as the message being handled has it.
fn info_now() -> PointerInfo {
    let p = *lock_ordered(&STATE.shown, LockLevel::Input, "pointer.shown");
    let mut count = 0i64;
    // SAFETY: count is a valid local output pointer.
    unsafe { QueryPerformanceCounter(&mut count) };
    // HIMETRIC: hundredths of a millimetre, at 96 pixels to the inch.
    let himetric = [
        ((p.x as i64) * 2540 / 96).clamp(i32::MIN as i64, i32::MAX as i64) as i32,
        ((p.y as i64) * 2540 / 96).clamp(i32::MIN as i64, i32::MAX as i64) as i32,
    ];
    PointerInfo {
        kind: PT_MOUSE,
        id: MOUSE_ID,
        frame: p.frame,
        flags: p.flags,
        device: 1,
        hwnd: STATE.target.load(Ordering::Relaxed) as isize,
        pixel: [p.x, p.y],
        himetric,
        pixel_raw: [p.x, p.y],
        himetric_raw: himetric,
        // SAFETY: GetTickCount takes no arguments and always succeeds.
        time: unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() },
        history: 1,
        input_data: p.wheel,
        key_states: p.keys,
        performance_count: count as u64,
        change: p.change,
    }
}

/// A frame or a history of the mouse pointer: one entry, the message's (Windows keeps
/// no more for a pointer it didn't make). Asked with no room, the count it needs.
///
/// # Safety
/// If non-null, `count` must be valid for reads and writes of a `u32`. If non-null and
/// `*count >= 1`, `out` must be valid for writing one `PointerInfo`.
unsafe fn one_entry(count: *mut u32, out: *mut PointerInfo) -> i32 {
    if count.is_null() {
        // ERROR_INVALID_PARAMETER.
        // SAFETY: SetLastError writes to the calling thread's last-error slot.
        unsafe { windows_sys::Win32::Foundation::SetLastError(87) };
        return 0;
    }
    // SAFETY: Caller guarantees non-null count is valid for read and write.
    let room = unsafe { *count };
    // SAFETY: Caller guarantees non-null count is valid for read and write.
    unsafe { *count = 1 };
    if out.is_null() {
        return 1;
    }
    if room < 1 {
        // ERROR_INSUFFICIENT_BUFFER.
        // SAFETY: SetLastError writes to the calling thread's last-error slot.
        unsafe { windows_sys::Win32::Foundation::SetLastError(122) };
        return 0;
    }
    // SAFETY: Caller guarantees non-null out has room for at least one PointerInfo when room >= 1.
    unsafe { out.write(info_now()) };
    1
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_frame(id: u32, count: *mut u32, out: *mut PointerInfo) -> i32 {
        if on() && id == MOUSE_ID {
            // SAFETY: Win32 GetPointerFrameInfo caller provides valid count/out pointers per API contract.
            return unsafe { one_entry(count, out) };
        }
        HOOKS.get_frame.get().map_or(0, |h| {
            // SAFETY: Forwarding original arguments to the detoured GetPointerFrameInfo.
            unsafe { h.call(id, count, out) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_history(id: u32, count: *mut u32, out: *mut PointerInfo) -> i32 {
        if on() && id == MOUSE_ID {
            // SAFETY: Win32 GetPointerInfoHistory caller provides valid count/out pointers per API contract.
            return unsafe { one_entry(count, out) };
        }
        HOOKS.get_history.get().map_or(0, |h| {
            // SAFETY: Forwarding original arguments to the detoured GetPointerInfoHistory.
            unsafe { h.call(id, count, out) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    /// The mouse's cursor: id 0, the system's one.
    unsafe extern "system" fn get_cursor_id(id: u32, out: *mut u32) -> i32 {
        if on() && id == MOUSE_ID && !out.is_null() {
            // SAFETY: Win32 GetPointerCursorId caller guarantees non-null out is writable.
            unsafe { *out = 0 };
            return 1;
        }
        HOOKS.get_cursor_id.get().map_or(0, |h| {
            // SAFETY: Forwarding original arguments to the detoured GetPointerCursorId.
            unsafe { h.call(id, out) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_info(id: u32, out: *mut PointerInfo) -> i32 {
        if on() && id == MOUSE_ID && !out.is_null() {
            // SAFETY: Win32 GetPointerInfo caller guarantees non-null out is writable for PointerInfo.
            unsafe { out.write(info_now()) };
            return 1;
        }
        HOOKS.get_info.get().map_or(0, |h| {
            // SAFETY: Forwarding original arguments to the detoured GetPointerInfo.
            unsafe { h.call(id, out) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_type(id: u32, out: *mut u32) -> i32 {
        if on() && id == MOUSE_ID && !out.is_null() {
            // SAFETY: Win32 GetPointerType caller guarantees non-null out is writable.
            unsafe { *out = PT_MOUSE };
            return 1;
        }
        HOOKS.get_type.get().map_or(0, |h| {
            // SAFETY: Forwarding original arguments to the detoured GetPointerType.
            unsafe { h.call(id, out) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    /// A mouse has no pen or touch data.
    unsafe extern "system" fn get_pen(id: u32, out: *mut u8) -> i32 {
        if on() && id == MOUSE_ID {
            // ERROR_NOT_FOUND.
            // SAFETY: SetLastError writes to the calling thread's last-error slot.
            unsafe { windows_sys::Win32::Foundation::SetLastError(1168) };
            return 0;
        }
        HOOKS.get_pen.get().map_or(0, |h| {
            // SAFETY: Forwarding original arguments to the detoured GetPointerPenInfo.
            unsafe { h.call(id, out) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_touch(id: u32, out: *mut u8) -> i32 {
        if on() && id == MOUSE_ID {
            // ERROR_NOT_FOUND.
            // SAFETY: SetLastError writes to the calling thread's last-error slot.
            unsafe { windows_sys::Win32::Foundation::SetLastError(1168) };
            return 0;
        }
        HOOKS.get_touch.get().map_or(0, |h| {
            // SAFETY: Forwarding original arguments to the detoured GetPointerTouchInfo.
            unsafe { h.call(id, out) }
        })
    }
}

/// The pointer calls, from user32's export list or the loaded module
/// (`window::arm_user32`).
pub fn arm(src: &crate::sys::detour::Source) -> usize {
    let mut n = 0;
    macro_rules! one {
        ($cell:expr, $sym:literal, $ty:ty, $detour:expr) => {
            n += crate::sys::detour::arm_from(
                src,
                $cell.as_once_lock(),
                $sym,
                $detour as $ty,
                "window",
            );
        };
    }
    one!(HOOKS.enable, c"EnableMouseInPointer", Enable, enable);
    one!(HOOKS.is_on, c"IsMouseInPointerEnabled", IsOn, is_on);
    one!(HOOKS.get_info, c"GetPointerInfo", GetInfo, get_info);
    one!(HOOKS.get_type, c"GetPointerType", GetType, get_type);
    one!(HOOKS.get_frame, c"GetPointerFrameInfo", GetMany, get_frame);
    one!(
        HOOKS.get_history,
        c"GetPointerInfoHistory",
        GetMany,
        get_history
    );
    one!(
        HOOKS.get_cursor_id,
        c"GetPointerCursorId",
        GetCursorId,
        get_cursor_id
    );
    one!(HOOKS.get_pen, c"GetPointerPenInfo", GetOther, get_pen);
    one!(HOOKS.get_touch, c"GetPointerTouchInfo", GetOther, get_touch);
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarded_mouse_messages_become_pointer_messages() {
        let mut p = Pointer::default();
        let hi = |w: usize| ((w >> 16) & 0xffff) as u32;
        // The first move: the pointer enters, then moves.
        let Some(m) = translate(&mut p, WM_MOUSEMOVE, 0, 100, 50) else {
            panic!("expected pointer messages for WM_MOUSEMOVE");
        };
        let s = m.as_slice();
        assert_eq!(s.len(), 2);
        let (Some(first), Some(second)) = (s.first().copied(), s.get(1).copied()) else {
            panic!("expected 2 pointer messages on first move");
        };
        assert_eq!(first.0, WM_POINTERENTER);
        assert_eq!(
            first.3.flags & (DOWN | UPDATE | INCONTACT),
            0,
            "entering says nothing of what comes next"
        );
        assert_eq!(
            (second.0, second.1 & 0xffff, second.2),
            (WM_POINTERUPDATE, MOUSE_ID as usize, 100 | (50 << 16))
        );
        assert_eq!(
            hi(second.1) & (INRANGE | PRIMARY | NEW),
            INRANGE | PRIMARY | NEW
        );
        assert_eq!(p.flags & (INCONTACT | UPDATE), UPDATE);
        // Left down (Shift held): the pointer goes down, in contact, the first button.
        let Some(m) = translate(&mut p, WM_LBUTTONDOWN, 1 | 0x4, 100, 50) else {
            panic!("expected pointer message for WM_LBUTTONDOWN");
        };
        let s = m.as_slice();
        let Some(first) = s.first().copied() else {
            panic!("expected 1 pointer message for WM_LBUTTONDOWN");
        };
        assert_eq!((first.3.keys, first.3.flags & DOWN), (0x4, DOWN));
        assert_eq!((s.len(), first.0), (1, WM_POINTERDOWN));
        assert_eq!(
            p.flags & (INCONTACT | FIRSTBUTTON | DOWN | NEW),
            INCONTACT | FIRSTBUTTON | DOWN
        );
        assert_eq!(p.change, 1, "POINTER_CHANGE_FIRSTBUTTON_DOWN");
        // Right down too: an update; right up: an update; left up: the pointer goes up.
        assert_eq!(
            translate(&mut p, WM_RBUTTONDOWN, 3, 101, 50)
                .and_then(|m| m.as_slice().first().map(|x| x.0)),
            Some(WM_POINTERUPDATE)
        );
        assert_eq!(p.change, 3);
        assert_eq!(
            translate(&mut p, WM_RBUTTONUP, 1, 101, 50)
                .and_then(|m| m.as_slice().first().map(|x| x.0)),
            Some(WM_POINTERUPDATE)
        );
        assert_eq!(p.change, 4);
        assert_eq!(
            translate(&mut p, WM_LBUTTONUP, 0, 101, 50)
                .and_then(|m| m.as_slice().first().map(|x| x.0)),
            Some(WM_POINTERUP)
        );
        assert_eq!((p.buttons, p.flags & (INCONTACT | UP)), (0, UP));
        // The wheel: its delta in the high word.
        let Some(m) = translate(&mut p, WM_MOUSEWHEEL, (120usize) << 16, 101, 50) else {
            panic!("expected pointer message for WM_MOUSEWHEEL");
        };
        let Some(first) = m.as_slice().first().copied() else {
            panic!("expected 1 pointer message for WM_MOUSEWHEEL");
        };
        assert_eq!((first.0, hi(first.1), p.wheel), (WM_POINTERWHEEL, 120, 120));
        let Some(m) = translate(
            &mut p,
            WM_MOUSEWHEEL,
            ((-120i16) as u16 as usize) << 16,
            101,
            50,
        ) else {
            panic!("expected pointer message for negative WM_MOUSEWHEEL");
        };
        let Some(first) = m.as_slice().first().copied() else {
            panic!("expected 1 pointer message for negative WM_MOUSEWHEEL");
        };
        assert_eq!(p.wheel, -120);
        assert_eq!(hi(first.1) as u16 as i16, -120);
        // X2 is the fifth button.
        assert!(translate(&mut p, WM_XBUTTONDOWN, 2 << 16, 0, 0).is_some());
        assert_eq!((p.buttons, p.change), (1 << 4, 9));
        assert_eq!(
            translate(&mut p, 0x0100, 0, 0, 0),
            None,
            "a key isn't the mouse"
        );
    }

    #[test]
    fn pointer_info_is_windows_layout() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<PointerInfo>(), 96);
            assert_eq!(std::mem::offset_of!(PointerInfo, pixel), 32);
            assert_eq!(std::mem::offset_of!(PointerInfo, time), 64);
            assert_eq!(std::mem::offset_of!(PointerInfo, performance_count), 80);
            assert_eq!(std::mem::offset_of!(PointerInfo, change), 88);
        }
    }
}
