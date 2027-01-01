//! The game's own keyboard and mouse hooks (`SetWindowsHookEx` with `WH_KEYBOARD`,
//! `WH_MOUSE`, `WH_KEYBOARD_LL`, or `WH_MOUSE_LL`), for a split-screen copy. Windows
//! calls those hooks only for input that comes from the keyboard and mouse themselves,
//! as the thread takes it from its input queue (or globally, for low-level hooks); a
//! message posted to the window (`PostMessage`) never reaches them. In split screen the
//! session's window has the real keyboard and mouse and posts what its pane's player does
//! to the game's window, so a game that keeps its key table and mouse state in such a
//! hook got nothing from either while its window procedure got every message (and a
//! global `WH_KEYBOARD_LL` / `WH_MOUSE_LL` hook would also leak every other seat's
//! physical desktop input into this instance).
//!
//! Thread-level hooks (`WH_KEYBOARD` / `WH_MOUSE`) are noted after Windows creates them,
//! while low-level global hooks (`WH_KEYBOARD_LL` / `WH_MOUSE_LL`) are intercepted with
//! a synthetic handle so Windows never delivers other seats' physical input to them.
//! `window::focus` then hands each forwarded key and mouse message to the matching hooks,
//! newest first and with what Windows would have given them, before the window procedure
//! gets it. A hook that takes it drops it, as Windows would. Outside a hook call
//! `CallNextHookEx` answers 0, so a hook passing it on does no harm.

use peerparty_core::sync::traced::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};

use windows_sys::Win32::Foundation::POINT;

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::sys::win::LastErrorGuard;

const WH_KEYBOARD: i32 = 2;
const WH_MOUSE: i32 = 7;
const WH_KEYBOARD_LL: i32 = 13;
const WH_MOUSE_LL: i32 = 14;
const HC_ACTION: i32 = 0;
const HTCLIENT: u32 = 1;

const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const VK_F10: u32 = 0x79;

const LLKHF_EXTENDED: u32 = 0x01;
const LLKHF_ALTDOWN: u32 = 0x20;
const LLKHF_UP: u32 = 0x80;

const WM_MOUSEFIRST: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONDBLCLK: u32 = 0x0206;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MBUTTONDBLCLK: u32 = 0x0209;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_XBUTTONDOWN: u32 = 0x020B;
const WM_XBUTTONUP: u32 = 0x020C;
const WM_XBUTTONDBLCLK: u32 = 0x020D;
const WM_MOUSEHWHEEL: u32 = 0x020E;

/// Base for synthetic `HHOOK` handles returned for intercepted `WH_*_LL` hooks.
const SYNTH_HOOK_BASE: isize = -0x5050_0000;

type SetHookFn = unsafe extern "system" fn(i32, usize, isize, u32) -> isize;
type UnhookFn = unsafe extern "system" fn(isize) -> i32;
type HookProc = unsafe extern "system" fn(i32, usize, isize) -> isize;

/// One of the game's keyboard or mouse hooks: its handle, kind, procedure, the thread it
/// watches (0: every thread), and whether PeerParty synthesized the handle (never
/// registered with Windows).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Noted {
    hook: isize,
    kind: i32,
    proc_: usize,
    thread: u32,
    synthetic: bool,
}

/// Consolidated runtime state for tracking the game's `WH_KEYBOARD(_LL)` /
/// `WH_MOUSE(_LL)` hooks.
///
/// Lock discipline: `noted` (`msghook.noted`) is a leaf mutex; callers copy out matching
/// hook procedures and release `noted` before invoking any hook proc or Win32 detour.
struct MsgHookState {
    set_a: DetourSlot<SetHookFn>,
    set_w: DetourSlot<SetHookFn>,
    unhook: DetourSlot<UnhookFn>,
    /// The game's hooks, oldest first.
    noted: Mutex<Vec<Noted>>,
    /// Whether any hooks are noted: forwarded input skips the lock without one.
    any: AtomicBool,
    /// Whether any low-level (`WH_KEYBOARD_LL` / `WH_MOUSE_LL`) hooks are noted.
    any_ll: AtomicBool,
    /// Whether any thread-level mouse (`WH_MOUSE`) hooks are noted.
    any_thread_mouse: AtomicBool,
    /// Monotonic counter for synthetic `HHOOK` handles.
    next_synth: AtomicIsize,
    /// Bitmask of hook kinds already logged once (`1` kb, `2` mouse, `4` kb_ll, `8` mouse_ll).
    told: AtomicU8,
}

