//! Win32 window procedure for the unified launcher/session shell.

use super::*;

/// # Safety
/// Must be called by Windows as the window procedure for a shell window created with
/// `Arc::as_ptr(state)` as `lpCreateParams`.
pub(super) unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    // SAFETY: Caller guarantees valid Win32 window procedure parameters for this shell window.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        wnd_proc_inner(hwnd, msg, wp, lp)
    }))
    // SAFETY: `DefWindowProcW` is safe to call with the original window procedure arguments.
    .unwrap_or_else(|_| unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
}

/// # Safety
/// Same requirements as `wnd_proc`.
unsafe fn wnd_proc_inner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: For `WM_NCCREATE`, Win32 passes a valid pointer to `CREATESTRUCTW` in `lp`.
        let cs = unsafe { &*(lp as *const CREATESTRUCTW) };
        // SAFETY: Stores the `ShellState` pointer created by `create_shell_window` in `GWLP_USERDATA`.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize) };
        // SAFETY: Forwards `WM_NCCREATE` to `DefWindowProcW` with original arguments.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // SAFETY: Reads the `ShellState` pointer previously stored in `GWLP_USERDATA`.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ShellState;
    if ptr.is_null() {
        // SAFETY: Forwards unhandled messages when `ShellState` is not attached or detached.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // SAFETY: `ptr` is non-null and remains valid until `shutdown_shell_window` clears `GWLP_USERDATA`.
    let st = unsafe { &*ptr };

    // SAFETY: `hwnd` and `st` are valid on the window's owning thread.
    if let Some(res) = unsafe { handle_app_msg(hwnd, msg, wp, lp, st) } {
        return res;
    }
    if st.mode() == ShellMode::Session {
        // SAFETY: `hwnd` and `st` are valid on the window's owning thread.
        return unsafe { handle_session_mode_msg(hwnd, msg, wp, lp, st) };
    }

    let ppp = effective_ppp(st);
    // SAFETY: `hwnd` and `st` are valid on the window's owning thread.
    if let Some(res) = unsafe { handle_nonclient_msg(hwnd, msg, wp, lp, st, ppp) } {
        return res;
    }
    // SAFETY: `hwnd` and `st` are valid on the window's owning thread.
    if let Some(res) = unsafe { handle_window_msg(hwnd, msg, wp, lp, st, ppp) } {
        return res;
    }
    // SAFETY: `hwnd` and `st` are valid on the window's owning thread.
    if let Some(res) = unsafe { handle_pointer_msg(hwnd, msg, wp, lp, st, ppp) } {
        return res;
    }
    // SAFETY: `hwnd` and `st` are valid on the window's owning thread.
    if let Some(res) = unsafe { handle_keyboard_msg(hwnd, msg, wp, lp, st) } {
        return res;
    }
    // SAFETY: Forwards remaining messages to `DefWindowProcW`.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn push_event(st: &ShellState, ev: egui::Event) {
    st.events.lock().push_back(ev);
    st.repaint.store(true, Ordering::Release);
}

fn effective_ppp(st: &ShellState) -> f32 {
    let ppp_bits = st.launching_ppp_bits.load(Ordering::Acquire);
    if ppp_bits != 0 {
        f32::from_bits(ppp_bits)
    } else {
        (st.dpi.load(Ordering::Relaxed).max(96) as f32) / 96.0
    }
}

fn custom_chrome_active(st: &ShellState) -> bool {
    st.lifecycle.snapshot().custom_chrome_active()
}

fn sync_minimize_from_wm_size(st: &ShellState, wp: WPARAM) {
    if wp == SIZE_MINIMIZED as WPARAM {
        st.lifecycle.transition(LifecycleEvent::Minimize);
    } else if wp == SIZE_RESTORED as WPARAM || wp == SIZE_MAXIMIZED as WPARAM {
        st.lifecycle.transition(LifecycleEvent::RestoreFromMinimize);
    }
}

