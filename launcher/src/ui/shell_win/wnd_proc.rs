//! Win32 window procedure for the unified launcher/session shell.

use super::*;

pub(super) unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        wnd_proc_inner(hwnd, msg, wp, lp)
    }))
    .unwrap_or_else(|_| unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
}

unsafe fn wnd_proc_inner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe { &*(lp as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize) };
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ShellState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let st = unsafe { &*ptr };

    if let Some(res) = unsafe { handle_app_msg(hwnd, msg, wp, lp, st) } {
        return res;
    }
    if st.mode() == ShellMode::Session {
        return unsafe { handle_session_mode_msg(hwnd, msg, wp, lp, st) };
    }

    let ppp = effective_ppp(st);
    if let Some(res) = unsafe { handle_nonclient_msg(hwnd, msg, wp, lp, st, ppp) } {
        return res;
    }
    if let Some(res) = unsafe { handle_window_msg(hwnd, msg, wp, lp, st, ppp) } {
        return res;
    }
    if let Some(res) = unsafe { handle_pointer_msg(hwnd, msg, wp, lp, st, ppp) } {
        return res;
    }
    if let Some(res) = unsafe { handle_keyboard_msg(hwnd, msg, wp, lp, st) } {
        return res;
    }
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
    !st.couch.load(Ordering::Relaxed) && !st.fullscreen_morphed.load(Ordering::Acquire)
}

/// Handles shell-wide `WM_APP_*` control messages and `WM_DESTROY` regardless of mode.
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
                let params = unsafe { &mut *(lp as *mut MorphParams) };
                unsafe { morph_to_session(hwnd, st, params) };
            }
            Some(0)
        }
        WM_APP_RESTORE_TO_LAUNCHER => {
            if lp != 0 {
                let params = unsafe { &mut *(lp as *mut RestoreParams) };
                let gpu = params.gpu.take();
                unsafe {
                    restore_to_launcher(
                        hwnd,
                        st,
                        params.keep_fullscreen,
                        params.defer_geometry,
                        gpu,
                    )
                };
            }
            Some(0)
        }
        WM_APP_UPDATE_CURSOR => {
            unsafe { update_session_cursor(hwnd, wp, st) };
            Some(0)
        }
        WM_DESTROY => {
            unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW)) };
            crate::host::compositor::win::drain_deferred_cursors();
            Some(unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
        }
        WM_APP_REPAINT => {
            st.repaint.store(true, Ordering::Release);
            Some(0)
        }
        _ => None,
    }
}

unsafe fn update_session_cursor(hwnd: HWND, wp: WPARAM, st: &ShellState) {
    if st.mode() != ShellMode::Session {
        crate::host::compositor::win::drain_deferred_cursors();
        return;
    }
    let wd_ptr = st.session_wdata.load(Ordering::Acquire);
    let wd = (!wd_ptr.is_null()).then(|| unsafe { &*wd_ptr });
    let overlay_owns =
        wp != 0 || wd.is_some_and(|d| d.overlay_owns_pointer.load(Ordering::Relaxed));
    let mut pt = POINT { x: 0, y: 0 };
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe {
        let inside = GetCursorPos(&mut pt) != 0
            && ScreenToClient(hwnd, &mut pt) != 0
            && GetClientRect(hwnd, &mut rc) != 0
            && pt.x >= rc.left
            && pt.y >= rc.top
            && pt.x < rc.right
            && pt.y < rc.bottom;
        if inside || overlay_owns {
            let cur = crate::host::compositor::win::desired_cursor_at(hwnd, wd);
            SetCursor(cur);
            crate::host::compositor::win::drain_deferred_cursors_except(cur as usize);
        } else {
            crate::host::compositor::win::drain_deferred_cursors_except(GetCursor() as usize);
        }
    }
}

/// Forwards window messages to the live split-screen compositor while in `ShellMode::Session`.
unsafe fn handle_session_mode_msg(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    st: &ShellState,
) -> LRESULT {
    let wd_ptr = st.session_wdata.load(Ordering::Acquire);
    let wd = (!wd_ptr.is_null()).then(|| unsafe { &*wd_ptr });
    if msg == WM_DPICHANGED {
        let new_dpi = (wp & 0xffff) as u32;
        if new_dpi >= 96 {
            st.dpi.store(new_dpi, Ordering::Release);
        }
        return unsafe { crate::host::compositor::win::handle_session_msg(hwnd, msg, wp, lp, wd) };
    }
    if msg == WM_GETMINMAXINFO {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    unsafe { crate::host::compositor::win::handle_session_msg(hwnd, msg, wp, lp, wd) }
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
            let params = unsafe { &mut *(lp as *mut NCCALCSIZE_PARAMS) };
            if unsafe { IsZoomed(hwnd) } != 0 {
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                let pad = unsafe {
                    windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
                };
                let fx = unsafe {
                    windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                } + pad;
                let fy = unsafe {
                    windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)
                } + pad;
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
            unsafe { ValidateRect(hwnd, std::ptr::null()) };
            Some(0)
        }
        WM_NCACTIVATE if custom_chrome_active(st) => {
            // Pass lParam = -1 so Win32 updates activation state without painting default
            // non-client titlebar/border chrome over our custom D3D11 top bar.
            Some(unsafe { DefWindowProcW(hwnd, msg, wp, -1) })
        }
        WM_NCHITTEST if custom_chrome_active(st) => {
            Some(unsafe { handle_nchittest(hwnd, msg, wp, lp, st, ppp) })
        }
        _ => None,
    }
}

unsafe fn handle_nchittest(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    st: &ShellState,
    ppp: f32,
) -> LRESULT {
    let hit = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    if hit != HTCLIENT as isize {
        return hit;
    }
    let x = (lp & 0xffff) as i16 as i32;
    let y = ((lp >> 16) & 0xffff) as i16 as i32;
    if unsafe { IsZoomed(hwnd) } == 0 {
        let mut wr: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetWindowRect(hwnd, &mut wr) } != 0 {
            let border = (6.0 * ppp).round() as i32;
            if let Some(res) = resize_border_hittest(x, y, wr, border) {
                return res;
            }
        }
    }
    if let Some(dr) = *st.drag_rect_px.lock() {
        let mut pt = POINT { x, y };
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
            let mmi = unsafe { &mut *(lp as *mut MINMAXINFO) };
            mmi.ptMinTrackSize.x = (MIN_W as f32 * ppp).round() as i32;
            mmi.ptMinTrackSize.y = (MIN_H as f32 * ppp).round() as i32;
            Some(0)
        }
        WM_SIZE => {
            st.resized.store(true, Ordering::Release);
            st.repaint.store(true, Ordering::Release);
            Some(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wp & 0xffff) as u32;
            if new_dpi >= 96 {
                st.dpi.store(new_dpi, Ordering::Release);
            }
            if !st.restoring_placement.load(Ordering::Acquire)
                && !st.fullscreen_morphed.load(Ordering::Acquire)
            {
                let r = unsafe { &*(lp as *const RECT) };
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
                unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), win32_cursor(icon))) };
                return Some(1);
            }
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
            Some(unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd) };
            push_pointer_button(st, lp, ppp, PointerButton::Primary, true);
            Some(0)
        }
        WM_LBUTTONUP => {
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
