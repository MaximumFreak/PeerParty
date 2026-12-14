//! The game's own keyboard and mouse hooks (`SetWindowsHookEx` with `WH_KEYBOARD` or
//! `WH_MOUSE`), for a split-screen copy. Windows calls those hooks only for input that
//! comes from the keyboard and mouse themselves, as the thread takes it from its input
//! queue; a message posted to the window (`PostMessage`) never reaches them. In split
//! screen the session's window has the real keyboard and mouse and posts what its pane's
//! player does to the game's window, so a game that keeps its key table and mouse state
//! in such a hook got nothing from either while its window procedure got every message
//! (controllers, read another way, worked; played alone, the same game had both).
//!
//! So the hooks the game installs are noted here (after Windows made them, so its own
//! calls on them stay as they were), and window.rs `focus_proc` hands each forwarded key
//! and mouse message to the hooks of the thread it's on, newest first and with what
//! Windows would have given them, before the window procedure gets it. A hook that
//! takes it drops it, as Windows would. Outside a hook call `CallNextHookEx` answers 0,
//! so a hook passing it on does no harm.

use peerparty_core::sync::traced::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use retour::GenericDetour;
use windows_sys::Win32::Foundation::POINT;

use crate::log;

const WH_KEYBOARD: i32 = 2;
const WH_MOUSE: i32 = 7;
const HC_ACTION: i32 = 0;
const HTCLIENT: u32 = 1;

const WM_MOUSEFIRST: u32 = 0x0200;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_XBUTTONDOWN: u32 = 0x020B;
const WM_XBUTTONUP: u32 = 0x020C;
const WM_XBUTTONDBLCLK: u32 = 0x020D;
const WM_MOUSEHWHEEL: u32 = 0x020E;

type SetHookFn = unsafe extern "system" fn(i32, usize, isize, u32) -> isize;
type UnhookFn = unsafe extern "system" fn(isize) -> i32;
type HookProc = unsafe extern "system" fn(i32, usize, isize) -> isize;

/// One of the game's keyboard or mouse hooks: its handle, kind, procedure, and the
/// thread it watches (0: every thread).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Noted {
    hook: isize,
    kind: i32,
    proc_: usize,
    thread: u32,
}

/// Consolidated runtime state for tracking the game's `WH_KEYBOARD` / `WH_MOUSE` hooks.
///
/// Lock discipline: `noted` (`msghook.noted`) is a leaf mutex; callers copy out matching
/// hook procedures and release `noted` before invoking any hook proc or Win32 detour.
struct MsgHookState {
    set_a: OnceLock<GenericDetour<SetHookFn>>,
    set_w: OnceLock<GenericDetour<SetHookFn>>,
    unhook: OnceLock<GenericDetour<UnhookFn>>,
    /// The game's hooks, oldest first.
    noted: Mutex<Vec<Noted>>,
    /// Whether any are noted: forwarded input skips the lock without one.
    any: AtomicBool,
    /// Bitmask of hook kinds already logged once (`1` keyboard, `2` mouse).
    told: AtomicU8,
}

impl MsgHookState {
    const fn new() -> Self {
        Self {
            set_a: OnceLock::new(),
            set_w: OnceLock::new(),
            unhook: OnceLock::new(),
            noted: Mutex::new("msghook.noted", Vec::new()),
            any: AtomicBool::new(false),
            told: AtomicU8::new(0),
        }
    }
}

static STATE: MsgHookState = MsgHookState::new();
/// Most hooks called for one message; a game has one or two.
const MAX_CALLED: usize = 8;
/// Most hooks noted (a game unhooking and hooking again replaces its entry).
const MAX_NOTED: usize = 64;

/// `MOUSEHOOKSTRUCTEX`, what a `WH_MOUSE` hook's `lParam` points at.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MouseHook {
    pub pt: POINT,
    pub hwnd: isize,
    pub hit_test: u32,
    pub extra: usize,
    pub mouse_data: u32,
}

/// Pure helper: what a `WH_MOUSE` hook is given for mouse message `m` (`w`, `l`) to
/// window `hwnd`, where `screen` is the message's point on the screen: the wheel's
/// turn or the X button in `mouse_data`'s high word, as Windows puts them there.
pub fn mouse_hook_struct(hwnd: isize, m: u32, w: usize, screen: (i32, i32)) -> MouseHook {
    let mouse_data = match m {
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK => {
            (w as u32) & 0xFFFF_0000
        }
        _ => 0,
    };
    MouseHook {
        pt: POINT {
            x: screen.0,
            y: screen.1,
        },
        hwnd,
        hit_test: HTCLIENT,
        extra: 0,
        mouse_data,
    }
}

/// Pure helper: whether message `m` is one of the client-area mouse messages a
/// `WH_MOUSE` hook is called for.
pub fn is_mouse_message(m: u32) -> bool {
    (WM_MOUSEFIRST..=WM_MOUSEHWHEEL).contains(&m)
}