/// Handles shell-wide `WM_APP_*` control messages and `WM_DESTROY` regardless of mode.
///
/// # Safety
/// Must be called on `hwnd`'s owning thread with valid Win32 message parameters for `msg`.
unsafe fn handle_app_msg(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    st: &ShellState,
) -> Option<LRESULT> {
    match msg {
        WM_APP_MORPH_TO_SESSION => {
            if lp != 0 {
                // SAFETY: Sender of `WM_APP_MORPH_TO_SESSION` passes a valid `&mut MorphParams` in `lp`.
                let params = unsafe { &mut *(lp as *mut MorphParams) };
                // SAFETY: Called on `hwnd`'s owning thread with valid `st` and `params`.
                unsafe { morph_to_session(hwnd, st, params) };
            }
            Some(0)
        }
        WM_APP_RESTORE_TO_SHELL => {
            if lp != 0 {
                // SAFETY: Sender of `WM_APP_RESTORE_TO_SHELL` passes a valid `&mut RestoreParams` in `lp`.
                let params = unsafe { &mut *(lp as *mut RestoreParams) };
                let gpu = params.gpu.take();
                // SAFETY: Called on `hwnd`'s owning thread with valid `st`.
                unsafe {
                    restore_to_shell(hwnd, st, params.keep_fullscreen, params.defer_geometry, gpu)
                };
            }
            Some(0)
        }
        WM_APP_UPDATE_CURSOR => {
            // SAFETY: Called on `hwnd`'s owning thread with valid `st`.
            unsafe { update_session_cursor(hwnd, wp, st) };
            Some(0)
        }
        WM_DESTROY => {
            // SAFETY: Restores standard arrow cursor on window destruction.
            unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW)) };
            peerparty_host::compositor::win::drain_deferred_cursors();
            // SAFETY: Forwards `WM_DESTROY` to `DefWindowProcW`.
            Some(unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
        }
        WM_APP_REPAINT => {
            st.repaint.store(true, Ordering::Release);
            Some(0)
        }
        _ => None,
    }
}

/// # Safety
/// Must be called on `hwnd`'s owning thread with a valid `ShellState`.
unsafe fn update_session_cursor(hwnd: HWND, wp: WPARAM, st: &ShellState) {
    if st.mode() != ShellMode::Session {
        peerparty_host::compositor::win::drain_deferred_cursors();
        return;
    }
    let wd_ptr = st.session_wdata.load(Ordering::Acquire);
    // SAFETY: In `ShellMode::Session`, `session_wdata` points to the active `WindowData`
    // cleared synchronously on `WM_APP_RESTORE_TO_SHELL`.
    let wd = (!wd_ptr.is_null()).then(|| unsafe { &*wd_ptr });
    let overlay_owns =
        wp != 0 || wd.is_some_and(|d| d.overlay_owns_pointer.load(Ordering::Relaxed));
    st.lifecycle
        .transition(LifecycleEvent::SetOverlayActive(overlay_owns));
    let mut pt = POINT { x: 0, y: 0 };
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `pt` and `rc` are valid stack locals; Win32 cursor/rect queries run on owning thread.
    unsafe {
        let inside = GetCursorPos(&mut pt) != 0
            && ScreenToClient(hwnd, &mut pt) != 0
            && GetClientRect(hwnd, &mut rc) != 0
            && pt.x >= rc.left
            && pt.y >= rc.top
            && pt.x < rc.right
            && pt.y < rc.bottom;
        if inside || overlay_owns {
            let cur = peerparty_host::compositor::win::desired_cursor_at(hwnd, wd);
            SetCursor(cur);
            peerparty_host::compositor::win::drain_deferred_cursors_except(cur as usize);
        } else {
            peerparty_host::compositor::win::drain_deferred_cursors_except(GetCursor() as usize);
        }
    }
}

/// Forwards window messages to the live split-screen compositor while in `ShellMode::Session`.
///
/// # Safety
/// Must be called on `hwnd`'s owning thread with valid Win32 message parameters.
unsafe fn handle_session_mode_msg(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    st: &ShellState,
) -> LRESULT {
    let wd_ptr = st.session_wdata.load(Ordering::Acquire);
    // SAFETY: In `ShellMode::Session`, `session_wdata` points to the live `WindowData`.
    let wd = (!wd_ptr.is_null()).then(|| unsafe { &*wd_ptr });
    if msg == WM_SIZE {
        sync_minimize_from_wm_size(st, wp);
    }
    if msg == WM_DPICHANGED {
        let new_dpi = (wp & 0xffff) as u32;
        if new_dpi >= 96 {
            st.dpi.store(new_dpi, Ordering::Release);
        }
        // SAFETY: Forwards `WM_DPICHANGED` with valid `hwnd` and `wd` to session handler.
        return unsafe {
            peerparty_host::compositor::win::handle_session_msg(hwnd, msg, wp, lp, wd)
        };
    }
    if msg == WM_GETMINMAXINFO {
        // SAFETY: Forwards `WM_GETMINMAXINFO` to `DefWindowProcW`.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // SAFETY: Forwards session window message with valid `hwnd` and `wd`.
    unsafe { peerparty_host::compositor::win::handle_session_msg(hwnd, msg, wp, lp, wd) }
}

/// Computes the Win32 `WM_NCHITTEST` resize edge/corner hit code for screen point `(x, y)`
/// inside window rect `wr` with resize border thickness `border`, or `None` if interior.
pub(super) fn resize_border_hittest(x: i32, y: i32, wr: RECT, border: i32) -> Option<isize> {
    let left = x < wr.left + border;
    let right = x >= wr.right - border;
    let top = y < wr.top + border;
    let bottom = y >= wr.bottom - border;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(HTTOPLEFT as isize),
        (_, true, true, _) => Some(HTTOPRIGHT as isize),
        (true, _, _, true) => Some(HTBOTTOMLEFT as isize),
        (_, true, _, true) => Some(HTBOTTOMRIGHT as isize),
        (true, _, _, _) => Some(HTLEFT as isize),
        (_, true, _, _) => Some(HTRIGHT as isize),
        (_, _, true, _) => Some(HTTOP as isize),
        (_, _, _, true) => Some(HTBOTTOM as isize),
        _ => None,
    }
}

