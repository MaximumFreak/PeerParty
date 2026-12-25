use peerparty_core::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use peerparty_protocol::input_shm::WM_APP_CURSOR;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BLACK_BRUSH, ClientToScreen, GetStockObject, HBRUSH, ScreenToClient,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, MapVirtualKeyW, ReleaseCapture, SetCapture, VK_F4,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::cursor::{
    HIDE_POINTER, LAST_MOUSE_MS, PointerChange, STILL_MOVES, desired_cursor_at, mono_ms, moved,
    pointer_over_focused, set_pointer_change,
};
use super::dwm::client_size;
use super::{
    ForwardedInput, HostWindow, WindowData, compositor_monitor, in_dpi_of, is_peer_compositor,
    on_frames, release_of, window_data,
};
use crate::compositor::map_point_to_source_uv_rotated;
use crate::instance::InstanceConn;

pub(in super::super) struct ReleaseArgs<'a> {
    pub(in super::super) ev: ForwardedInput,
    pub(in super::super) held: Held,
    pub(in super::super) focus: usize,
    pub(in super::super) is_focus_out: bool,
    pub(in super::super) forward_kb: bool,
    pub(in super::super) forward_mouse: bool,
    pub(in super::super) instances: &'a [InstanceConn],
}

/// A key or mouse button down in a game window, until it's let go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Held {
    Key(usize),
    /// A mouse button, by the message that lets it go (and which X button).
    Button(u32, u16),
}

/// The mouse button a message is about, by the message that lets it go.
pub(super) fn button(msg: u32, w: WPARAM) -> Option<Held> {
    let x = ((w >> 16) & 0xffff) as u16;
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP => Some(Held::Button(WM_LBUTTONUP, 0)),
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP => Some(Held::Button(WM_RBUTTONUP, 0)),
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK | WM_MBUTTONUP => Some(Held::Button(WM_MBUTTONUP, 0)),
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP => Some(Held::Button(WM_XBUTTONUP, x)),
        _ => None,
    }
}

/// What `ev` presses, if anything.
pub(super) fn pressed(ev: &ForwardedInput) -> Option<Held> {
    match *ev {
        ForwardedInput::Key {
            msg: WM_KEYDOWN | WM_SYSKEYDOWN,
            w,
            ..
        } => Some(Held::Key(w)),
        ForwardedInput::Mouse {
            msg,
            w,
            is_button_down: true,
            ..
        } => button(msg, w),
        ForwardedInput::Mouse {
            msg: msg @ (WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK | WM_MBUTTONDBLCLK | WM_XBUTTONDBLCLK),
            w,
            ..
        } => button(msg, w),
        _ => None,
    }
}

/// What `ev` lets go, if anything.
pub(in super::super) fn released(ev: &ForwardedInput) -> Option<Held> {
    match *ev {
        ForwardedInput::Key {
            msg: WM_KEYUP | WM_SYSKEYUP,
            w,
            ..
        } => Some(Held::Key(w)),
        ForwardedInput::Mouse {
            msg: msg @ (WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP),
            w,
            ..
        } => button(msg, w),
        _ => None,
    }
}

pub(super) fn input_queue() -> &'static Mutex<Vec<ForwardedInput>> {
    static Q: OnceLock<Mutex<Vec<ForwardedInput>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(Vec::new()))
}

fn push_input(ev: ForwardedInput) {
    let mut q = input_queue().lock();
    if q.len() < 256 {
        q.push(ev);
    }
}

/// Drains and coalesces back-to-back `WM_MOUSEMOVE` events from all compositor outputs.
pub(in super::super) fn drain_input() -> Vec<ForwardedInput> {
    let events: Vec<ForwardedInput> = std::mem::take(&mut *input_queue().lock());
    if events.is_empty() {
        return events;
    }
    let mut coalesced: Vec<ForwardedInput> = Vec::with_capacity(events.len());
    for ev in events {
        if let (
            Some(ForwardedInput::Mouse {
                monitor: pm,
                msg: prev_msg,
                w: prev_w,
                ..
            }),
            ForwardedInput::Mouse {
                monitor,
                msg: WM_MOUSEMOVE,
                w,
                ..
            },
        ) = (coalesced.last_mut(), ev)
            && *pm == monitor
            && *prev_msg == WM_MOUSEMOVE
            && *prev_w == w
        {
            if let Some(last) = coalesced.last_mut() {
                *last = ev;
            }
            continue;
        }
        coalesced.push(ev);
    }
    coalesced
}

