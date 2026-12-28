use super::*;

#[derive(Clone, Copy)]
pub(super) struct Wrapped {
    pub(super) hwnd: usize,
    pub(super) old: usize,
    pub(super) unicode: bool,
    /// Wrapped before it was shown: told it's active once it is (`tell_active_after_wrap`).
    pub(super) owed_active: bool,
}

/// More wrapped windows than this is a game making and dropping windows: the rest are
/// left alone.
pub(super) const MAX_WRAPPED: usize = 64;

/// Wraps game window `hwnd`'s procedure so the focus losses Windows tells it about don't
/// reach it (`should_suppress_focus_loss`). The session's window takes the focus from
/// every copy; a copy told it lost it stops its menus taking input (Unity's UI ignores
/// the mouse and controllers then), though the game itself goes on.
pub(super) fn keep_focus(hwnd: usize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowUnicode;
    let h = hwnd as HWND;
    {
        let w = lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped");
        if w.iter().any(|x| x.hwnd == hwnd) {
            return;
        }
        if w.len() >= MAX_WRAPPED {
            drop(w);
            crate::log_throttled!(1, |_| log!(
                "window: {MAX_WRAPPED} game windows wrapped already: window 0x{hwnd:x} is told of its focus losses"
            ));
            return;
        }
    }
    // SAFETY: `IsWindowUnicode` accepts any `HWND` handle safely.
    let unicode = unsafe { IsWindowUnicode(h) } != 0;
    // The procedure is known before the window can call the wrapper.
    let wrap = wrapper();
    // SAFETY: `h` is a window handle queried with its matching `unicode` flag.
    let old = unsafe { real_proc(h, unicode) };
    if old == 0 || old == wrap {
        return;
    }
    {
        let mut w = lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped");
        if w.iter().any(|x| x.hwnd == hwnd) {
            return;
        }
        if w.len() >= MAX_WRAPPED {
            drop(w);
            crate::log_throttled!(1, |_| log!(
                "window: {MAX_WRAPPED} game windows wrapped already: window 0x{hwnd:x} is told of its focus losses"
            ));
            return;
        }
        w.push(Wrapped {
            hwnd,
            old: old as usize,
            unicode,
            owed_active: false,
        });
    }
    // SAFETY: `wrap` is `focus_proc`, matching `HWND`'s WndProc ABI and `unicode` charset.
    let was = unsafe { set_real_proc(h, unicode, wrap) };
    {
        let mut w = lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped");
        if !finish_wrap_old(&mut w, hwnd, old, was, wrap) {
            return;
        }
    }
    log!(
        "window: the game's window (0x{hwnd:x}, {}) isn't told when it loses the focus (split screen: every copy keeps it)",
        if unicode { "Unicode" } else { "ANSI" }
    );
    tell_active_after_wrap(hwnd);
}

/// Reconciles `Wrapped.old` after `set_real_proc` completes: updates `old` to the
/// procedure Windows actually replaced (`was`) unless `proc_set_by_game` already
/// updated `Wrapped.old` on another thread after `wrap` was installed.
pub(super) fn finish_wrap_old(
    wrapped: &mut Vec<Wrapped>,
    hwnd: usize,
    old: isize,
    was: isize,
    wrap: isize,
) -> bool {
    if was == 0 || was == wrap {
        wrapped.retain(|x| x.hwnd != hwnd);
        return false;
    }
    if let Some(x) = wrapped.iter_mut().find(|x| x.hwnd == hwnd)
        && x.old == old as usize
    {
        x.old = was as usize;
    }
    true
}

/// A window wrapped while it isn't in front may have lost the focus before the wrapper
/// was there (the session's window takes the front as the copy starts, often after the
/// session's own "you're active" went in), and an engine that keeps its own active flag
/// from those messages (XNA's `Game.IsActive`, set only by `WM_ACTIVATEAPP`) then ignores
/// its input for good. Told it's active once more: every loss from now on stops at the
/// wrapper, so this is the last word.
///
/// A window not shown yet hasn't had the focus, so it lost none, and its engine may still
/// be setting up: one that made its window hidden and pumps messages while it waits on
/// something else takes the gain as its cue to use what it hasn't made yet, and crashes.
/// Such a window is told once it's shown (`tell_active_owed`): Windows activates a window
/// as it shows it, so its engine is ready for that by then.
pub(super) fn tell_active_after_wrap(hwnd: usize) {
    if STATE.focus_spoof.load(Ordering::Relaxed) {
        tell_active_now_or_once_shown(hwnd);
    }
}

pub(super) fn tell_active_now_or_once_shown(hwnd: usize) {
    if !owe_active_until_shown(hwnd) {
        tell_active_now(hwnd);
    }
}

/// Whether window `hwnd` is hidden, so it's told it's active once it's shown instead of
/// now (noted on its wrapped entry).
pub(super) fn owe_active_until_shown(hwnd: usize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    // SAFETY: `IsWindowVisible` accepts any `HWND` handle safely.
    if unsafe { IsWindowVisible(hwnd as HWND) } != 0 {
        return false;
    }
    let mut w = lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped");
    let Some(x) = w.iter_mut().find(|x| x.hwnd == hwnd) else {
        return false;
    };
    x.owed_active = true;
    drop(w);
    log!(
        "window: the game's window 0x{hwnd:x} isn't shown yet as it's wrapped: it's told it's active once it is"
    );
    true
}