impl MsgHookState {
    const fn new() -> Self {
        Self {
            set_a: DetourSlot::new(),
            set_w: DetourSlot::new(),
            unhook: DetourSlot::new(),
            noted: Mutex::new("msghook.noted", Vec::new()),
            any: AtomicBool::new(false),
            any_ll: AtomicBool::new(false),
            any_thread_mouse: AtomicBool::new(false),
            next_synth: AtomicIsize::new(1),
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

/// `KBDLLHOOKSTRUCT`, what a `WH_KEYBOARD_LL` hook's `lParam` points at.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct KbdLlHook {
    pub vk_code: u32,
    pub scan_code: u32,
    pub flags: u32,
    pub time: u32,
    pub extra: usize,
}

/// `MSLLHOOKSTRUCT`, what a `WH_MOUSE_LL` hook's `lParam` points at.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MouseLlHook {
    pub pt: POINT,
    pub mouse_data: u32,
    pub flags: u32,
    pub time: u32,
    pub extra: usize,
}

/// Pure helper: what a `WH_KEYBOARD_LL` hook is given for key message `m` (`w`, `l`).
pub fn kbd_ll_hook_struct(m: u32, w: usize, l: isize, time: u32) -> KbdLlHook {
    let lu = l as usize;
    let vk_code = (w & 0xFFFF) as u32;
    let mut flags = 0u32;
    if lu & (1 << 24) != 0 {
        flags |= LLKHF_EXTENDED;
    }
    if lu & (1 << 29) != 0 || (matches!(m, WM_SYSKEYDOWN | WM_SYSKEYUP) && vk_code != VK_F10) {
        flags |= LLKHF_ALTDOWN;
    }
    if lu & (1 << 31) != 0 || matches!(m, WM_KEYUP | WM_SYSKEYUP) {
        flags |= LLKHF_UP;
    }
    KbdLlHook {
        vk_code,
        scan_code: ((lu >> 16) & 0xFF) as u32,
        flags,
        time,
        extra: 0,
    }
}

/// Pure helper: what a `WH_MOUSE_LL` hook is given for mouse message `m` (`w`) at
/// `screen` coordinates.
pub fn mouse_ll_hook_struct(m: u32, w: usize, screen: (i32, i32), time: u32) -> MouseLlHook {
    let mouse_data = match m {
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_XBUTTONDOWN | WM_XBUTTONUP => (w as u32) & 0xFFFF_0000,
        _ => 0,
    };
    MouseLlHook {
        pt: POINT {
            x: screen.0,
            y: screen.1,
        },
        mouse_data,
        flags: 0,
        time,
        extra: 0,
    }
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

/// Pure helper: whether message `m` is a key message delivered to `WH_KEYBOARD_LL`.
pub fn is_key_message(m: u32) -> bool {
    matches!(m, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP)
}

/// Pure helper: whether message `m` is one of the client-area mouse messages a
/// `WH_MOUSE` hook is called for.
pub fn is_mouse_message(m: u32) -> bool {
    (WM_MOUSEFIRST..=WM_MOUSEHWHEEL).contains(&m)
}

/// Pure helper: maps a client-area mouse message `m` to the message ID Windows delivers
/// to a `WH_MOUSE_LL` hook (`WM_*DBLCLK` becomes the corresponding `WM_*BUTTONDOWN`,
/// since low-level mouse hooks fire before `CS_DBLCLKS` translation).
pub fn ll_mouse_message(m: u32) -> Option<u32> {
    if !is_mouse_message(m) {
        return None;
    }
    Some(match m {
        WM_LBUTTONDBLCLK => WM_LBUTTONDOWN,
        WM_RBUTTONDBLCLK => WM_RBUTTONDOWN,
        WM_MBUTTONDBLCLK => WM_MBUTTONDOWN,
        WM_XBUTTONDBLCLK => WM_XBUTTONDOWN,
        _ => m,
    })
}

/// Pure helper: whether `l` (a mouse message's `lParam`) is on the screen already
/// rather than in the window's client area: the wheels' messages.
pub fn screen_point_message(m: u32) -> bool {
    matches!(m, WM_MOUSEWHEEL | WM_MOUSEHWHEEL)
}

fn is_low_level(kind: i32) -> bool {
    matches!(kind, WH_KEYBOARD_LL | WH_MOUSE_LL)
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
        let Some(slot) = out.get_mut(n) else {
            break;
        };
        *slot = x.proc_;
        n += 1;
    }
    (out, n)
}

fn sync_flags(noted: &[Noted]) {
    STATE.any.store(!noted.is_empty(), Ordering::Release);
    STATE.any_ll.store(
        noted.iter().any(|x| is_low_level(x.kind)),
        Ordering::Release,
    );
    STATE
        .any_thread_mouse
        .store(noted.iter().any(|x| x.kind == WH_MOUSE), Ordering::Release);
}

fn note(hook: isize, kind: i32, proc_: usize, thread: u32, synthetic: bool) {
    let mut v = lock_ordered(&STATE.noted, LockLevel::Input, "msghook.noted");
    v.retain(|x| x.hook != hook);
    if v.len() >= MAX_NOTED {
        if let Some(pos) = v.iter().position(|x| !x.synthetic) {
            v.remove(pos);
        } else {
            v.remove(0);
        }
    }
    v.push(Noted {
        hook,
        kind,
        proc_,
        thread,
        synthetic,
    });
    sync_flags(&v);
    drop(v);
    // Once per kind.
    let (bit, device, label, items) = match kind {
        WH_KEYBOARD => (1, "keyboard", "WH_KEYBOARD", "keys"),
        WH_MOUSE => (2, "mouse", "WH_MOUSE", "mouse messages"),
        WH_KEYBOARD_LL => (4, "keyboard", "WH_KEYBOARD_LL", "keys"),
        _ => (8, "mouse", "WH_MOUSE_LL", "mouse messages"),
    };
    if STATE.told.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        if synthetic {
            log!(
                "input: the game installed a global low-level {device} hook (SetWindowsHookEx {label}): intercepted in split screen so other seats' physical input stays isolated and its pane's forwarded {items} are handed to it",
            );
        } else {
            log!(
                "input: the game reads the {device} in a hook of its own (SetWindowsHookEx {label}, thread {thread}): in split screen its pane's forwarded {items} are handed to it",
            );
        }
    }
}