/// Pure helper: whether `l` (a mouse message's `lParam`) is on the screen already
/// rather than in the window's client area: the wheels' messages.
pub fn screen_point_message(m: u32) -> bool {
    matches!(m, WM_MOUSEWHEEL | WM_MOUSEHWHEEL)
}

/// Pure helper: the procedures among `noted` that Windows would call, newest first, for
/// input of kind `kind` on thread `thread` (at most `MAX_CALLED`).
fn procs_for(noted: &[Noted], kind: i32, thread: u32) -> ([usize; MAX_CALLED], usize) {
    let mut out = [0usize; MAX_CALLED];
    let mut n = 0;
    for x in noted
        .iter()
        .rev()
        .filter(|x| x.kind == kind && (x.thread == thread || x.thread == 0))
    {
        if n == MAX_CALLED {
            break;
        }
        out[n] = x.proc_;
        n += 1;
    }
    (out, n)
}

fn note(hook: isize, kind: i32, proc_: usize, thread: u32) {
    let mut v = crate::sys::lock(&STATE.noted);
    v.retain(|x| x.hook != hook);
    if v.len() >= MAX_NOTED {
        v.remove(0);
    }
    v.push(Noted {
        hook,
        kind,
        proc_,
        thread,
    });
    STATE.any.store(true, Ordering::Release);
    drop(v);
    // Once per kind.
    let bit = if kind == WH_KEYBOARD { 1 } else { 2 };
    if STATE.told.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        log!(
            "input: the game reads the {} in a hook of its own (SetWindowsHookEx {}, thread {thread}): in split screen its pane's forwarded {} are handed to it",
            if kind == WH_KEYBOARD {
                "keyboard"
            } else {
                "mouse"
            },
            if kind == WH_KEYBOARD {
                "WH_KEYBOARD"
            } else {
                "WH_MOUSE"
            },
            if kind == WH_KEYBOARD {
                "keys"
            } else {
                "mouse messages"
            },
        );
    }
}