/// After window `h` handled a message: a window owed the gain of the focus that's shown
/// now is told it (once).
pub(super) fn tell_active_owed(h: usize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    // SAFETY: `IsWindowVisible` accepts any `HWND` handle safely.
    if unsafe { IsWindowVisible(h as HWND) } == 0 {
        return;
    }
    {
        let mut w = lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped");
        let Some(x) = w.iter_mut().find(|x| x.hwnd == h && x.owed_active) else {
            return;
        };
        x.owed_active = false;
    }
    tell_active_now(h);
}

pub(super) fn tell_active_now(hwnd: usize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let front = GET_FOREGROUND.get().map_or_else(
        || {
            // SAFETY: `GetForegroundWindow` takes no arguments and returns an `HWND`.
            (unsafe { GetForegroundWindow() }) as isize
        },
        |h| {
            // SAFETY: Calls original `GetForegroundWindow` trampoline.
            unsafe { h.call() }
        },
    ) as usize;
    let Some(posted) = post_active_unless_front(hwnd, front) else {
        return;
    };
    log!(
        "window: the game's window 0x{hwnd:x} isn't in front as it's wrapped (0x{front:x} is): {} (a focus loss before the wrapper may have reached it)",
        if posted {
            "told it's active again"
        } else {
            "telling it it's active failed"
        }
    );
}

/// Posts window `hwnd` the gain of the focus (what the session's window posts a pane it
/// activates) unless it's the window in front (`front`). None when it is; else whether
/// every message went.
pub(super) fn post_active_unless_front(hwnd: usize, front: usize) -> Option<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
    if front == hwnd {
        return None;
    }
    let h = hwnd as HWND;
    // SAFETY: `PostMessageW` validates `h` and all posted focus messages carry scalar payloads.
    Some(unsafe {
        PostMessageW(h, WM_ACTIVATEAPP, 1, 0) != 0
            && PostMessageW(h, WM_NCACTIVATE, 1, 0) != 0
            && PostMessageW(h, WM_ACTIVATE, 1, 0) != 0
            && PostMessageW(h, WM_SETFOCUS, 0, 0) != 0
    })
}

#[cfg(target_pointer_width = "32")]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowLongA as get_window_long_ptr_a, GetWindowLongW as get_window_long_ptr_w,
    SetWindowLongA as set_window_long_ptr_a, SetWindowLongW as set_window_long_ptr_w,
};
#[cfg(target_pointer_width = "64")]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrA as get_window_long_ptr_a, GetWindowLongPtrW as get_window_long_ptr_w,
    SetWindowLongPtrA as set_window_long_ptr_a, SetWindowLongPtrW as set_window_long_ptr_w,
};

pub(super) type Proc = unsafe extern "system" fn(HWND, u32, usize, isize) -> isize;

pub(super) fn wrapper() -> isize {
    focus_proc as Proc as usize as isize
}

/// Window `h`'s procedure as Windows has it, past PeerParty's hooks on the calls.
///
/// # Safety
/// `h` must be a valid `HWND` owned by the current process (or an address accepted by
/// `GetWindowLongPtr*`), and `unicode` should match the window's character set to avoid
/// receiving a Windows thunk handle.
pub(super) unsafe fn real_proc(h: HWND, unicode: bool) -> isize {
    match (if unicode {
        &GET_LONG_PTR_W
    } else {
        &GET_LONG_PTR_A
    })
    .get()
    {
        // SAFETY: Calls the original `GetWindowLongPtr*` trampoline with `GWLP_WNDPROC`.
        Some(d) => unsafe { d.call(h as isize, GWLP_WNDPROC) },
        // SAFETY: Reads `GWLP_WNDPROC` from `h` via the matching Win32 charset API.
        None => unsafe {
            (if unicode {
                get_window_long_ptr_w(h, GWLP_WNDPROC)
            } else {
                get_window_long_ptr_a(h, GWLP_WNDPROC)
            }) as isize
        },
    }
}

/// Sets window `h`'s procedure past PeerParty's hooks on the call; the one it had.
///
/// # Safety
/// `h` must be a valid `HWND` owned by the current process, and `v` must be a valid
/// `WNDPROC` (or handle returned by `GetWindowLongPtr*`) matching the `unicode` ABI.
pub(super) unsafe fn set_real_proc(h: HWND, unicode: bool, v: isize) -> isize {
    #[cfg(target_pointer_width = "64")]
    let hook = (if unicode {
        &SET_LONG_PTR_W
    } else {
        &SET_LONG_PTR_A
    })
    .get()
    .map(|d| {
        // SAFETY: Calls original `SetWindowLongPtr*` trampoline with caller-validated `v`.
        unsafe { d.call(h as isize, GWLP_WNDPROC, v) }
    });
    #[cfg(target_pointer_width = "32")]
    let hook = (if unicode { &SET_LONG_W } else { &SET_LONG_A })
        .get()
        .map(|d| {
            // SAFETY: Calls original `SetWindowLong*` trampoline with caller-validated `v`.
            unsafe { d.call(h as isize, GWLP_WNDPROC, v as i32) as isize }
        });
    hook.unwrap_or_else(|| {
        // SAFETY: Updates `GWLP_WNDPROC` on `h` with caller-validated `v`.
        unsafe {
            (if unicode {
                set_window_long_ptr_w(h, GWLP_WNDPROC, v as _)
            } else {
                set_window_long_ptr_a(h, GWLP_WNDPROC, v as _)
            }) as isize
        }
    })
}

