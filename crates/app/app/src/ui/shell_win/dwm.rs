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

pub(super) use peerparty_core::wide_str as wide;

pub(super) fn current_modifiers() -> Modifiers {
    // SAFETY: `GetKeyState` takes a plain virtual-key integer with no pointer or aliasing invariants.
    let down = |vk: u16| unsafe { GetKeyState(i32::from(vk)) } < 0;
    let ctrl = down(VK_CONTROL);
    Modifiers {
        alt: down(VK_MENU),
        ctrl,
        shift: down(VK_SHIFT),
        mac_cmd: false,
        command: ctrl,
    }
}

pub(super) fn client_size(hwnd: HWND) -> (u32, u32) {
    win_dwm::client_size_or(hwnd, (1280, 800), 1)
}

pub(super) fn window_place(hwnd: HWND) -> Option<WindowPlace> {
    // SAFETY: `IsIconic` safely returns 0 for any invalid or null HWND.
    if unsafe { IsIconic(hwnd) } != 0 {
        return None;
    }
    // SAFETY: `IsZoomed` safely returns 0 for any invalid or null HWND.
    let maximized = unsafe { IsZoomed(hwnd) } != 0;
    let wp = win_dwm::window_placement(hwnd)?;
    let r = wp.rcNormalPosition;
    let dpi_u32 = win_dwm::window_dpi(hwnd);
    let scale = win_dwm::dpi_scale(dpi_u32);
    // Clamp in logical points AFTER dividing by DPI scale so high-DPI monitors never
    // shrink saved dimensions below MIN_W x MIN_H logical points.
    let w = ((r.right - r.left) as f32 / scale).max(MIN_W as f32);
    let h = ((r.bottom - r.top) as f32 / scale).max(MIN_H as f32);
    Some(WindowPlace {
        x: r.left as f32 / scale,
        y: r.top as f32 / scale,
        w,
        h,
        maximized,
        dpi: Some(dpi_u32),
    })
}

pub(super) use win_dwm::{
    dwm_flush, extend_frame_into_client as extend_frame_for_shadow, set_dark_titlebar,
    set_dwm_transitions_disabled, set_window_corner_preference,
};

pub(super) fn create_icon(size: usize) -> HICON {
    let Some(pixel_count) = size.checked_mul(size).filter(|&n| n > 0) else {
        return std::ptr::null_mut();
    };
    let Ok(dim) = i32::try_from(size) else {
        return std::ptr::null_mut();
    };
    let rgba = peerparty_rt::icon_art::icon_rgba(size);
    let mut bgra = vec![0u8; rgba.len()];
    for (src, dst) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(bgra.as_chunks_mut::<4>().0)
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = src[3];
    }
    // SAFETY: `bgra` and `mask_bytes` are sized for `size * size` at 32bpp/1bpp respectively and
    // stay alive during `CreateBitmap`; both bitmaps are deleted after `CreateIconIndirect` or
    // on early failure if either allocation returns null.
    unsafe {
        let color =
            windows_sys::Win32::Graphics::Gdi::CreateBitmap(dim, dim, 1, 32, bgra.as_ptr().cast());
        if color.is_null() {
            return std::ptr::null_mut();
        }
        let mask_bytes = vec![0u8; pixel_count.div_ceil(8)];
        let mask = windows_sys::Win32::Graphics::Gdi::CreateBitmap(
            dim,
            dim,
            1,
            1,
            mask_bytes.as_ptr().cast(),
        );
        if mask.is_null() {
            windows_sys::Win32::Graphics::Gdi::DeleteObject(color);
            return std::ptr::null_mut();
        }
        let ii = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&ii);
        windows_sys::Win32::Graphics::Gdi::DeleteObject(color);
        windows_sys::Win32::Graphics::Gdi::DeleteObject(mask);
        icon
    }
}

pub(crate) fn read_clipboard_text(hwnd: HWND) -> Option<String> {
    // SAFETY: `OpenClipboard` accepts `hwnd` (or null) and returns 0 on failure.
    if unsafe { OpenClipboard(hwnd) } == 0 {
        return None;
    }
    // SAFETY: Clipboard is open for this thread; `ptr` is null-checked, bounded by both the
    // allocation's `GlobalSize` (in UTF-16 code units) and 65,536, copied into a `String`, and
    // unlocked before `CloseClipboard`.
    let out = unsafe {
        let h = GetClipboardData(CF_UNICODETEXT);
        if h.is_null() {
            None
        } else {
            let ptr = GlobalLock(h) as *const u16;
            if ptr.is_null() {
                None
            } else {
                let max_units = (GlobalSize(h) / std::mem::size_of::<u16>()).min(65_536);
                let mut len = 0usize;
                while len < max_units && *ptr.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                GlobalUnlock(h);
                Some(s)
            }
        }
    };
    // SAFETY: Pairs with the successful `OpenClipboard` call above.
    unsafe { CloseClipboard() };
    out
}

pub(crate) fn write_clipboard_text(hwnd: HWND, text: &str) {
    let w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let Some(bytes) = w.len().checked_mul(std::mem::size_of::<u16>()) else {
        return;
    };
    // SAFETY: `OpenClipboard` accepts `hwnd` (or null) and returns 0 on failure.
    if unsafe { OpenClipboard(hwnd) } == 0 {
        return;
    }
    // SAFETY: Clipboard is open; `h` is allocated with `GMEM_MOVEABLE` for `bytes`
    // (`w.len() * size_of::<u16>()`), copied into while locked, unlocked, and freed if
    // `SetClipboardData` fails to take ownership.
    unsafe {
        EmptyClipboard();
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !h.is_null() {
            let dst = GlobalLock(h) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
                GlobalUnlock(h);
                if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                    windows_sys::Win32::Foundation::GlobalFree(h);
                }
            } else {
                windows_sys::Win32::Foundation::GlobalFree(h);
            }
        }
        CloseClipboard();
    }
}

pub(super) fn win32_cursor(icon: CursorIcon) -> *const u16 {
    match icon {
        CursorIcon::PointingHand => IDC_HAND,
        CursorIcon::Text => IDC_IBEAM,
        CursorIcon::ResizeHorizontal | CursorIcon::ResizeEast | CursorIcon::ResizeWest => {
            IDC_SIZEWE
        }
        CursorIcon::ResizeVertical | CursorIcon::ResizeNorth | CursorIcon::ResizeSouth => {
            IDC_SIZENS
        }
        CursorIcon::ResizeNwSe | CursorIcon::ResizeNorthWest | CursorIcon::ResizeSouthEast => {
            IDC_SIZENWSE
        }
        CursorIcon::ResizeNeSw | CursorIcon::ResizeNorthEast | CursorIcon::ResizeSouthWest => {
            IDC_SIZENESW
        }
        CursorIcon::Move | CursorIcon::Grab | CursorIcon::Grabbing => IDC_SIZEALL,
        CursorIcon::NotAllowed | CursorIcon::NoDrop => IDC_NO,
        CursorIcon::Wait | CursorIcon::Progress => IDC_WAIT,
        CursorIcon::Crosshair => IDC_CROSS,
        _ => IDC_ARROW,
    }
}

pub(super) fn lparam_pos(lp: LPARAM, ppp: f32) -> Pos2 {
    let scale = ppp.max(0.75);
    let x = (lp & 0xffff) as i16 as f32;
    let y = ((lp >> 16) & 0xffff) as i16 as f32;
    pos2(x / scale, y / scale)
}