/// Handles non-client chrome, painting suppression, and custom titlebar hit-testing.
///
/// # Safety
/// Must be called on `hwnd`'s owning thread with valid Win32 message parameters.
unsafe fn handle_nonclient_msg(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    st: &ShellState,
    ppp: f32,
) -> Option<LRESULT> {
    match msg {
        WM_NCCALCSIZE if wp != 0 && custom_chrome_active(st) => {
            // Remove the native Windows title bar so our unified 52px top bar IS the title
            // bar, while keeping WS_OVERLAPPEDWINDOW's native Aero Snap, resize, and shadow.
            // SAFETY: When `wp != 0` in `WM_NCCALCSIZE`, Win32 passes a valid `NCCALCSIZE_PARAMS` pointer in `lp`.
            let params = unsafe { &mut *(lp as *mut NCCALCSIZE_PARAMS) };
            // SAFETY: `IsZoomed` only queries window state for `hwnd`.
            if unsafe { IsZoomed(hwnd) } != 0 {
                let (fx, fy) = win_dwm::maximized_frame_padding(hwnd);
                params.rgrc[0].left += fx;
                params.rgrc[0].top += fy;
                params.rgrc[0].right -= fx;
                params.rgrc[0].bottom -= fy;
            }
            Some(0)
        }
        WM_ERASEBKGND => Some(1),
        WM_PAINT => {
            // D3D11/DComp owns the entire surface; validate immediately so DefWindowProcW
            // never paints BLACK_BRUSH over the live swap chain.
            // SAFETY: Null rect validates the entire client area of `hwnd`.
            unsafe { ValidateRect(hwnd, std::ptr::null()) };
            Some(0)
        }
        WM_NCACTIVATE if custom_chrome_active(st) => {
            // Pass lParam = -1 so Win32 updates activation state without painting default
            // non-client titlebar/border chrome over our custom D3D11 top bar.
            // SAFETY: `DefWindowProcW` handles `WM_NCACTIVATE` with `lParam = -1`.
            Some(unsafe { DefWindowProcW(hwnd, msg, wp, -1) })
        }
        WM_NCHITTEST if custom_chrome_active(st) => {
            // SAFETY: Called on `hwnd`'s owning thread with valid `st`.
            Some(unsafe { handle_nchittest(hwnd, msg, wp, lp, st, ppp) })
        }
        _ => None,
    }
}

/// # Safety
/// Must be called on `hwnd`'s owning thread with valid Win32 message parameters.
unsafe fn handle_nchittest(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    st: &ShellState,
    ppp: f32,
) -> LRESULT {
    // SAFETY: Forwards `WM_NCHITTEST` to `DefWindowProcW` with original arguments.
    let hit = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    if hit != HTCLIENT as isize {
        return hit;
    }
    let x = (lp & 0xffff) as i16 as i32;
    let y = ((lp >> 16) & 0xffff) as i16 as i32;
    // SAFETY: `IsZoomed` only queries window state for `hwnd`.
    if unsafe { IsZoomed(hwnd) } == 0 {
        // SAFETY: `RECT` is a plain-old-data Win32 struct safe to zero-initialize.
        let mut wr: RECT = unsafe { std::mem::zeroed() };
        // SAFETY: `wr` is valid for writes by `GetWindowRect`.
        if unsafe { GetWindowRect(hwnd, &mut wr) } != 0 {
            let border = (6.0 * ppp).round() as i32;
            if let Some(res) = resize_border_hittest(x, y, wr, border) {
                return res;
            }
        }
    }
    if let Some(dr) = *st.drag_rect_px.lock() {
        let mut pt = POINT { x, y };
        // SAFETY: `pt` is a valid stack `POINT` for `ScreenToClient`.
        if unsafe { ScreenToClient(hwnd, &mut pt) } != 0
            && pt.x >= dr.left
            && pt.x < dr.right
            && pt.y >= dr.top
            && pt.y < dr.bottom
        {
            return HTCAPTION as isize;
        }
    }
    HTCLIENT as isize
}