pub(super) const NO_CLICK: u64 = u64::MAX;

/// A click's position packed into `CLICK`, and back.
pub(in super::super) fn pack(x: i32, y: i32) -> u64 {
    u64::from(x as u32) | u64::from(y as u32) << 32
}

pub(in super::super) fn unpack(v: u64) -> Option<(i32, i32)> {
    (v != NO_CLICK).then_some((v as u32 as i32, (v >> 32) as u32 as i32))
}

pub(super) fn is_session_chord_vk(vk: usize) -> bool {
    matches!(
        vk as u32,
        0x45 | 0x4C | 0x5A | 0x30..=0x39 | 0x60..=0x69 | 0xDB | 0xDD
    )
}

pub(super) fn is_session_chord(vk: usize) -> bool {
    // SAFETY: `GetKeyState` accepts any virtual-key code with no preconditions.
    crate::ctrl_alt(|k| unsafe { GetKeyState(k) } < 0) && is_session_chord_vk(vk)
}

/// Checks whether a `WM_CHAR` message originated from a `Ctrl+Alt` session chord by
/// mapping its hardware scan code (bits 16..23 of `lparam`) back to a virtual-key code,
/// instead of comparing the UTF-16 character code in `wparam` against VK constants.
fn is_session_chord_char(l: LPARAM) -> bool {
    // SAFETY: `GetKeyState` accepts any virtual-key code with no preconditions.
    if !crate::ctrl_alt(|k| unsafe { GetKeyState(k) } < 0) {
        return false;
    }
    let scan = ((l as usize) >> 16) & 0xff;
    if scan == 0 {
        return false;
    }
    // `MAPVK_VSC_TO_VK` (1)
    // SAFETY: `MapVirtualKeyW` accepts any integer scan code and map type.
    let vk = unsafe { MapVirtualKeyW(scan as u32, 1) } as usize;
    is_session_chord_vk(vk)
}

/// Resolves the compositor `(hwnd, monitor)` that should receive a `WM_MOUSEWHEEL` /
/// `WM_MOUSEHWHEEL` message delivered to focused window `focused_hwnd`. Win32 sends wheel
/// messages to the keyboard-focused window even when the cursor hovers over another
/// monitor's compositor window, so prefer the hovered peer compositor window when present.
pub(super) fn resolve_wheel_target(
    focused_hwnd: HWND,
    focused_monitor: Option<usize>,
    under_hwnd: HWND,
    under_monitor: Option<usize>,
) -> (HWND, Option<usize>) {
    if !under_hwnd.is_null() && under_hwnd != focused_hwnd && under_monitor.is_some() {
        (under_hwnd, under_monitor)
    } else {
        (focused_hwnd, focused_monitor)
    }
}

pub(super) unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Called by Win32 as the window procedure for `h` on its owning thread; `window_data(h)`
    // returns `Some` only while `GWLP_USERDATA` points to a live `WindowData`.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        handle_session_msg(h, m, w, l, window_data(h))
    }))
    // SAFETY: Default window procedure for any message if the handler panicked.
    .unwrap_or_else(|_| unsafe { DefWindowProcW(h, m, w, l) })
}