/// What the game reads as wrapped window `h`'s procedure (`unicode`: through the W call):
/// the one the wrapper calls, as if PeerParty's weren't there; None for Windows' answer.
/// A game that sees the wrapper and sets its own procedure in front, keeping the wrapper
/// to call on, makes a loop: the wrapper calls the window's first procedure, which is the
/// game's again (SDL2 subclasses so a window whose procedure isn't its own after
/// CreateWindowEx), until the stack runs out.
pub(super) fn proc_seen_by_game(h: isize, unicode: bool) -> Option<isize> {
    let x = lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped")
        .iter()
        .find(|x| x.hwnd == h as usize)
        .copied()?;
    if x.unicode != unicode {
        // The other character set's GetWindowLongPtr returns a Windows conversion handle,
        // not a raw WndProc. Keep the focus wrapper in place and let Windows return its
        // conversion handle to `focus_proc` rather than unwrapping the window: system
        // libraries (such as DirectInput) read GWLP_WNDPROC through the Unicode API on
        // ANSI game windows without intending to disable focus suppression.
        crate::log_throttled!(1, |_| {
            log!(
                "window: window 0x{:x}'s procedure was read through the {} calls: PeerParty's focus wrapper stays in place",
                x.hwnd,
                if x.unicode { "ANSI" } else { "Unicode" }
            );
        });
        return None;
    }
    // SAFETY: `h` is present in `STATE.wrapped` and `unicode` matches `x.unicode`.
    if unsafe { real_proc(h as HWND, unicode) } != wrapper() {
        return None;
    }
    Some(x.old as isize)
}

/// The game setting wrapped window `h`'s procedure to `v`: the wrapper stays in front and
/// calls `v` from now on; the procedure the game had read before (None: Windows sets it).
pub(super) fn proc_set_by_game(h: isize, unicode: bool, v: isize) -> Option<isize> {
    let x = lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped")
        .iter()
        .find(|x| x.hwnd == h as usize)
        .copied()?;
    if x.unicode != unicode {
        // Let Windows install the other-charset subclass in front of `focus_proc` and
        // return its conversion handle to `focus_proc`; `focus_proc` stays in the chain
        // and still suppresses focus losses before `x.old` sees them.
        crate::log_throttled!(1, |_| {
            log!(
                "window: window 0x{:x}'s procedure was set through the {} calls: set in front while PeerParty's focus wrapper stays in the chain",
                x.hwnd,
                if x.unicode { "ANSI" } else { "Unicode" }
            );
        });
        return None;
    }
    // Something set its procedure past these hooks: the wrapper isn't in front to stay.
    // SAFETY: `h` is present in `STATE.wrapped` and `unicode` matches `x.unicode`.
    if unsafe { real_proc(h as HWND, unicode) } != wrapper() {
        crate::log_throttled!(1, |_| {
            log!(
                "window: the game sets window 0x{h:x}'s procedure while PeerParty's focus wrapper isn't the one in front: set as asked"
            );
        });
        return None;
    }
    if v == 0 {
        return None;
    }
    if v == wrapper() {
        return Some(x.old as isize);
    }
    let mut w = lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped");
    let e = w.iter_mut().find(|e| e.hwnd == h as usize)?;
    let prev = std::mem::replace(&mut e.old, v as usize);
    drop(w);
    crate::log_throttled!(3, |_| {
        log!(
            "window: the game set window 0x{h:x}'s procedure (0x{prev:x} -> 0x{v:x}); PeerParty's focus wrapper stays in front and calls it"
        );
    });
    Some(prev as isize)
}

thread_local! {
    /// The message (window, message, wparam, lparam) this thread's innermost `focus_proc`
    /// is handing to the procedure it wraps.
    static FORWARDING: std::cell::Cell<(usize, u32, usize, isize)> = const { std::cell::Cell::new((0, 0, 0, 0)) };
    /// Inside `focus_proc`'s synthetic `WM_SETCURSOR` dispatch, so nested messages don't
    /// re-enter it.
    static IN_SYNTH_SETCURSOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) const WM_DESTROY: u32 = 0x0002;
pub(super) const WM_MOVE: u32 = 0x0003;
pub(super) const WM_SETFOCUS: u32 = 0x0007;
pub(super) const WM_SETCURSOR: u32 = 0x0020;
pub(super) const WM_NCDESTROY: u32 = 0x0082;
pub(super) const WM_INPUT: u32 = 0x00FF;
pub(super) const WM_KEYUP: u32 = 0x0101;
pub(super) const WM_SYSKEYUP: u32 = 0x0105;
pub(super) const WM_MOUSEMOVE: u32 = 0x0200;
pub(super) const HTCLIENT: usize = 1;
pub(super) const RIM_INPUT: usize = 0;
pub(super) const RIM_INPUTSINK: usize = 1;

