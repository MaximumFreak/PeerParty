//! Win32/DWM window styling, clipboard, cursor, icon, and input-mapping helpers.

use super::*;

pub(super) fn rect_to_px(r: Rect, ppp: f32) -> RECT {
    RECT {
        left: (r.min.x * ppp).round() as i32,
        top: (r.min.y * ppp).round() as i32,
        right: (r.max.x * ppp).round() as i32,
        bottom: (r.max.y * ppp).round() as i32,
    }
}

pub(super) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub(super) fn current_modifiers() -> Modifiers {
    let down = |vk: u16| unsafe { GetKeyState(i32::from(vk)) } < 0;
    let ctrl = down(VK_CONTROL);
    Modifiers { alt: down(VK_MENU), ctrl, shift: down(VK_SHIFT), mac_cmd: false, command: ctrl }
}

pub(super) fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut r) } == 0 {
        return (1280, 800);
    }
    ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32)
}

pub(super) fn window_place(hwnd: HWND) -> Option<WindowPlace> {
    if unsafe { IsIconic(hwnd) } != 0 {
        return None;
    }
    let maximized = unsafe { IsZoomed(hwnd) } != 0;
    let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
    wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    if unsafe { GetWindowPlacement(hwnd, &mut wp) } == 0 {
        return None;
    }
    let r = wp.rcNormalPosition;
    let dpi_u32 = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let scale = dpi_u32 as f32 / 96.0;
    // Clamp in logical points AFTER dividing by DPI scale so high-DPI monitors never
    // shrink saved dimensions below MIN_W x MIN_H logical points.
    let w = ((r.right - r.left) as f32 / scale).max(MIN_W as f32);
    let h = ((r.bottom - r.top) as f32 / scale).max(MIN_H as f32);
    Some(WindowPlace { x: r.left as f32 / scale, y: r.top as f32 / scale, w, h, maximized, dpi: Some(dpi_u32) })
}

pub(super) type DwmSetAttrFn = unsafe extern "system" fn(HWND, u32, *const i32, u32) -> i32;