/// Handles mouse button and move messages for `handle_session_msg`.
///
/// # Safety
/// `h` must be a valid Win32 window handle processing a window message on its owning thread.
unsafe fn handle_mouse_msg(
    h: HWND,
    m: u32,
    w: WPARAM,
    l: LPARAM,
    wd: Option<&WindowData>,
) -> LRESULT {
    let (x, y) = (
        i32::from(l as u16 as i16),
        i32::from((l >> 16) as u16 as i16),
    );
    let is_button_down = matches!(
        m,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
    );
    if m == WM_MOUSEMOVE
        && let Some(d) = wd
        && !moved(&d.last_move, x, y)
    {
        STILL_MOVES.fetch_add(1, Ordering::Relaxed);
        return 0;
    }
    if m == WM_MOUSEMOVE || is_button_down {
        LAST_MOUSE_MS.store(mono_ms(), Ordering::Relaxed);
        if let Some(d) = wd
            && !d.overlay_owns_pointer.load(Ordering::Relaxed)
            && (!HIDE_POINTER.load(Ordering::Relaxed) || !pointer_over_focused(h, wd))
            && d.idle_hide_pointer.swap(false, Ordering::Relaxed)
        {
            set_pointer_change(PointerChange::Showed);
            let cur = desired_cursor_at(h, wd);
            // SAFETY: `cur` is a valid cursor handle (or null to hide) returned by `desired_cursor_at`.
            unsafe { SetCursor(cur) };
            super::cursor::drain_deferred_cursors_except(cur as usize);
        }
    }
    let monitor = wd.map_or(0, |d| d.monitor);
    if wd.is_some_and(|d| crate::input::local_fallback_monitor() == Some(d.monitor)) {
        let mut pt = POINT { x, y };
        // SAFETY: `h` is a valid HWND and `&mut pt` is a valid writable `POINT`.
        unsafe { ClientToScreen(h, &mut pt) };
        crate::input::push_local(crate::input::Input::Pos { x: pt.x, y: pt.y });
        match m {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                // SAFETY: `h` is a valid HWND on the current thread.
                unsafe { SetCapture(h) };
                crate::input::push_local_button(true, true);
            }
            WM_LBUTTONUP => {
                crate::input::push_local_button(true, false);
                // SAFETY: `GetCapture` and `ReleaseCapture` have no unsafe preconditions.
                if !crate::input::local_buttons_held() && unsafe { GetCapture() } == h {
                    // SAFETY: `h` currently holds capture as verified above.
                    unsafe { ReleaseCapture() };
                }
            }
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
                // SAFETY: `h` is a valid HWND on the current thread.
                unsafe { SetCapture(h) };
                crate::input::push_local_button(false, true);
            }
            WM_RBUTTONUP => {
                crate::input::push_local_button(false, false);
                // SAFETY: `GetCapture` and `ReleaseCapture` have no unsafe preconditions.
                if !crate::input::local_buttons_held() && unsafe { GetCapture() } == h {
                    // SAFETY: `h` currently holds capture as verified above.
                    unsafe { ReleaseCapture() };
                }
            }
            _ => {}
        }
        return 0;
    }
    if m == WM_LBUTTONDOWN
        && let Some(d) = wd
    {
        d.click.store(pack(x, y), Ordering::Release);
    }
    push_input(ForwardedInput::Mouse {
        monitor,
        msg: m,
        w,
        cx: x,
        cy: y,
        is_wheel: false,
        is_button_down,
    });
    0
}

/// Handles mouse wheel messages for `handle_session_msg`.
///
/// # Safety
/// `h` must be a valid Win32 window handle processing a window message on its owning thread.
unsafe fn handle_wheel_msg(
    h: HWND,
    m: u32,
    w: WPARAM,
    l: LPARAM,
    wd: Option<&WindowData>,
) -> LRESULT {
    let screen_pt = POINT {
        x: i32::from(l as u16 as i16),
        y: i32::from((l >> 16) as u16 as i16),
    };
    // SAFETY: `POINT` is a plain value struct; `WindowFromPoint` may return null.
    let under = unsafe { WindowFromPoint(screen_pt) };
    let under_mon = (!under.is_null() && under != h)
        .then(|| compositor_monitor(under as usize))
        .flatten();
    let (target_hwnd, wheel_mon) = resolve_wheel_target(h, wd.map(|d| d.monitor), under, under_mon);
    if wheel_mon.is_some() && crate::input::local_fallback_monitor() == wheel_mon {
        if m == WM_MOUSEWHEEL {
            let delta = (w >> 16) as u16 as i16;
            crate::input::push_local(crate::input::Input::Wheel(delta as f32 / 120.0));
        }
        return 0;
    }
    let mut pt = screen_pt;
    // SAFETY: `target_hwnd` is either `h` or a live peer compositor HWND; `&mut pt` is valid.
    unsafe { ScreenToClient(target_hwnd, &mut pt) };
    let monitor = wheel_mon.unwrap_or(0);
    push_input(ForwardedInput::Mouse {
        monitor,
        msg: m,
        w,
        cx: pt.x,
        cy: pt.y,
        is_wheel: true,
        is_button_down: false,
    });
    0
}