/// Pure helper: strips PeerParty's `FORWARDED_KEY` marker (bit 25, already consumed by
/// `detour_translate_message`) from forwarded key messages before they reach the game's
/// window procedure, so engines inspecting `lParam` bitfields see the original Win32 value.
pub fn clean_forwarded_key_lparam(msg: u32, lparam: isize, focus_spoof: bool) -> isize {
    if focus_spoof && matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) {
        lparam & !peerparty_protocol::session::FORWARDED_KEY
    } else {
        lparam
    }
}

/// Pure helper: rewrites `WM_INPUT`'s `wParam` from `RIM_INPUTSINK` (1) to `RIM_INPUT` (0)
/// while `focus_spoof` is enabled, so games whose Raw Input registrations were upgraded to
/// `RIDEV_INPUTSINK` still treat delivered reports as foreground input.
pub fn spoof_raw_input_wparam(msg: u32, wparam: usize, focus_spoof: bool) -> usize {
    if focus_spoof && msg == WM_INPUT && (wparam & 0xff) == RIM_INPUTSINK {
        (wparam & !0xff) | RIM_INPUT
    } else {
        wparam
    }
}

#[cfg(test)]
pub(crate) fn is_wrapped_for_test(hwnd: usize) -> bool {
    lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped")
        .iter()
        .any(|x| x.hwnd == hwnd)
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn focus_proc(h: HWND, m: u32, w: usize, l: isize) -> isize {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CallWindowProcA, CallWindowProcW, DefWindowProcA, DefWindowProcW, WNDPROC};
        let me = lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped").iter().find(|x| x.hwnd == h as usize).copied();
        let (old, unicode) = me.map_or((0, true), |x| (x.old, x.unicode));
        // The procedure it wraps handing the same message back: one that holds the wrapper as
        // its own previous procedure (set past PeerParty's hooks). Windows' default answers
        // it, where calling on would go round until the stack runs out.
        if FORWARDING.with(|f| f.get()) == (h as usize, m, w, l) {
            crate::log_throttled!(1, |_| {
                log!("window: window 0x{:x}'s procedure handed message 0x{m:x} back to PeerParty's focus wrapper that gave it; Windows' default answers it (the game's procedure holds the wrapper as its previous one)", h as usize);
            });
            // SAFETY: Forwards the message to the matching Win32 default window procedure.
            return unsafe { if unicode { DefWindowProcW(h, m, w, l) } else { DefWindowProcA(h, m, w, l) } };
        }
        if should_suppress_focus_loss(m, w, STATE.focus_spoof.load(Ordering::Relaxed)) {
            if !STATE.told_focus_suppressed.swap(true, Ordering::Relaxed) {
                log!("window: a focus loss (message 0x{m:x}) didn't reach the game");
            }
            // WM_NCACTIVATE's answer lets the frame go inactive: TRUE, as if drawn.
            return isize::from(m == WM_NCACTIVATE);
        }
        if m == WM_CAPTURECHANGED
            && should_suppress_capture_changed(
                m,
                l,
                is_our_window(l),
                VIRTUAL_CAPTURE.with(|c| c.get()) == h as isize,
                STATE.focus_spoof.load(Ordering::Relaxed),
            )
        {
            crate::log_throttled!(1, |_| {
                log!(
                    "window: suppressed external WM_CAPTURECHANGED (new capture 0x{:x})",
                    l as usize
                );
            });
            return 0;
        }
        struct ForwardingGuard((usize, u32, usize, isize));
        impl Drop for ForwardingGuard {
            fn drop(&mut self) {
                FORWARDING.with(|f| f.set(self.0));
            }
        }
        struct SynthCursorGuard(bool);
        impl Drop for SynthCursorGuard {
            fn drop(&mut self) {
                if !self.0 {
                    let _ = crate::input::end_synth_setcursor();
                }
                IN_SYNTH_SETCURSOR.with(|f| f.set(false));
            }
        }
        let dispatched = std::cell::Cell::new(false);
        let call = |m: u32, w: usize, l: isize| -> isize {
            // Re-read the wrapped entry on subsequent dispatches in the same `focus_proc`
            // invocation (after synthetic `WM_SETCURSOR` or multi-message pointer
            // conversion) so re-entrant `SetWindowLongPtr(GWLP_WNDPROC)` or `WM_NCDESTROY`
            // never invokes a stale or freed WndProc.
            let (cur_old, cur_unicode) = if dispatched.replace(true) {
                lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped")
                    .iter()
                    .find(|x| x.hwnd == h as usize)
                    .map_or((0, unicode), |x| (x.old, x.unicode))
            } else {
                (old, unicode)
            };
            if cur_old == 0 {
                // SAFETY: Falls back to matching Win32 default window procedure when unwrapped.
                return unsafe {
                    if cur_unicode {
                        DefWindowProcW(h, m, w, l)
                    } else {
                        DefWindowProcA(h, m, w, l)
                    }
                };
            }
            // SAFETY: `cur_old` is the saved non-zero `WNDPROC` (or conversion handle) for `h`.
            let proc: WNDPROC = unsafe { std::mem::transmute::<usize, WNDPROC>(cur_old) };
            let _guard = ForwardingGuard(FORWARDING.with(|f| f.replace((h as usize, m, w, l))));
            // SAFETY: `CallWindowProc*` invokes `proc` with the original message arguments.
            unsafe {
                if cur_unicode {
                    CallWindowProcW(proc, h, m, w, l)
                } else {
                    CallWindowProcA(proc, h, m, w, l)
                }
            }
        };
        let mut w = w;
        let mut l = l;
        // Where the window really is, also in the `WM_MOVE` `tell_true_place` posted (its
        // place may have changed since).
        if m == WM_MOVE {
            lock_ordered(
                &PLACEMENT.move_tell,
                LockLevel::Window,
                "window.move_tell",
            )
            .owed = None;
            if contained(h as isize).is_some()
                && let Some(o) = client_origin(h as isize)
            {
                l = move_lparam(o);
            }
        }
        let spoof = STATE.focus_spoof.load(Ordering::Relaxed);
        if spoof && m == WM_MOUSEMOVE {
            l = crate::input::on_forwarded_mouse_move(h as isize, l);
        }
        let marked_key = spoof && matches!(m, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) && l & peerparty_protocol::session::FORWARDED_KEY != 0;
        let clean_l = clean_forwarded_key_lparam(m, l, spoof);
        if clean_l != l {
            l = clean_l;
            crate::log_throttled!(1, |_| {
                log!("window: cleared FORWARDED_KEY mark before delivering forwarded key message to window 0x{:x}", h as usize);
            });
        }
        let spoof_w = spoof_raw_input_wparam(m, w, spoof);
        if spoof_w != w {
            w = spoof_w;
            crate::log_throttled!(1, |_| {
                log!("window: rewrote WM_INPUT wParam from RIM_INPUTSINK to RIM_INPUT on window 0x{:x}", h as usize);
            });
        }
        // Windows runs a game's own keyboard and mouse hooks (`WH_KEYBOARD`, `WH_MOUSE`,
        // `WH_KEYBOARD_LL`, `WH_MOUSE_LL`) only for input it takes from the devices, never for
        // what the session posts: they get the forwarded input here, as they would have played
        // alone (msghook.rs). A mouse message while one of this process's windows is the real
        // one in front may be the device's own, which Windows handed to thread-level hooks
        // already, whereas intercepted low-level hooks are never registered with Windows.
        if spoof {
            let took = if marked_key {
                crate::msghook::forwarded_key(m, w, l, true)
            } else if crate::msghook::is_key_message(m) && crate::msghook::any_ll() {
                crate::msghook::forwarded_key(m, w, l, false)
            } else if crate::msghook::is_mouse_message(m) && crate::msghook::any() {
                crate::msghook::forwarded_mouse(h as isize, m, w, l, !real_foreground_is_ours())
            } else {
                false
            };
            if took {
                return 0;
            }
        }
        // The game's window sits behind the session's, so Windows never sends it WM_SETCURSOR.
        // Synthesize it right before forwarded mouse moves and button presses (just as Windows
        // does), so engines that set their cursor in WM_SETCURSOR or via WNDCLASS.hCursor
        // update the session's hardware pointer immediately. Skip on WM_MOUSEMOVE while the
        // game is already hiding or recentering its cursor (3D camera aim) to avoid redundant
        // synchronous WndProc re-entry on every mouse packet.
        if spoof
            && matches!(m, WM_MOUSEMOVE | 0x0201 | 0x0203 | 0x0204 | 0x0206 | 0x0207 | 0x0209 | 0x020B | 0x020D)
            && !(m == WM_MOUSEMOVE && crate::input::cursor_suppressed())
            && !IN_SYNTH_SETCURSOR.with(|f| f.replace(true))
        {
            let mut guard = SynthCursorGuard(false);
            crate::input::begin_synth_setcursor();
            let sc_l = (HTCLIENT | ((m as usize & 0xffff) << 16)) as isize;
            let _ = call(WM_SETCURSOR, h as usize, sc_l);
            let called_set_cursor = crate::input::end_synth_setcursor();
            guard.0 = true;
            drop(guard);
            if !called_set_cursor {
                // SAFETY: `GetCursor` takes no arguments and returns the current thread's `HCURSOR`.
                let cur = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursor() } as isize;
                if cur != 0 {
                    crate::input::observe_thread_cursor(cur);
                } else {
                    crate::log_throttled!(1, |_| {
                        log!("window: the game's window 0x{:x} answered WM_SETCURSOR without setting a cursor, and its thread has none: the session's pointer is left as it is over its pane", h as usize);
                    });
                }
            }
        }
        // A game that took the mouse as pointer messages gets the forwarded mouse as those
        // (pointer.rs).
        if let Some(msgs) = crate::pointer::convert(h, m, w, l) {
            let mut rc = 0;
            for (m, w, l, p) in msgs {
                crate::pointer::show(p);
                rc = call(m, w, l);
            }
            return rc;
        }
        if m == WM_DESTROY || m == WM_NCDESTROY {
            // Release PeerParty's swap chain COM refs before the game's destroy handler tears
            // down its graphics device.
            crate::video::window_destroyed(h as usize);
        }
        if spoof && m == WM_ACTIVATEAPP && w != 0 {
            crate::log_throttled!(1, |_| {
                log!("window: the game's window 0x{:x} is told it's the active program (WM_ACTIVATEAPP)", h as usize);
            });
        }
        let _focus_gain = should_suppress_focus_click_buttons(m, w, spoof)
            .then(crate::input::suppress_focus_click_buttons);
        let rc = call(m, w, l);
        if me.is_some_and(|x| x.owed_active) {
            tell_active_owed(h as usize);
        }
        if m == WM_NCDESTROY {
            // The window's last message: its entry goes (a later window may get its handle).
            lock_ordered(&STATE.wrapped, LockLevel::Window, "window.wrapped").retain(|x| x.hwnd != h as usize);
            forget_window(h as usize);
            crate::video::window_destroyed(h as usize);
        }
        rc
    }
}