pub(super) fn dwm_set_window_attribute() -> Option<DwmSetAttrFn> {
    static FN: std::sync::OnceLock<Option<DwmSetAttrFn>> = std::sync::OnceLock::new();
    *FN.get_or_init(|| {
        let dll = wide("dwmapi.dll");
        let h = unsafe { LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if h.is_null() {
            return None;
        }
        unsafe { GetProcAddress(h, c"DwmSetWindowAttribute".as_ptr().cast()) }.map(|p| unsafe { std::mem::transmute(p) })
    })
}

pub(super) fn set_dark_titlebar(hwnd: HWND) {
    if let Some(f) = dwm_set_window_attribute() {
        let dark = 1i32;
        // DWMWA_USE_IMMERSIVE_DARK_MODE (20 on Win10 2004+/Win11, 19 on older Win10).
        unsafe {
            let _ = f(hwnd, 20, &dark, 4);
            let _ = f(hwnd, 19, &dark, 4);
        }
    }
}

/// Extends the DWM frame by `top` pixels into the top of the client area (`1` so our
/// custom-chrome borderless `WS_OVERLAPPEDWINDOW` keeps Windows' native drop shadow and
/// crisp edges; `0` in fullscreen `WS_POPUP` session mode to preserve DirectFlip/MPO).
pub(super) fn extend_frame_for_shadow(hwnd: HWND, top: i32) {
    #[repr(C)]
    struct DwmMargins {
        left: i32,
        right: i32,
        top: i32,
        bottom: i32,
    }
    type ExtendFn = unsafe extern "system" fn(HWND, *const DwmMargins) -> i32;
    static FN: std::sync::OnceLock<Option<ExtendFn>> = std::sync::OnceLock::new();
    let f = *FN.get_or_init(|| {
        let dll = wide("dwmapi.dll");
        let h = unsafe { LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if h.is_null() {
            return None;
        }
        unsafe { GetProcAddress(h, c"DwmExtendFrameIntoClientArea".as_ptr().cast()) }.map(|p| unsafe { std::mem::transmute(p) })
    });
    if let Some(f) = f {
        let m = DwmMargins { left: 0, right: 0, top, bottom: 0 };
        unsafe {
            let _ = f(hwnd, &m);
        }
    }
}

/// Sets Windows 11 `DWMWA_WINDOW_CORNER_PREFERENCE` (`1` = `DWMWCP_DONOTROUND` for
/// borderless DirectFlip/MPO promotion, `0` = `DWMWCP_DEFAULT` when restored).
pub(super) fn set_window_corner_preference(hwnd: HWND, pref: i32) {
    if let Some(f) = dwm_set_window_attribute() {
        unsafe {
            let _ = f(hwnd, 33, &pref, 4);
        }
    }
}

/// Enables or disables DWM window transition animations (`DWMWA_TRANSITIONS_FORCEDISABLED`)
/// so restoring desktop chrome does not play a jarring bounce animation.
pub(super) fn set_dwm_transitions_disabled(hwnd: HWND, disabled: bool) {
    if let Some(f) = dwm_set_window_attribute() {
        let val = i32::from(disabled);
        unsafe {
            let _ = f(hwnd, 3, &val, 4);
        }
    }
}

/// Waits for DWM to complete the current composition pass so the newly presented frame is
/// visible before re-enabling DWM transition animations.
pub(super) fn dwm_flush() {
    type FlushFn = unsafe extern "system" fn() -> i32;
    static FN: std::sync::OnceLock<Option<FlushFn>> = std::sync::OnceLock::new();
    let f = *FN.get_or_init(|| {
        let dll = wide("dwmapi.dll");
        let h = unsafe { LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if h.is_null() {
            return None;
        }
        unsafe { GetProcAddress(h, c"DwmFlush".as_ptr().cast()) }.map(|p| unsafe { std::mem::transmute(p) })
    });
    if let Some(f) = f {
        unsafe {
            let _ = f();
        }
    }
}

pub(super) fn create_icon(size: usize) -> HICON {
    let rgba = crate::icon_art::icon_rgba(size);
    let mut bgra = vec![0u8; rgba.len()];
    for (src, dst) in rgba.chunks_exact(4).zip(bgra.chunks_exact_mut(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = src[3];
    }
    unsafe {
        let color = windows_sys::Win32::Graphics::Gdi::CreateBitmap(size as i32, size as i32, 1, 32, bgra.as_ptr().cast());
        let mask_bytes = vec![0u8; (size * size).div_ceil(8)];
        let mask = windows_sys::Win32::Graphics::Gdi::CreateBitmap(size as i32, size as i32, 1, 1, mask_bytes.as_ptr().cast());
        let ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&ii);
        windows_sys::Win32::Graphics::Gdi::DeleteObject(color);
        windows_sys::Win32::Graphics::Gdi::DeleteObject(mask);
        icon
    }
}

pub(crate) fn read_clipboard_text(hwnd: HWND) -> Option<String> {
    if unsafe { OpenClipboard(hwnd) } == 0 {
        return None;
    }
    let out = unsafe {
        let h = GetClipboardData(CF_UNICODETEXT);
        if h.is_null() {
            None
        } else {
            let ptr = GlobalLock(h) as *const u16;
            if ptr.is_null() {
                None
            } else {
                let mut len = 0usize;
                while *ptr.add(len) != 0 && len < 65_536 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                GlobalUnlock(h);
                Some(s)
            }
        }
    };
    unsafe { CloseClipboard() };
    out
}

pub(crate) fn write_clipboard_text(hwnd: HWND, text: &str) {
    let w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    if unsafe { OpenClipboard(hwnd) } == 0 {
        return;
    }
    unsafe {
        EmptyClipboard();
        let bytes = w.len() * 2;
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !h.is_null() {
            let dst = GlobalLock(h) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
                GlobalUnlock(h);
                SetClipboardData(CF_UNICODETEXT, h);
            }
        }
        CloseClipboard();
    }
}

pub(crate) fn open_url(url: &str) {
    let dll = wide("shell32.dll");
    let h = unsafe { LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if h.is_null() {
        return;
    }
    type ShellExec = unsafe extern "system" fn(HWND, *const u16, *const u16, *const u16, *const u16, i32) -> isize;
    if let Some(p) = unsafe { GetProcAddress(h, c"ShellExecuteW".as_ptr().cast()) } {
        let f: ShellExec = unsafe { std::mem::transmute(p) };
        let op = wide("open");
        let target = wide(url);
        unsafe { f(std::ptr::null_mut(), op.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    }
}

pub(super) fn win32_cursor(icon: CursorIcon) -> *const u16 {
    match icon {
        CursorIcon::PointingHand => IDC_HAND,
        CursorIcon::Text => IDC_IBEAM,
        CursorIcon::ResizeHorizontal | CursorIcon::ResizeEast | CursorIcon::ResizeWest => IDC_SIZEWE,
        CursorIcon::ResizeVertical | CursorIcon::ResizeNorth | CursorIcon::ResizeSouth => IDC_SIZENS,
        CursorIcon::ResizeNwSe | CursorIcon::ResizeNorthWest | CursorIcon::ResizeSouthEast => IDC_SIZENWSE,
        CursorIcon::ResizeNeSw | CursorIcon::ResizeNorthEast | CursorIcon::ResizeSouthWest => IDC_SIZENESW,
        CursorIcon::Move | CursorIcon::Grab | CursorIcon::Grabbing => IDC_SIZEALL,
        CursorIcon::NotAllowed | CursorIcon::NoDrop => IDC_NO,
        CursorIcon::Wait | CursorIcon::Progress => IDC_WAIT,
        CursorIcon::Crosshair => IDC_CROSS,
        _ => IDC_ARROW,
    }
}

pub(crate) fn vk_to_egui_key(vk: u32) -> Option<Key> {
    Some(match vk {
        0x08 => Key::Backspace,
        0x09 => Key::Tab,
        0x0D => Key::Enter,
        0x1B => Key::Escape,
        0x20 => Key::Space,
        0x21 => Key::PageUp,
        0x22 => Key::PageDown,
        0x23 => Key::End,
        0x24 => Key::Home,
        0x25 => Key::ArrowLeft,
        0x26 => Key::ArrowUp,
        0x27 => Key::ArrowRight,
        0x28 => Key::ArrowDown,
        0x2D => Key::Insert,
        0x2E => Key::Delete,
        0x30 | 0x60 => Key::Num0,
        0x31 | 0x61 => Key::Num1,
        0x32 | 0x62 => Key::Num2,
        0x33 | 0x63 => Key::Num3,
        0x34 | 0x64 => Key::Num4,
        0x35 | 0x65 => Key::Num5,
        0x36 | 0x66 => Key::Num6,
        0x37 | 0x67 => Key::Num7,
        0x38 | 0x68 => Key::Num8,
        0x39 | 0x69 => Key::Num9,
        0x41 => Key::A,
        0x42 => Key::B,
        0x43 => Key::C,
        0x44 => Key::D,
        0x45 => Key::E,
        0x46 => Key::F,
        0x47 => Key::G,
        0x48 => Key::H,
        0x49 => Key::I,
        0x4A => Key::J,
        0x4B => Key::K,
        0x4C => Key::L,
        0x4D => Key::M,
        0x4E => Key::N,
        0x4F => Key::O,
        0x50 => Key::P,
        0x51 => Key::Q,
        0x52 => Key::R,
        0x53 => Key::S,
        0x54 => Key::T,
        0x55 => Key::U,
        0x56 => Key::V,
        0x57 => Key::W,
        0x58 => Key::X,
        0x59 => Key::Y,
        0x5A => Key::Z,
        0x70 => Key::F1,
        0x71 => Key::F2,
        0x72 => Key::F3,
        0x73 => Key::F4,
        0x74 => Key::F5,
        0x75 => Key::F6,
        0x76 => Key::F7,
        0x77 => Key::F8,
        0x78 => Key::F9,
        0x79 => Key::F10,
        0x7A => Key::F11,
        0x7B => Key::F12,
        0xBB => Key::Plus,
        0xBC => Key::Comma,
        0xBD => Key::Minus,
        0xBE => Key::Period,
        0xBF => Key::Slash,
        0xDB => Key::OpenBracket,
        0xDD => Key::CloseBracket,
        _ => return None,
    })
}

pub(super) fn lparam_pos(lp: LPARAM, ppp: f32) -> Pos2 {
    let x = (lp & 0xffff) as i16 as f32;
    let y = ((lp >> 16) & 0xffff) as i16 as f32;
    pos2(x / ppp, y / ppp)
}

