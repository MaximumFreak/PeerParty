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

    match msg {
        WM_APP_MORPH_TO_SESSION => {
            if lp != 0 {
                let params = unsafe { &mut *(lp as *mut MorphParams) };
                unsafe { morph_to_session(hwnd, st, params) };
            }
            return 0;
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
            return 0;
        }
        WM_APP_UPDATE_CURSOR => {
            if st.mode() == ShellMode::Session {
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
                        crate::host::compositor::win::drain_deferred_cursors_except(
                            GetCursor() as usize
                        );
                    }
                }
            } else {
                crate::host::compositor::win::drain_deferred_cursors();
            }
            return 0;
        }
        WM_DESTROY => {
            unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW)) };
            crate::host::compositor::win::drain_deferred_cursors();
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        WM_APP_REPAINT => {
            st.repaint.store(true, Ordering::Release);
            return 0;
        }
        _ => {}
    }

    if st.mode() == ShellMode::Session {
        let wd_ptr = st.session_wdata.load(Ordering::Acquire);
        let wd = (!wd_ptr.is_null()).then(|| unsafe { &*wd_ptr });
        if msg == WM_DPICHANGED {
            let new_dpi = (wp & 0xffff) as u32;
            if new_dpi >= 96 {
                st.dpi.store(new_dpi, Ordering::Release);
            }
            return unsafe {
                crate::host::compositor::win::handle_session_msg(hwnd, msg, wp, lp, wd)
            };
        }
        if msg == WM_GETMINMAXINFO {
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        return unsafe { crate::host::compositor::win::handle_session_msg(hwnd, msg, wp, lp, wd) };
    }

    let ppp_bits = st.launching_ppp_bits.load(Ordering::Acquire);
    let ppp = if ppp_bits != 0 {
        f32::from_bits(ppp_bits)
    } else {
        (st.dpi.load(Ordering::Relaxed).max(96) as f32) / 96.0
    };
    let push = |ev: egui::Event| {
        st.events.lock().push_back(ev);
        st.repaint.store(true, Ordering::Release);
    };

    match msg {
        WM_NCCALCSIZE
            if wp != 0
                && !st.couch.load(Ordering::Relaxed)
                && !st.fullscreen_morphed.load(Ordering::Acquire) =>
        {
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
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            // D3D11/DComp owns the entire surface; validate immediately so DefWindowProcW
            // never paints BLACK_BRUSH over the live swap chain.
            unsafe { ValidateRect(hwnd, std::ptr::null()) };
            0
        }
        WM_NCACTIVATE
            if !st.couch.load(Ordering::Relaxed)
                && !st.fullscreen_morphed.load(Ordering::Acquire) =>
        {
            // Pass lParam = -1 so Win32 updates activation state without painting default
            // non-client titlebar/border chrome over our custom D3D11 top bar.
            unsafe { DefWindowProcW(hwnd, msg, wp, -1) }
        }
        WM_NCHITTEST
            if !st.couch.load(Ordering::Relaxed)
                && !st.fullscreen_morphed.load(Ordering::Acquire) =>
        {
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
                    let left = x < wr.left + border;
                    let right = x >= wr.right - border;
                    let top = y < wr.top + border;
                    let bottom = y >= wr.bottom - border;
                    let edge = match (left, right, top, bottom) {
                        (true, _, true, _) => Some(HTTOPLEFT as isize),
                        (_, true, true, _) => Some(HTTOPRIGHT as isize),
                        (true, _, _, true) => Some(HTBOTTOMLEFT as isize),
                        (_, true, _, true) => Some(HTBOTTOMRIGHT as isize),
                        (true, _, _, _) => Some(HTLEFT as isize),
                        (_, true, _, _) => Some(HTRIGHT as isize),
                        (_, _, true, _) => Some(HTTOP as isize),
                        (_, _, _, true) => Some(HTBOTTOM as isize),
                        _ => None,
                    };
                    if let Some(res) = edge {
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
        WM_CLOSE => {
            st.close_requested.store(true, Ordering::Release);
            st.repaint.store(true, Ordering::Release);
            0
        }
        WM_GETMINMAXINFO => {
            let mmi = unsafe { &mut *(lp as *mut MINMAXINFO) };
            mmi.ptMinTrackSize.x = (MIN_W as f32 * ppp).round() as i32;
            mmi.ptMinTrackSize.y = (MIN_H as f32 * ppp).round() as i32;
            0
        }
        WM_SIZE => {
            st.resized.store(true, Ordering::Release);
            st.repaint.store(true, Ordering::Release);
            0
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
            0
        }
        WM_SETFOCUS => {
            st.focused.store(true, Ordering::Release);
            push(egui::Event::WindowFocused(true));
            0
        }
        WM_KILLFOCUS => {
            st.focused.store(false, Ordering::Release);
            push(egui::Event::WindowFocused(false));
            0
        }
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
            push(egui::Event::PointerMoved(lparam_pos(lp, ppp)));
            0
        }
        WM_MOUSELEAVE => {
            st.pointer_in_client.store(false, Ordering::Release);
            push(egui::Event::PointerGone);
            0
        }
        WM_NCMOUSEMOVE => {
            if st.pointer_in_client.swap(false, Ordering::AcqRel) {
                push(egui::Event::PointerGone);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd) };
            push(egui::Event::PointerButton {
                pos: lparam_pos(lp, ppp),
                button: PointerButton::Primary,
                pressed: true,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_LBUTTONUP => {
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture() };
            push(egui::Event::PointerButton {
                pos: lparam_pos(lp, ppp),
                button: PointerButton::Primary,
                pressed: false,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
            push(egui::Event::PointerButton {
                pos: lparam_pos(lp, ppp),
                button: PointerButton::Secondary,
                pressed: true,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_RBUTTONUP => {
            push(egui::Event::PointerButton {
                pos: lparam_pos(lp, ppp),
                button: PointerButton::Secondary,
                pressed: false,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_MBUTTONDOWN => {
            push(egui::Event::PointerButton {
                pos: lparam_pos(lp, ppp),
                button: PointerButton::Middle,
                pressed: true,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_MBUTTONUP => {
            push(egui::Event::PointerButton {
                pos: lparam_pos(lp, ppp),
                button: PointerButton::Middle,
                pressed: false,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) as u16 as i16) as f32 / 120.0;
            push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, delta * 120.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_MOUSEHWHEEL => {
            let delta = ((wp >> 16) as u16 as i16) as f32 / 120.0;
            push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(-delta * 120.0, 0.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp as u32;
            let mods = current_modifiers();
            let repeat = (lp & (1 << 30)) != 0;
            if mods.ctrl && !mods.alt {
                match vk {
                    0x43 => push(egui::Event::Copy),
                    0x58 => push(egui::Event::Cut),
                    0x56 => {
                        if let Some(txt) = read_clipboard_text(hwnd) {
                            push(egui::Event::Paste(txt));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(key) = vk_to_egui_key(vk) {
                push(egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: true,
                    repeat,
                    modifiers: mods,
                });
            }
            if msg == WM_SYSKEYDOWN && vk == 0x73 {
                return unsafe { DefWindowProcW(hwnd, msg, wp, lp) }; // Alt+F4
            }
            0
        }
        WM_KEYUP | WM_SYSKEYUP => {
            if let Some(key) = vk_to_egui_key(wp as u32) {
                push(egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: false,
                    repeat: false,
                    modifiers: current_modifiers(),
                });
            }
            0
        }
        WM_CHAR => {
            let unit = wp as u16;
            let mut sur = st.surrogate.lock();
            let ch = if (0xD800..=0xDBFF).contains(&unit) {
                *sur = Some(unit);
                None
            } else if (0xDC00..=0xDFFF).contains(&unit) {
                sur.take()
                    .and_then(|hi| char::decode_utf16([hi, unit]).next()?.ok())
            } else {
                *sur = None;
                char::from_u32(u32::from(unit))
            };
            if let Some(c) = ch
                && !c.is_control()
            {
                push(egui::Event::Text(c.to_string()));
            }
            0
        }
        WM_SETCURSOR => {
            if (lp & 0xffff) as u32 == HTCLIENT {
                let icon = *st.cursor.lock();
                unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), win32_cursor(icon))) };
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