/// Pure helper: adds `RIDEV_INPUTSINK` to keyboard, mouse and controller (joystick,
/// gamepad, multi-axis) raw input registrations in a split-screen session so engines
/// using Raw Input (such as Unity's New Input System) still receive `WM_INPUT` while
/// the PeerParty compositor holds Win32 foreground.
pub fn upgrade_raw_input_device(dev: &mut RawInputDevice, fallback_hwnd: isize) -> bool {
    if dev.usage_page != HID_USAGE_PAGE_GENERIC
        || !matches!(
            dev.usage,
            HID_USAGE_GENERIC_MOUSE
                | HID_USAGE_GENERIC_KEYBOARD
                | HID_USAGE_GENERIC_JOYSTICK
                | HID_USAGE_GENERIC_GAMEPAD
                | HID_USAGE_GENERIC_MULTI_AXIS
        )
        || (dev.flags & RIDEV_REMOVE) != 0
    {
        return false;
    }
    if dev.hwnd_target == 0 && fallback_hwnd != 0 {
        dev.hwnd_target = fallback_hwnd;
    }
    if dev.hwnd_target == 0 || (dev.flags & RIDEV_INPUTSINK) != 0 {
        return false;
    }
    // Windows refuses INPUTSINK beside these (the whole registration fails, and the game
    // gets no raw input at all): capturing the mouse needs the foreground anyway, and
    // EXINPUTSINK is the weaker form of the same.
    dev.flags &= !(RIDEV_CAPTUREMOUSE | RIDEV_EXINPUTSINK);
    dev.flags |= RIDEV_INPUTSINK;
    true
}