/// Handles window lifecycle, geometry, DPI changes, focus, and cursor messages.
///
/// # Safety
/// Must be called on `hwnd`'s owning thread with valid Win32 message parameters.
unsafe fn handle_window_msg(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    st: &ShellState,
    ppp: f32,
) -> Option<LRESULT> {
    match msg {
        WM_CLOSE => {
            st.close_requested.store(true, Ordering::Release);
            st.repaint.store(true, Ordering::Release);
            Some(0)
        }
        WM_GETMINMAXINFO => {
            // SAFETY: For `WM_GETMINMAXINFO`, Win32 passes a valid `*mut MINMAXINFO` in `lp`.
            let mmi = unsafe { &mut *(lp as *mut MINMAXINFO) };
            mmi.ptMinTrackSize.x = (MIN_W as f32 * ppp).round() as i32;
            mmi.ptMinTrackSize.y = (MIN_H as f32 * ppp).round() as i32;
            Some(0)
        }
        WM_SIZE => {
            sync_minimize_from_wm_size(st, wp);
            st.resized.store(true, Ordering::Release);
            st.repaint.store(true, Ordering::Release);
            Some(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wp & 0xffff) as u32;
            if new_dpi >= 96 {
                st.dpi.store(new_dpi, Ordering::Release);
            }
            if st.lifecycle.snapshot().allows_dpi_resize() {
                // SAFETY: For `WM_DPICHANGED`, Win32 passes a valid `*const RECT` in `lp`.
                let r = unsafe { &*(lp as *const RECT) };
                // SAFETY: Repositions valid `hwnd` on its owning thread.
                unsafe {
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            st.resized.store(true, Ordering::Release);
            st.repaint.store(true, Ordering::Release);
            Some(0)
        }
        WM_SETFOCUS => {
            st.focused.store(true, Ordering::Release);
            push_event(st, egui::Event::WindowFocused(true));
            Some(0)
        }
        WM_KILLFOCUS => {
            st.focused.store(false, Ordering::Release);
            push_event(st, egui::Event::WindowFocused(false));
            Some(0)
        }
        WM_SETCURSOR => {
            if (lp & 0xffff) as u32 == HTCLIENT {
                let icon = *st.cursor.lock();
                // SAFETY: Loads a standard system cursor resource and applies it to the thread.
                unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), win32_cursor(icon))) };
                return Some(1);
            }
            // SAFETY: Forwards non-client `WM_SETCURSOR` to `DefWindowProcW`.
            Some(unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
        }
        _ => None,
    }
}

fn push_pointer_button(
    st: &ShellState,
    lp: LPARAM,
    ppp: f32,
    button: PointerButton,
    pressed: bool,
) {
    push_event(
        st,
        egui::Event::PointerButton {
            pos: lparam_pos(lp, ppp),
            button,
            pressed,
            modifiers: current_modifiers(),
        },
    );
}