/// Handles keyboard and char messages; returns `Some(LRESULT)` when handled or `None`
/// to fall through to `DefWindowProcW` (e.g. `Alt+F4`).
fn handle_key_msg(m: u32, w: WPARAM, l: LPARAM, wd: Option<&WindowData>) -> Option<LRESULT> {
    let local_fallback =
        wd.is_some_and(|d| crate::input::local_fallback_monitor() == Some(d.monitor));
    match m {
        WM_KEYDOWN => {
            if local_fallback {
                if !is_session_chord(w) {
                    crate::input::push_local_key(w as u32, true);
                }
                return Some(0);
            }
            if !is_session_chord(w) {
                push_input(ForwardedInput::Key {
                    msg: m,
                    w,
                    l,
                    only_if_held: false,
                });
            }
            Some(0)
        }
        WM_KEYUP => {
            if local_fallback {
                crate::input::push_local_key(w as u32, false);
                return Some(0);
            }
            push_input(ForwardedInput::Key {
                msg: m,
                w,
                l,
                only_if_held: is_session_chord(w),
            });
            Some(0)
        }
        WM_CHAR => {
            if local_fallback {
                return Some(0);
            }
            if !is_session_chord_char(l) {
                push_input(ForwardedInput::Key {
                    msg: m,
                    w,
                    l,
                    only_if_held: false,
                });
            }
            Some(0)
        }
        WM_SYSKEYDOWN if w != usize::from(VK_F4) => {
            if local_fallback {
                if !is_session_chord(w) {
                    crate::input::push_local_key(w as u32, true);
                }
                return Some(0);
            }
            if !is_session_chord(w) {
                push_input(ForwardedInput::Key {
                    msg: m,
                    w,
                    l,
                    only_if_held: false,
                });
            }
            Some(0)
        }
        WM_SYSKEYUP if w != usize::from(VK_F4) => {
            if local_fallback {
                crate::input::push_local_key(w as u32, false);
                return Some(0);
            }
            push_input(ForwardedInput::Key {
                msg: m,
                w,
                l,
                only_if_held: is_session_chord(w),
            });
            Some(0)
        }
        _ => None,
    }
}