/// `PEERPARTY_SKIP=input` takes the input layer out: background Raw Input with it, which
/// without the layer's filtering hands every pane every player's keys and controllers.
pub(super) fn sinks_skipped() -> bool {
    let skipped = crate::net::skip("input");
    if skipped {
        crate::log_throttled!(1, |_| {
            log!(
                "window: PEERPARTY_SKIP=input: Raw Input stays foreground-only (no RIDEV_INPUTSINK)"
            );
        });
    }
    skipped
}

/// Pure helper: whether the `NULL`-buffer size query to `GetRegisteredRawInputDevices`
/// succeeded with a non-zero device count. On Windows, passing `NULL` when 1+ devices are
/// registered returns `u32::MAX` (`(UINT)-1`) with `ERROR_INSUFFICIENT_BUFFER` (122) and
/// writes the required count into `*puiNumDevices`.
pub(super) fn raw_input_count_ok(rc: u32, count: u32, last_error: u32) -> bool {
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    count > 0 && (rc != u32::MAX || last_error == ERROR_INSUFFICIENT_BUFFER)
}

pub(super) fn upgrade_registered_raw_input_sinks(fallback_hwnd: isize) {
    if sinks_skipped() {
        return;
    }
    let _err = LastErrorGuard::new();
    let Some(u32_mod) = module("user32.dll") else {
        return;
    };
    let Some(get_addr) = proc_addr(u32_mod, c"GetRegisteredRawInputDevices") else {
        return;
    };
    type GetRegisteredFn = unsafe extern "system" fn(*mut RawInputDevice, *mut u32, u32) -> u32;
    // SAFETY: `get_addr` is the `user32.dll!GetRegisteredRawInputDevices` export.
    let get_registered: GetRegisteredFn = unsafe { std::mem::transmute(get_addr) };
    let cb = std::mem::size_of::<RawInputDevice>() as u32;
    let mut count = 0u32;
    // SAFETY: NULL buffer size query writes required element count into `count`.
    let rc = unsafe { get_registered(std::ptr::null_mut(), &mut count, cb) };
    let last_err = if rc == u32::MAX {
        // SAFETY: `GetLastError` reads the calling thread's error code safely.
        unsafe { windows_sys::Win32::Foundation::GetLastError() }
    } else {
        0
    };
    if !raw_input_count_ok(rc, count, last_err) {
        return;
    }
    let mut devs = vec![
        RawInputDevice {
            usage_page: 0,
            usage: 0,
            flags: 0,
            hwnd_target: 0
        };
        count as usize
    ];
    // SAFETY: `devs` has capacity for `count` `RawInputDevice` elements of size `cb`.
    let got = unsafe { get_registered(devs.as_mut_ptr(), &mut count, cb) };
    if got == u32::MAX || got == 0 {
        return;
    }
    devs.truncate(got as usize);
    record_raw_devnotify(&devs, fallback_hwnd);
    let mut changed = Vec::new();
    for mut d in devs {
        if upgrade_raw_input_device(&mut d, fallback_hwnd) {
            changed.push(d);
        }
    }
    if changed.is_empty() {
        STATE.raw_sinks_upgraded.store(true, Ordering::Relaxed);
        return;
    }
    let ok = if let Some(h) = REGISTER_RAW_INPUT.get() {
        // SAFETY: `changed` is a valid slice of `RawInputDevice` structs of size `cb`.
        unsafe { h.call(changed.as_ptr(), changed.len() as u32, cb) }
    } else if let Some(reg_addr) = proc_addr(u32_mod, c"RegisterRawInputDevices") {
        // SAFETY: `reg_addr` is the `user32.dll!RegisterRawInputDevices` export.
        let reg: RegisterRawInputDevicesFn = unsafe { std::mem::transmute(reg_addr) };
        // SAFETY: `changed` is a valid slice of `RawInputDevice` structs of size `cb`.
        unsafe { reg(changed.as_ptr(), changed.len() as u32, cb) }
    } else {
        0
    };
    if ok != 0 {
        STATE.raw_sinks_upgraded.store(true, Ordering::Relaxed);
        log!(
            "window: enabled RIDEV_INPUTSINK on {} raw input device(s)",
            changed.len()
        );
    }
}