/// Handles mouse movement, button clicks, and wheel scrolling for launcher `egui`.
///
/// # Safety
/// Must be called on `hwnd`'s owning thread with valid Win32 message parameters.
unsafe fn handle_pointer_msg(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    st: &ShellState,
    ppp: f32,
) -> Option<LRESULT> {
    match msg {
        WM_MOUSEMOVE => {
            if !st.pointer_in_client.swap(true, Ordering::AcqRel) {
                let mut tme = windows_sys::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<
                        windows_sys::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT,
                    >() as u32,
                    dwFlags: windows_sys::Win32::UI::Input::KeyboardAndMouse::TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: `tme` is initialized with `cbSize` and valid `hwndTrack`.
                unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::TrackMouseEvent(&mut tme)
                };
            }
            push_event(st, egui::Event::PointerMoved(lparam_pos(lp, ppp)));
            Some(0)
        }
        WM_MOUSELEAVE => {
            st.pointer_in_client.store(false, Ordering::Release);
            push_event(st, egui::Event::PointerGone);
            Some(0)
        }
        WM_NCMOUSEMOVE => {
            if st.pointer_in_client.swap(false, Ordering::AcqRel) {
                push_event(st, egui::Event::PointerGone);
            }
            // SAFETY: Forwards `WM_NCMOUSEMOVE` to `DefWindowProcW`.
            Some(unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            // SAFETY: Captures mouse input for valid `hwnd` on its owning thread.
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd) };
            push_pointer_button(st, lp, ppp, PointerButton::Primary, true);
            Some(0)
        }
        WM_LBUTTONUP => {
            // SAFETY: Releases mouse capture on the owning thread.
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture() };
            push_pointer_button(st, lp, ppp, PointerButton::Primary, false);
            Some(0)
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
            push_pointer_button(st, lp, ppp, PointerButton::Secondary, true);
            Some(0)
        }
        WM_RBUTTONUP => {
            push_pointer_button(st, lp, ppp, PointerButton::Secondary, false);
            Some(0)
        }
        WM_MBUTTONDOWN => {
            push_pointer_button(st, lp, ppp, PointerButton::Middle, true);
            Some(0)
        }
        WM_MBUTTONUP => {
            push_pointer_button(st, lp, ppp, PointerButton::Middle, false);
            Some(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) as u16 as i16) as f32 / 120.0;
            push_event(
                st,
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, delta * 120.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: current_modifiers(),
                },
            );
            Some(0)
        }
        WM_MOUSEHWHEEL => {
            let delta = ((wp >> 16) as u16 as i16) as f32 / 120.0;
            push_event(
                st,
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(-delta * 120.0, 0.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: current_modifiers(),
                },
            );
            Some(0)
        }
        _ => None,
    }
}

/// Decodes a UTF-16 code unit from `WM_CHAR`, pairing high/low surrogates across messages.
pub(super) fn decode_utf16_char(surrogate: &mut Option<u16>, unit: u16) -> Option<char> {
    if (0xD800..=0xDBFF).contains(&unit) {
        *surrogate = Some(unit);
        None
    } else if (0xDC00..=0xDFFF).contains(&unit) {
        surrogate
            .take()
            .and_then(|hi| char::decode_utf16([hi, unit]).next()?.ok())
    } else {
        *surrogate = None;
        char::from_u32(u32::from(unit))
    }
}

/// Handles keyboard key-down/up, clipboard shortcuts, and UTF-16 character input.
///
/// # Safety
/// Must be called on `hwnd`'s owning thread with valid Win32 message parameters.
unsafe fn handle_keyboard_msg(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    st: &ShellState,
) -> Option<LRESULT> {
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp as u32;
            let mods = current_modifiers();
            let repeat = (lp & (1 << 30)) != 0;
            if mods.ctrl && !mods.alt {
                match vk {
                    0x43 => push_event(st, egui::Event::Copy),
                    0x58 => push_event(st, egui::Event::Cut),
                    0x56 => {
                        if let Some(txt) = read_clipboard_text(hwnd) {
                            push_event(st, egui::Event::Paste(txt));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(key) = vk_to_egui_key(vk) {
                push_event(
                    st,
                    egui::Event::Key {
                        key,
                        physical_key: Some(key),
                        pressed: true,
                        repeat,
                        modifiers: mods,
                    },
                );
            }
            if msg == WM_SYSKEYDOWN && vk == 0x73 {
                // SAFETY: Forwards Alt+F4 to `DefWindowProcW` for default window close handling.
                return Some(unsafe { DefWindowProcW(hwnd, msg, wp, lp) }); // Alt+F4
            }
            Some(0)
        }
        WM_KEYUP | WM_SYSKEYUP => {
            if let Some(key) = vk_to_egui_key(wp as u32) {
                push_event(
                    st,
                    egui::Event::Key {
                        key,
                        physical_key: Some(key),
                        pressed: false,
                        repeat: false,
                        modifiers: current_modifiers(),
                    },
                );
            }
            Some(0)
        }
        WM_CHAR => {
            let mut sur = st.surrogate.lock();
            if let Some(c) = decode_utf16_char(&mut sur, wp as u16)
                && !c.is_control()
            {
                push_event(st, egui::Event::Text(c.to_string()));
            }
            Some(0)
        }
        _ => None,
    }
}