/// Handles a compositor session Win32 message for either a standalone `HostWindow` or
/// the persistent `shell_win` HWND while in `ShellMode::Session`.
///
/// # Safety
/// `h` must be a valid Win32 window handle currently processing a window message on its
/// owning thread, and `wd` (if `Some`) must point to the `WindowData` associated with `h`.
pub unsafe fn handle_session_msg(
    h: HWND,
    m: u32,
    w: WPARAM,
    l: LPARAM,
    wd: Option<&WindowData>,
) -> LRESULT {
    match m {
        WM_SIZE => {
            if w != SIZE_MINIMIZED as usize
                && let Some(d) = wd
            {
                d.resized.store(true, Ordering::Release);
            }
        }
        WM_MOVE | WM_DPICHANGED => {
            if let Some(d) = wd {
                d.resized.store(true, Ordering::Release);
            }
        }
        WM_DISPLAYCHANGE => {
            if let Some(d) = wd {
                d.display_changed.store(true, Ordering::Release);
            }
        }
        WM_KILLFOCUS => {
            if !is_peer_compositor(w) {
                if wd.is_some_and(|d| crate::input::local_fallback_monitor() == Some(d.monitor)) {
                    crate::input::release_local_state();
                }
                push_input(ForwardedInput::ReleaseAll);
            }
        }
        WM_CANCELMODE => {
            if wd.is_some_and(|d| crate::input::local_fallback_monitor() == Some(d.monitor)) {
                crate::input::release_local_state();
            }
            push_input(ForwardedInput::ReleaseAll);
        }
        WM_CAPTURECHANGED => {
            if wd.is_some_and(|d| crate::input::local_fallback_monitor() == Some(d.monitor)) {
                crate::input::release_local_state();
            }
        }
        WM_ACTIVATE if w & 0xffff == WA_INACTIVE as usize => {
            if !is_peer_compositor(l as usize) {
                push_input(ForwardedInput::ReleaseAll);
            }
        }
        m if m == WM_APP_CURSOR => {
            if let Some(d) = wd {
                d.cursor_dirty.store(true, Ordering::Release);
            }
            return 0;
        }
        WM_SETCURSOR if (l & 0xffff) as u32 == HTCLIENT => {
            let cur = desired_cursor_at(h, wd);
            // SAFETY: `cur` is a valid cursor handle (or null to hide) returned by `desired_cursor_at`.
            unsafe { SetCursor(cur) };
            super::cursor::drain_deferred_cursors_except(cur as usize);
            return 1;
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN
        | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MBUTTONDBLCLK
        | WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK => {
            // SAFETY: Caller guarantees `h` is a valid HWND processing a message on its thread.
            return unsafe { handle_mouse_msg(h, m, w, l, wd) };
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            // SAFETY: Caller guarantees `h` is a valid HWND processing a message on its thread.
            return unsafe { handle_wheel_msg(h, m, w, l, wd) };
        }
        WM_KEYDOWN | WM_KEYUP | WM_CHAR | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            if let Some(res) = handle_key_msg(m, w, l, wd) {
                return res;
            }
        }
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            if wd.is_some_and(|d| d.stage_active.load(Ordering::Acquire)) {
                // SAFETY: `h` is a valid HWND; null rect validates the entire client area.
                unsafe { windows_sys::Win32::Graphics::Gdi::ValidateRect(h, std::ptr::null()) };
            } else {
                paint_labels(h, wd);
            }
            return 0;
        }
        // Ask the running game copies to close cleanly; the session ends with them.
        WM_CLOSE => {
            if let Some(d) = wd {
                d.close_requested.store(true, Ordering::Release);
            }
            return 0;
        }
        _ => {}
    }
    // SAFETY: Caller guarantees `h` is a valid HWND processing a window message.
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// Paints the window's black background and each empty pane's label, centred in it.
pub(super) fn paint_labels(h: HWND, wd: Option<&WindowData>) {
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, CreateFontW, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject,
        DrawTextW, EndPaint, FillRect, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor,
        TRANSPARENT,
    };
    // SAFETY: `PAINTSTRUCT` is plain-old-data where all zeroes is a valid initial value.
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    // SAFETY: `h` is a valid HWND handling `WM_PAINT` and `&mut ps` is valid.
    let dc = unsafe { BeginPaint(h, &mut ps) };
    if dc.is_null() {
        return;
    }
    // SAFETY: `dc` is a valid paint DC and `BLACK_BRUSH` is a stock GDI brush.
    unsafe { FillRect(dc, &ps.rcPaint, GetStockObject(BLACK_BRUSH) as HBRUSH) };
    if wd.is_some_and(|d| d.stage_active.load(Ordering::Acquire)) {
        // SAFETY: Pairs with the successful `BeginPaint` call above.
        unsafe { EndPaint(h, &ps) };
        return;
    }
    let labels = wd.map(|d| d.labels.lock().clone()).unwrap_or_default();
    // SAFETY: `dc` is a valid paint DC.
    unsafe {
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00a0_a0a0);
    }
    let face: Vec<u16> = "Segoe UI".encode_utf16().chain(Some(0)).collect();
    for (_, p, text) in labels {
        let height = (p.height / 24).clamp(14, 40) as i32;
        // SAFETY: `face` is a NUL-terminated UTF-16 font family name.
        let font =
            unsafe { CreateFontW(-height, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()) };
        // SAFETY: `dc` is a valid paint DC and `font` is owned by this loop iteration.
        let old = unsafe { SelectObject(dc, font) };
        let mut r = RECT {
            left: p.x,
            top: p.y,
            right: p.x + p.width as i32,
            bottom: p.y + p.height as i32,
        };
        let mut w: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: `w` is a valid UTF-16 buffer of length `w.len()`, `&mut r` is valid, and
        // `old` is restored before deleting `font`.
        unsafe {
            DrawTextW(
                dc,
                w.as_mut_ptr(),
                w.len() as i32,
                &mut r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(dc, old);
            DeleteObject(font);
        }
    }
    // SAFETY: Pairs with the successful `BeginPaint` call above.
    unsafe { EndPaint(h, &ps) };
}