/// Pure helper: whether a focus-gain window message should suppress mouse-button reads
/// while dispatched so engines polling `GetAsyncKeyState` during activation don't treat
/// a pane-focus click as an in-game press.
pub(super) fn should_suppress_focus_click_buttons(
    msg: u32,
    wparam: usize,
    focus_spoof: bool,
) -> bool {
    focus_spoof
        && ((msg == WM_ACTIVATE && (wparam & 0xffff) != 0)
            || msg == WM_SETFOCUS
            || (msg == WM_NCACTIVATE && wparam != 0))
}

pub fn should_suppress_focus_loss(msg: u32, wparam: usize, focus_spoof: bool) -> bool {
    if !focus_spoof {
        return false;
    }
    match msg {
        WM_KILLFOCUS => true,
        WM_ACTIVATE => (wparam & 0xFFFF) == 0,
        WM_ACTIVATEAPP => wparam == 0,
        // Wine's X11DRV_FocusOut sends WM_CANCELMODE before changing foreground,
        // cancelling in-flight drags, menus, and pointer capture.
        WM_CANCELMODE => true,
        // The frame drawn inactive, which some engines take as the focus gone too.
        WM_NCACTIVATE => wparam == 0,
        _ => false,
    }
}

/// Pure helper: whether a `WM_CAPTURECHANGED` message (`lparam` = window gaining capture,
/// `0` if none) should be suppressed while `focus_spoof` is active. Suppresses capture
/// transfers to another process's window (`lparam != 0 && !lparam_is_ours`) as well as
/// external foreground/activation capture cancellations (`lparam == 0` while this window
/// still holds `VIRTUAL_CAPTURE`), leaving in-process `ReleaseCapture()` / `SetCapture(0)` /
/// `DestroyWindow()` (which clear `VIRTUAL_CAPTURE` first) and intra-process transfers
/// untouched.
pub fn should_suppress_capture_changed(
    msg: u32,
    lparam: isize,
    lparam_is_ours: bool,
    virtual_capture_held: bool,
    focus_spoof: bool,
) -> bool {
    focus_spoof
        && msg == WM_CAPTURECHANGED
        && ((lparam != 0 && !lparam_is_ours) || (lparam == 0 && virtual_capture_held))
}

/// Pure helper: chooses the returned HWND for `GetForegroundWindow` / `GetActiveWindow` /
/// `GetFocus`. When `focus_spoof` is active and `real` is null or belongs to another
/// process (`real_is_ours == false`), returns `primary` if known.
pub fn spoof_focus_hwnd(
    real: isize,
    real_is_ours: bool,
    primary: isize,
    focus_spoof: bool,
) -> isize {
    if focus_spoof && !real_is_ours && primary != 0 {
        primary
    } else {
        real
    }
}

pub(super) fn is_our_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid writable `u32` and `GetWindowThreadProcessId` validates `hwnd`.
    unsafe { GetWindowThreadProcessId(hwnd as _, &mut pid) };
    // SAFETY: `GetCurrentProcessId` takes no arguments and cannot fail.
    pid != 0 && pid == unsafe { GetCurrentProcessId() }
}

pub(super) fn real_foreground_is_ours() -> bool {
    let real = match GET_FOREGROUND.get() {
        // SAFETY: Calls original `GetForegroundWindow` trampoline.
        Some(h) => unsafe { h.call() },
        // SAFETY: `GetForegroundWindow` takes no arguments.
        None => unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize
        },
    };
    is_our_window(real)
}