fn next_synthetic_hook() -> isize {
    let seq = STATE.next_synth.fetch_add(1, Ordering::Relaxed);
    SYNTH_HOOK_BASE.wrapping_sub(seq)
}

fn set_hook(
    slot: Option<&DetourSlot<SetHookFn>>,
    id: i32,
    proc_: usize,
    module: isize,
    thread: u32,
) -> isize {
    if is_low_level(id) && proc_ != 0 && thread == 0 {
        let _err = LastErrorGuard::new();
        let hook = next_synthetic_hook();
        note(hook, id, proc_, 0, true);
        return hook;
    }
    let Some(h) = slot.and_then(DetourSlot::get) else {
        return 0;
    };
    // SAFETY: Forwarding original SetWindowsHookEx arguments to the detoured trampoline.
    let hook = unsafe { h.call(id, proc_, module, thread) };
    if hook != 0 && proc_ != 0 && matches!(id, WH_KEYBOARD | WH_MOUSE) {
        let _err = LastErrorGuard::new();
        note(hook, id, proc_, thread, false);
    }
    hook
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_hook_a(id: i32, proc_: usize, module: isize, thread: u32) -> isize {
        set_hook(Some(&STATE.set_a), id, proc_, module, thread)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_hook_w(id: i32, proc_: usize, module: isize, thread: u32) -> isize {
        set_hook(Some(&STATE.set_w), id, proc_, module, thread)
    }
}

fn remove_noted(hook: isize) -> bool {
    let mut v = lock_ordered(&STATE.noted, LockLevel::Input, "msghook.noted");
    let mut was_synthetic = false;
    v.retain(|x| {
        if x.hook == hook {
            was_synthetic |= x.synthetic;
            false
        } else {
            true
        }
    });
    sync_flags(&v);
    was_synthetic
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn unhook(hook: isize) -> i32 {
        if STATE.any.load(Ordering::Acquire) {
            let _err = LastErrorGuard::new();
            if remove_noted(hook) {
                return 1;
            }
        }
        STATE.unhook.call_or(0, |h| {
            // SAFETY: Forwarding the original HHOOK handle to the detoured UnhookWindowsHookEx.
            unsafe { h.call(hook) }
        })
    }
}

/// Whether the game installed a keyboard or mouse hook that's still there.
pub fn any() -> bool {
    STATE.any.load(Ordering::Acquire)
}

/// Whether the game installed a low-level (`WH_KEYBOARD_LL` or `WH_MOUSE_LL`) hook.
pub fn any_ll() -> bool {
    STATE.any_ll.load(Ordering::Acquire)
}

/// Whether the game installed a thread-level mouse (`WH_MOUSE`) hook.
pub fn any_thread_mouse() -> bool {
    STATE.any_thread_mouse.load(Ordering::Acquire)
}

/// Calls the game's hooks of `kind` on this thread as Windows does for real input.
/// True when one of them took the message (it's dropped then).
fn call(kind: i32, w: usize, l: isize) -> bool {
    if !STATE.any.load(Ordering::Acquire) {
        return false;
    }
    // SAFETY: GetCurrentThreadId takes no arguments and always succeeds.
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    // Copied out: a hook may unhook itself (or another) while it runs.
    let (procs, n) = procs_for(
        &lock_ordered(&STATE.noted, LockLevel::Input, "msghook.noted"),
        kind,
        thread,
    );
    for &p in procs.get(..n).unwrap_or(&[]) {
        // SAFETY: p was recorded from SetWindowsHookEx with HOOKPROC calling convention.
        let f: HookProc = unsafe { std::mem::transmute::<usize, HookProc>(p) };
        // SAFETY: Invoking the recorded hook procedure with matching HC_ACTION, wParam, and lParam.
        if unsafe { f(HC_ACTION, w, l) } != 0 {
            return true;
        }
    }
    false
}

/// A key message (`m`, `w`, `l` without PeerParty's mark) for the game's
/// `WH_KEYBOARD_LL` hooks and (when `include_thread_hooks` is true) `WH_KEYBOARD` hooks
/// on this thread. True when one took it.
pub fn forwarded_key(m: u32, w: usize, l: isize, include_thread_hooks: bool) -> bool {
    if !STATE.any.load(Ordering::Acquire) {
        return false;
    }
    let mut took = false;
    if STATE.any_ll.load(Ordering::Acquire) && is_key_message(m) {
        // SAFETY: GetTickCount takes no arguments and always succeeds.
        let time = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() };
        let mut s = kbd_ll_hook_struct(m, w, l, time);
        took = call(
            WH_KEYBOARD_LL,
            m as usize,
            &mut s as *mut KbdLlHook as isize,
        );
    }
    if !took && include_thread_hooks {
        took = call(WH_KEYBOARD, w, l);
    }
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

/// A mouse message (`m`, `w`, `l` in `hwnd`'s client area, or on the screen for wheels)
/// for the game's `WH_MOUSE_LL` hooks and (when `include_thread_hooks` is true)
/// `WH_MOUSE` hooks on this thread. True when one took it.
pub fn forwarded_mouse(
    hwnd: isize,
    m: u32,
    w: usize,
    l: isize,
    include_thread_hooks: bool,
) -> bool {
    if !STATE.any.load(Ordering::Acquire) || !is_mouse_message(m) {
        return false;
    }
    let ll_msg = if STATE.any_ll.load(Ordering::Acquire) {
        ll_mouse_message(m)
    } else {
        None
    };
    if ll_msg.is_none() && !include_thread_hooks {
        return false;
    }
    let (x, y) = (l as u16 as i16 as i32, (l >> 16) as u16 as i16 as i32);
    let mut pt = POINT { x, y };
    if !screen_point_message(m) {
        // SAFETY: pt is a valid local POINT; ClientToScreen validates hwnd.
        unsafe { windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd as _, &mut pt) };
    }
    let mut took = false;
    if let Some(ll_m) = ll_msg {
        // SAFETY: GetTickCount takes no arguments and always succeeds.
        let time = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() };
        let mut s = mouse_ll_hook_struct(ll_m, w, (pt.x, pt.y), time);
        took = call(
            WH_MOUSE_LL,
            ll_m as usize,
            &mut s as *mut MouseLlHook as isize,
        );
    }
    if !took && include_thread_hooks {
        let mut s = mouse_hook_struct(hwnd, m, w, (pt.x, pt.y));
        took = call(WH_MOUSE, m as usize, &mut s as *mut MouseHook as isize);
    }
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
            n += crate::sys::detour::arm_from(
                src,
                $cell.as_once_lock(),
                $sym,
                $detour as $ty,
                "window",
            );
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
                synthetic: false,
            },
            Noted {
                hook: 2,
                kind: WH_MOUSE,
                proc_: 0x20,
                thread: 7,
                synthetic: false,
            },
            Noted {
                hook: 3,
                kind: WH_KEYBOARD,
                proc_: 0x30,
                thread: 8,
                synthetic: false,
            },
            Noted {
                hook: 4,
                kind: WH_KEYBOARD,
                proc_: 0x40,
                thread: 0,
                synthetic: false,
            },
            Noted {
                hook: 5,
                kind: WH_KEYBOARD,
                proc_: 0x50,
                thread: 7,
                synthetic: false,
            },
            Noted {
                hook: 6,
                kind: WH_KEYBOARD_LL,
                proc_: 0x60,
                thread: 0,
                synthetic: true,
            },
        ];
        let (p, n) = procs_for(&noted, WH_KEYBOARD, 7);
        assert_eq!(&p[..n], &[0x50, 0x40, 0x10]);
        let (p, n) = procs_for(&noted, WH_MOUSE, 7);
        assert_eq!(&p[..n], &[0x20]);
        let (p, n) = procs_for(&noted, WH_KEYBOARD_LL, 9);
        assert_eq!(&p[..n], &[0x60]);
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
    fn ll_hook_structs_match_windows_layout_and_fields() {
        assert_eq!(std::mem::offset_of!(KbdLlHook, extra), 16);
        assert_eq!(
            std::mem::offset_of!(MouseLlHook, extra),
            if cfg!(target_pointer_width = "64") {
                24
            } else {
                20
            }
        );
        let lp = ((0x1Eu32 << 16) | (1 << 24) | (1 << 29) | (1 << 31)) as usize as isize;
        let k = kbd_ll_hook_struct(WM_SYSKEYUP, 0x41, lp, 1234);
        assert_eq!(
            (k.vk_code, k.scan_code, k.time, k.extra),
            (0x41, 0x1E, 1234, 0)
        );
        assert_eq!(k.flags, LLKHF_EXTENDED | LLKHF_ALTDOWN | LLKHF_UP);

        // F10 generates WM_SYSKEYDOWN without Alt (bit 29 clear): LLKHF_ALTDOWN stays 0.
        let f10 = kbd_ll_hook_struct(WM_SYSKEYDOWN, VK_F10 as usize, 0x0044_0001, 42);
        assert_eq!(f10.flags & LLKHF_ALTDOWN, 0);
        let alt_f10 = kbd_ll_hook_struct(
            WM_SYSKEYDOWN,
            VK_F10 as usize,
            (0x0044_0001u32 | (1 << 29)) as usize as isize,
            42,
        );
        assert_ne!(alt_f10.flags & LLKHF_ALTDOWN, 0);

        let m = mouse_ll_hook_struct(WM_MOUSEWHEEL, 120usize << 16, (10, 20), 5678);
        assert_eq!(
            (m.pt.x, m.pt.y, m.mouse_data >> 16, m.time),
            (10, 20, 120, 5678)
        );
    }

    #[test]
    fn mouse_messages_and_their_points() {
        assert!(is_mouse_message(0x0200));
        assert!(is_mouse_message(WM_MOUSEHWHEEL));
        assert_eq!(ll_mouse_message(WM_LBUTTONDOWN), Some(WM_LBUTTONDOWN));
        assert_eq!(ll_mouse_message(WM_LBUTTONDBLCLK), Some(WM_LBUTTONDOWN));
        assert_eq!(ll_mouse_message(WM_RBUTTONDBLCLK), Some(WM_RBUTTONDOWN));
        assert_eq!(ll_mouse_message(WM_MBUTTONDBLCLK), Some(WM_MBUTTONDOWN));
        assert_eq!(ll_mouse_message(WM_XBUTTONDBLCLK), Some(WM_XBUTTONDOWN));
        assert_eq!(ll_mouse_message(0x0100), None);
        assert!(is_key_message(WM_KEYDOWN));
        assert!(is_key_message(WM_SYSKEYUP));
        assert!(!is_key_message(0x0200));
        assert!(!is_mouse_message(0x0100));
        assert!(!is_mouse_message(0x02A3));
        assert!(screen_point_message(WM_MOUSEWHEEL));
        assert!(!screen_point_message(0x0201));
    }

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct NotedGuard(isize);
    impl Drop for NotedGuard {
        fn drop(&mut self) {
            remove_noted(self.0);
        }
    }

    #[test]
    fn a_noted_hook_is_called_and_can_take_the_message() {
        let _lock = TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use std::sync::atomic::AtomicUsize;
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn proc_(code: i32, w: usize, l: isize) -> isize {
            assert_eq!(code, HC_ACTION);
            SEEN.store(w, Ordering::SeqCst);
            isize::from(l == 1)
        }
        // SAFETY: GetCurrentThreadId takes no arguments and always succeeds.
        let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        note(-7, WH_KEYBOARD, proc_ as HookProc as usize, thread, false);
        let _guard = NotedGuard(-7);
        assert!(!call(WH_KEYBOARD, 0x41, 0));
        assert_eq!(SEEN.load(Ordering::SeqCst), 0x41);
        assert!(
            call(WH_KEYBOARD, 0x42, 1),
            "a hook answering nonzero takes it"
        );
    }

    #[test]
    fn synthetic_ll_hook_is_intercepted_and_unhooked_without_os_call() {
        let _lock = TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use std::sync::atomic::AtomicU32;
        static SEEN_VK: AtomicU32 = AtomicU32::new(0);
        unsafe extern "system" fn proc_(code: i32, w: usize, l: isize) -> isize {
            assert_eq!(code, HC_ACTION);
            if w == WM_KEYDOWN as usize {
                // SAFETY: forwarded_key passes a pointer to a live KbdLlHook for WM_KEYDOWN.
                let k = unsafe { &*(l as *const KbdLlHook) };
                SEEN_VK.store(k.vk_code, Ordering::SeqCst);
            }
            0
        }
        let h = set_hook(None, WH_KEYBOARD_LL, proc_ as HookProc as usize, 0, 0);
        let guard = NotedGuard(h);
        assert_ne!(h, 0);
        assert!(any_ll());
        assert!(!forwarded_key(WM_KEYDOWN, 0x57, 0x0011_0001, false));
        assert_eq!(SEEN_VK.load(Ordering::SeqCst), 0x57);
        std::mem::forget(guard);
        assert!(remove_noted(h));
        assert!(!any_ll());
    }

    #[test]
    fn thread_hook_churn_does_not_evict_synthetic_ll_hooks() {
        let _lock = TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let synth = set_hook(None, WH_KEYBOARD_LL, 0x1000, 0, 0);
        let synth_guard = NotedGuard(synth);
        let mut guards = Vec::with_capacity(MAX_NOTED + 4);
        for i in 1..=(MAX_NOTED + 4) {
            let h = 1000 + i as isize;
            note(h, WH_KEYBOARD, 0x2000 + i, 42, false);
            guards.push(NotedGuard(h));
        }
        assert!(any_ll());
        std::mem::forget(synth_guard);
        assert!(
            remove_noted(synth),
            "synthetic LL hook must survive thread-level hook eviction"
        );
        drop(guards);
    }

    #[test]
    fn any_thread_mouse_tracks_only_wh_mouse() {
        let _lock = TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ll = set_hook(None, WH_MOUSE_LL, 0x3000, 0, 0);
        let _ll_guard = NotedGuard(ll);
        assert!(any());
        assert!(any_ll());
        assert!(!any_thread_mouse());

        let th = 9001isize;
        note(th, WH_MOUSE, 0x4000, 77, false);
        let _th_guard = NotedGuard(th);
        assert!(any_thread_mouse());
    }
}