impl HostWindow {
    /// Releases every key and mouse button currently held in game windows on this output.
    pub fn release_all_pressed(&mut self, focus: usize) {
        if !self.pressed.is_empty() {
            self.notes.push((focus, format!("session: the session's window lost the keyboard: {} key(s) and button(s) still down in the games let go", self.pressed.len())));
        }
        for (held, hwnd, lp) in self.pressed.drain(..) {
            let (msg, w, l) = release_of(held, lp);
            // SAFETY: `PostMessageW` safely rejects invalid window handles.
            unsafe { PostMessageW(hwnd as HWND, msg, w, l) };
        }
    }

    /// Releases keys and/or mouse buttons currently held in game windows on this output
    /// when input forwarding is paused (e.g. an overlay or Layout Studio takes capture).
    pub fn release_pressed_matching(&mut self, release_keys: bool, release_buttons: bool) {
        if (!release_keys && !release_buttons) || self.pressed.is_empty() {
            return;
        }
        let mut i = 0;
        while i < self.pressed.len() {
            let matches = match self.pressed[i].0 {
                Held::Key(_) => release_keys,
                Held::Button(_, _) => release_buttons,
            };
            if matches {
                let (held, hwnd, lp) = self.pressed.swap_remove(i);
                let (msg, w, l) = release_of(held, lp);
                // SAFETY: `PostMessageW` safely rejects invalid window handles.
                unsafe { PostMessageW(hwnd as HWND, msg, w, l) };
            } else {
                i += 1;
            }
        }
    }

    pub(in super::super) fn has_pressed(&self, held: Held) -> bool {
        self.pressed.iter().any(|(h, _, _)| *h == held)
    }

    /// Delivers a key/button release to whichever game window on this output got the press.
    pub(in super::super) fn handle_release(&mut self, args: ReleaseArgs<'_>) {
        let ReleaseArgs {
            ev,
            held,
            focus,
            is_focus_out,
            forward_kb,
            forward_mouse,
            instances,
        } = args;
        let Some(i) = self.pressed.iter().position(|(h, _, _)| *h == held) else {
            return;
        };
        let (_, hwnd, lp) = self.pressed.swap_remove(i);
        let here = self
            .shown
            .get(focus)
            .and_then(|s| s.as_ref())
            .map(|s| s.source as isize);
        let allow = match ev {
            ForwardedInput::Key { .. } => forward_kb,
            ForwardedInput::Mouse { .. } => forward_mouse,
            ForwardedInput::ReleaseAll => false,
        };
        if allow && is_focus_out && here == Some(hwnd) && self.forward_event(ev, focus, instances) {
            return;
        }
        let (msg, w, lp) = match ev {
            ForwardedInput::Mouse { msg, w, .. } => (msg, w, lp),
            ForwardedInput::Key { msg, w, l, .. } => {
                (msg, w, l | peerparty_protocol::session::FORWARDED_KEY)
            }
            ForwardedInput::ReleaseAll => return,
        };
        // SAFETY: `PostMessageW` safely rejects invalid window handles.
        unsafe { PostMessageW(hwnd as HWND, msg, w, lp) };
    }