/// Pure helper: whether `SetForegroundWindow` on a game window should return true
/// without touching real Windows foreground (split-screen pane containment with focus
/// spoofing on: calling the real API either fails under Windows' foreground lock while
/// the session compositor is in front, causing engines to fall back to windowed mode, or
/// steals real foreground from the session).
pub fn spoof_foreground_call(is_contained: bool, focus_spoof: bool) -> bool {
    is_contained && focus_spoof
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_foreground() -> isize {
        let real = GET_FOREGROUND.get().map_or(0, |h| {
            // SAFETY: Calls original `GetForegroundWindow` trampoline.
            unsafe { h.call() }
        });
        let spoof = STATE.focus_spoof.load(Ordering::Relaxed);
        // The game's own window (the usual answer) is ours: no lookups.
        if !spoof || (real != 0 && real as usize == STATE.primary_hwnd.load(Ordering::Relaxed)) {
            return real;
        }
        spoof_focus_hwnd(real, is_our_window(real), live_primary(), true)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_set_foreground_window(h: isize) -> i32 {
        maybe_promote_contained(h);
        if spoof_foreground_call(contained(h).is_some(), STATE.focus_spoof.load(Ordering::Relaxed)) {
            crate::log_throttled!(3, |_| {
                log!("window: the game called SetForegroundWindow(0x{h:x}) on its pane window: answered true without stealing the session's foreground");
            });
            return 1;
        }
        SET_FOREGROUND.get().map_or(0, |f| {
            // SAFETY: Forwards `h` to original `SetForegroundWindow`.
            unsafe { f.call(h) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_bring_window_to_top(h: isize) -> i32 {
        maybe_promote_contained(h);
        if contained(h).is_some() {
            crate::log_throttled!(3, |_| {
                log!("window: the game called BringWindowToTop(0x{h:x}) on its pane window: kept behind the session's window");
            });
            return 1;
        }
        BRING_TO_TOP.get().map_or(0, |f| {
            // SAFETY: Forwards `h` to original `BringWindowToTop`.
            unsafe { f.call(h) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_active() -> isize {
        let real = GET_ACTIVE.get().map_or(0, |h| {
            // SAFETY: Calls original `GetActiveWindow` trampoline.
            unsafe { h.call() }
        });
        let spoof = STATE.focus_spoof.load(Ordering::Relaxed);
        // The game's own window (the usual answer) is ours: no lookups.
        if !spoof || (real != 0 && real as usize == STATE.primary_hwnd.load(Ordering::Relaxed)) {
            return real;
        }
        spoof_focus_hwnd(real, is_our_window(real), live_primary(), true)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_focus() -> isize {
        let real = GET_FOCUS.get().map_or(0, |h| {
            // SAFETY: Calls original `GetFocus` trampoline.
            unsafe { h.call() }
        });
        let spoof = STATE.focus_spoof.load(Ordering::Relaxed);
        // The game's own window (the usual answer) is ours: no lookups.
        if !spoof || (real != 0 && real as usize == STATE.primary_hwnd.load(Ordering::Relaxed)) {
            return real;
        }
        spoof_focus_hwnd(real, is_our_window(real), live_primary(), true)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_register_raw_input(
        devices: *const RawInputDevice,
        count: u32,
        cb_size: u32,
    ) -> i32 {
        let Some(hook) = REGISTER_RAW_INPUT.get() else { return 0 };
        if !wants_hooks() || sinks_skipped() || devices.is_null() || count == 0 || count > 64
            || cb_size as usize != std::mem::size_of::<RawInputDevice>()
            || !crate::sys::win::readable(devices as usize, count as usize * std::mem::size_of::<RawInputDevice>())
        {
            // SAFETY: Forwards caller arguments to original `RegisterRawInputDevices`.
            return unsafe { hook.call(devices, count, cb_size) };
        }
        // SAFETY: `devices` is non-null, `count` is in `1..=64`, `cb_size` matches, and the
        // full byte span is readable. `bounded_slice` checks alignment and span bounds.
        let Some(slice) = (unsafe { crate::sys::ffi::bounded_slice(devices, count as usize, 64) }) else {
            // SAFETY: Forwards caller arguments to original `RegisterRawInputDevices`.
            return unsafe { hook.call(devices, count, cb_size) };
        };
        let mut patched_buf = [RawInputDevice {
            usage_page: 0,
            usage: 0,
            flags: 0,
            hwnd_target: 0,
        }; 64];
        patched_buf[..count as usize].copy_from_slice(slice);
        let patched = &mut patched_buf[..count as usize];
        let fallback = STATE.primary_hwnd.load(Ordering::Relaxed) as isize;
        let mut upgraded = 0usize;
        for d in &mut *patched {
            if upgrade_raw_input_device(d, fallback) {
                upgraded += 1;
            }
        }
        if upgraded > 0 {
            // SAFETY: `patched` is a valid slice of `RawInputDevice` structs of size `cb_size`.
            let rc = unsafe { hook.call(patched.as_ptr(), patched.len() as u32, cb_size) };
            if rc != 0 {
                record_raw_devnotify(patched, fallback);
                STATE.raw_sinks_upgraded.store(true, Ordering::Relaxed);
                crate::log_throttled!(4, |_| {
                    let summary: Vec<String> = patched
                        .iter()
                        .map(|d| format!("{}:{} flags={:#x} hwnd=0x{:x}", d.usage_page, d.usage, d.flags, d.hwnd_target as usize))
                        .collect();
                    log!("window: RegisterRawInputDevices upgraded {upgraded} of {count} device(s) to RIDEV_INPUTSINK [{}]", summary.join(", "));
                });
                return rc;
            }
        }
        // SAFETY: Forwards original caller arguments to `RegisterRawInputDevices`.
        let rc = unsafe { hook.call(devices, count, cb_size) };
        if rc != 0 {
            record_raw_devnotify(slice, fallback);
            crate::log_throttled!(4, |_| {
                let summary: Vec<String> = slice
                    .iter()
                    .map(|d| format!("{}:{} flags={:#x} hwnd=0x{:x}", d.usage_page, d.usage, d.flags, d.hwnd_target as usize))
                    .collect();
                log!("window: RegisterRawInputDevices passed through {count} device(s) [{}]", summary.join(", "));
            });
        }
        rc
    }
}