fn set_hook(
    real: Option<&GenericDetour<SetHookFn>>,
    id: i32,
    proc_: usize,
    module: isize,
    thread: u32,
) -> isize {
    let Some(h) = real else { return 0 };
    let hook = unsafe { h.call(id, proc_, module, thread) };
    if hook != 0 && proc_ != 0 && matches!(id, WH_KEYBOARD | WH_MOUSE) {
        note(hook, id, proc_, thread);
    }
    hook
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_hook_a(id: i32, proc_: usize, module: isize, thread: u32) -> isize {
        set_hook(STATE.set_a.get(), id, proc_, module, thread)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_hook_w(id: i32, proc_: usize, module: isize, thread: u32) -> isize {
        set_hook(STATE.set_w.get(), id, proc_, module, thread)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn unhook(hook: isize) -> i32 {
        if STATE.any.load(Ordering::Acquire) {
            let mut v = crate::sys::lock(&STATE.noted);
            v.retain(|x| x.hook != hook);
            if v.is_empty() {
                STATE.any.store(false, Ordering::Release);
            }
        }
        STATE.unhook.get().map_or(0, |h| unsafe { h.call(hook) })
    }
}

/// Whether the game installed a keyboard or mouse hook that's still there.
pub fn any() -> bool {
    STATE.any.load(Ordering::Acquire)
}

/// Calls the game's hooks of `kind` on this thread as Windows does for real input.
/// True when one of them took the message (it's dropped then).
fn call(kind: i32, w: usize, l: isize) -> bool {
    if !STATE.any.load(Ordering::Acquire) {
        return false;
    }
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    // Copied out: a hook may unhook itself (or another) while it runs.
    let (procs, n) = procs_for(&crate::sys::lock(&STATE.noted), kind, thread);
    for &p in &procs[..n] {
        let f: HookProc = unsafe { std::mem::transmute::<usize, HookProc>(p) };
        if unsafe { f(HC_ACTION, w, l) } != 0 {
            return true;
        }
    }
    false
}

/// A key the session's window forwarded (`m`, `w`, `l` without PeerParty's mark), for
/// the game's `WH_KEYBOARD` hooks on this thread. True when one took it.
pub fn forwarded_key(w: usize, l: isize) -> bool {
    let took = call(WH_KEYBOARD, w, l);
    if STATE.any.load(Ordering::Relaxed) {
        crate::log_throttled!(1, |n| {
            log!(
                "input: a forwarded key went to the game's keyboard hook (n={n}, vk=0x{:02x}{})",
                w & 0xFF,
                if took { ", which took it" } else { "" }
            );
        });
    }
    took
}

/// A mouse message the session's window forwarded to `hwnd` (`l` in its client area, or
/// on the screen for the wheels), for the game's `WH_MOUSE` hooks on this thread. True
/// when one took it.
pub fn forwarded_mouse(hwnd: isize, m: u32, w: usize, l: isize) -> bool {
    if !STATE.any.load(Ordering::Acquire) || !is_mouse_message(m) {
        return false;
    }
    let (x, y) = (l as u16 as i16 as i32, (l >> 16) as u16 as i16 as i32);
    let mut pt = POINT { x, y };
    if !screen_point_message(m) {
        unsafe { windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd as _, &mut pt) };
    }
    let mut s = mouse_hook_struct(hwnd, m, w, (pt.x, pt.y));
    let took = call(WH_MOUSE, m as usize, &mut s as *mut MouseHook as isize);
    crate::log_throttled!(1, |n| {
        log!(
            "input: a forwarded mouse message went to the game's mouse hook (n={n}, message 0x{m:x} at ({}, {}){})",
            pt.x,
            pt.y,
            if took { ", which took it" } else { "" }
        );
    });
    took
}

/// Hooks `SetWindowsHookExA/W` and `UnhookWindowsHookEx` (with window.rs's user32 hooks:
/// a split-screen copy only).
pub fn arm(src: &crate::sys::detour::Source) -> usize {
    let mut n = 0;
    macro_rules! one {
        ($cell:expr, $sym:literal, $ty:ty, $detour:expr) => {
            n += crate::sys::detour::arm_from(src, &$cell, $sym, $detour as $ty, "window");
        };
    }
    one!(STATE.set_a, c"SetWindowsHookExA", SetHookFn, set_hook_a);
    one!(STATE.set_w, c"SetWindowsHookExW", SetHookFn, set_hook_w);
    one!(STATE.unhook, c"UnhookWindowsHookEx", UnhookFn, unhook);
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hooks_are_called_newest_first_for_their_thread_and_kind() {
        let noted = [
            Noted {
                hook: 1,
                kind: WH_KEYBOARD,
                proc_: 0x10,
                thread: 7,
            },
            Noted {
                hook: 2,
                kind: WH_MOUSE,
                proc_: 0x20,
                thread: 7,
            },
            Noted {
                hook: 3,
                kind: WH_KEYBOARD,
                proc_: 0x30,
                thread: 8,
            },
            Noted {
                hook: 4,
                kind: WH_KEYBOARD,
                proc_: 0x40,
                thread: 0,
            },
            Noted {
                hook: 5,
                kind: WH_KEYBOARD,
                proc_: 0x50,
                thread: 7,
            },
        ];
        let (p, n) = procs_for(&noted, WH_KEYBOARD, 7);
        assert_eq!(&p[..n], &[0x50, 0x40, 0x10]);
        let (p, n) = procs_for(&noted, WH_MOUSE, 7);
        assert_eq!(&p[..n], &[0x20]);
        let (_, n) = procs_for(&noted, WH_MOUSE, 9);
        assert_eq!(n, 0);
    }

    #[test]
    fn mouse_hook_struct_carries_the_wheel_and_x_button_in_the_high_word() {
        let wheel = mouse_hook_struct(0x99, WM_MOUSEWHEEL, (120usize << 16) | 0x0008, (5, 6));
        assert_eq!(wheel.mouse_data >> 16, 120);
        assert_eq!(wheel.mouse_data & 0xFFFF, 0);
        assert_eq!(
            (wheel.pt.x, wheel.pt.y, wheel.hwnd, wheel.hit_test),
            (5, 6, 0x99, HTCLIENT)
        );
        let x2 = mouse_hook_struct(0x99, WM_XBUTTONDOWN, 2usize << 16, (0, 0));
        assert_eq!(x2.mouse_data >> 16, 2);
        let left = mouse_hook_struct(0x99, 0x0201, 0x0001, (0, 0));
        assert_eq!(left.mouse_data, 0);
    }

    #[test]
    fn mouse_hook_struct_matches_windows_layout() {
        // MOUSEHOOKSTRUCTEX: mouseData after the MOUSEHOOKSTRUCT (32 on 64-bit, 20 on 32-bit).
        let off = std::mem::offset_of!(MouseHook, mouse_data);
        assert_eq!(
            off,
            if cfg!(target_pointer_width = "64") {
                32
            } else {
                20
            }
        );
    }

    #[test]
    fn mouse_messages_and_their_points() {
        assert!(is_mouse_message(0x0200));
        assert!(is_mouse_message(WM_MOUSEHWHEEL));
        assert!(!is_mouse_message(0x0100));
        assert!(!is_mouse_message(0x02A3));
        assert!(screen_point_message(WM_MOUSEWHEEL));
        assert!(!screen_point_message(0x0201));
    }

    #[test]
    fn a_noted_hook_is_called_and_can_take_the_message() {
        use std::sync::atomic::AtomicUsize;
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn proc_(code: i32, w: usize, l: isize) -> isize {
            assert_eq!(code, HC_ACTION);
            SEEN.store(w, Ordering::SeqCst);
            isize::from(l == 1)
        }
        let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        note(-7, WH_KEYBOARD, proc_ as HookProc as usize, thread);
        assert!(!call(WH_KEYBOARD, 0x41, 0));
        assert_eq!(SEEN.load(Ordering::SeqCst), 0x41);
        assert!(
            call(WH_KEYBOARD, 0x42, 1),
            "a hook answering nonzero takes it"
        );
        crate::sys::lock(&STATE.noted).retain(|x| x.hook != -7);
    }
}