    /// Forwards a single keyboard or mouse event to pane `focus` hosted on this output.
    /// Returns false when nothing received the event.
    pub(in super::super) fn forward_event(
        &mut self,
        ev: ForwardedInput,
        focus: usize,
        instances: &[InstanceConn],
    ) -> bool {
        match ev {
            ForwardedInput::Mouse {
                msg,
                w,
                cx,
                cy,
                is_wheel,
                is_button_down,
                ..
            } => {
                let Some(Some(s)) = self.shown.get(focus) else {
                    return false;
                };
                let src = s.source as HWND;
                // A click or wheel turn on the bars beside the frames, or on an empty
                // grid cell, is on nothing of the game's: dropped, not moved onto the
                // frames' edge.
                let clicks = is_button_down
                    || is_wheel
                    || matches!(
                        msg,
                        WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK | WM_MBUTTONDBLCLK | WM_XBUTTONDBLCLK
                    );
                if clicks && !on_frames(s.dest, cx, cy) {
                    // The first few, for the log.
                    static TOLD: std::sync::atomic::AtomicU32 =
                        std::sync::atomic::AtomicU32::new(0);
                    if TOLD.fetch_add(1, Ordering::Relaxed) < 3 {
                        let d = s.dest;
                        self.notes.push((focus, format!("session: a click at ({cx}, {cy}) beside the frames (drawn at {}x{} at ({}, {})) went to no game", d.width, d.height, d.x, d.y)));
                    }
                    return false;
                }
                let dest = s.dest;
                let uv = s.uv;
                let rot = s.rotation;
                let Some((gx, gy, sx, sy)) = in_dpi_of(src, || {
                    let (cw, ch) = client_size(src);
                    let (gx, gy) = map_point_to_source_uv_rotated(cx, cy, dest, uv, cw, ch, rot)?;
                    let mut screen_pt = POINT { x: gx, y: gy };
                    // SAFETY: `src` is a tracked game window handle and `&mut screen_pt` is valid.
                    unsafe { ClientToScreen(src, &mut screen_pt) };
                    Some((gx, gy, screen_pt.x, screen_pt.y))
                }) else {
                    return false;
                };
                let screen_pt = POINT { x: sx, y: sy };
                if self.cursor_screen.len() <= focus {
                    self.cursor_screen.resize(focus + 1, None);
                }
                self.cursor_screen[focus] = Some((screen_pt.x, screen_pt.y));
                let lp = if is_wheel {
                    ((screen_pt.x as u16 as u32) | ((screen_pt.y as u16 as u32) << 16)) as LPARAM
                } else {
                    ((gx as u16 as u32) | ((gy as u16 as u32) << 16)) as LPARAM
                };
                if let Some(held) = pressed(&ev) {
                    self.press(held, src as isize, lp);
                }
                // True QS_MOUSEMOVE-style coalescing: keep at most one WM_MOUSEMOVE in
                // flight in the game's posted queue once its hook acknowledges moves;
                // the hook refreshes lparam from the live hardware cursor on delivery.
                if msg == WM_MOUSEMOVE
                    && let Some(ch) = instances
                        .get(focus)
                        .and_then(|inst| inst.input.as_ref())
                        .and_then(|b| b.cursor_channel())
                {
                    let seq = ch.record_move(w as u32, gx, gy);
                    if self.last_move_posted.len() <= focus {
                        self.last_move_posted.resize(focus + 1, 0);
                        self.last_move_at.resize(focus + 1, Instant::now());
                    }
                    let last = self.last_move_posted[focus];
                    let in_flight = ch.coalescing_active()
                        && last != 0
                        && !ch.is_move_acked(last)
                        && self.last_move_at[focus].elapsed() < Duration::from_millis(16);
                    if in_flight {
                        return true;
                    }
                    self.last_move_posted[focus] = seq;
                    self.last_move_at[focus] = Instant::now();
                }
                // SAFETY: `PostMessageW` safely rejects invalid window handles.
                unsafe { PostMessageW(src, msg, w, lp) };
            }
            ForwardedInput::Key { msg, w, l, .. } => {
                let Some(Some(s)) = self.shown.get(focus) else {
                    return false;
                };
                let src = s.source as isize;
                // This window's message loop already made the key's WM_CHAR, posted
                // next: the mark keeps the game's TranslateMessage from making it
                // again (the hook, window.rs `forwarded_key`).
                let l = if msg == WM_CHAR {
                    l
                } else {
                    l | peerparty_protocol::session::FORWARDED_KEY
                };
                if let Some(held) = pressed(&ev) {
                    self.press(held, src, l);
                }
                // SAFETY: `PostMessageW` safely rejects invalid window handles.
                unsafe { PostMessageW(src as HWND, msg, w, l) };
            }
            ForwardedInput::ReleaseAll => return false,
        }
        true
    }

    /// `held` went down in the game window `hwnd` (with `lp`, for its release).
    fn press(&mut self, held: Held, hwnd: isize, lp: LPARAM) {
        self.pressed.retain(|(h, _, _)| *h != held);
        if self.pressed.len() < 64 {
            self.pressed.push((held, hwnd, lp));
        }
    }
}
