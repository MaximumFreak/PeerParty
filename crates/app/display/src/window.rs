//! The overlay as a window of its own over a windowed or borderless game: a layered,
//! topmost popup that never takes focus or clicks (input reaches the overlay through
//! input.rs), showing the rendered frame with per-pixel alpha. Exclusive-fullscreen
//! games draw the frame themselves instead (frame.rs and the hook's present.rs).

use std::sync::Once;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use peerparty_gfx::raster::Canvas;

/// Topmost, click-through layered Win32 popup window for alpha-blended overlays.
pub struct Layered {
    hwnd: HWND,
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u32,
    size: (usize, usize),
    shown: bool,
    /// Where the window last went: a move redraws all of it.
    pos: (i32, i32),
}

static CLASS: Once = Once::new();
const CLASS_NAME: &[u16] = &[
    b'l' as u16,
    b'a' as u16,
    b'n' as u16,
    b'b' as u16,
    b'r' as u16,
    b'i' as u16,
    b'd' as u16,
    b'g' as u16,
    b'e' as u16,
    b'-' as u16,
    b'o' as u16,
    b'v' as u16,
    b'e' as u16,
    b'r' as u16,
    b'l' as u16,
    b'a' as u16,
    b'y' as u16,
    0,
];

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if m == WM_NCHITTEST {
            return HTTRANSPARENT as LRESULT;
        }
        if m == WM_MOUSEACTIVATE {
            return MA_NOACTIVATE as LRESULT;
        }
        // SAFETY: Forwarding standard window procedure arguments unchanged to `DefWindowProcW`.
        unsafe { DefWindowProcW(h, m, w, l) }
    }))
    .unwrap_or_else(|_| {
        // SAFETY: Forwarding original window procedure arguments after catching a panic.
        unsafe { DefWindowProcW(h, m, w, l) }
    })
}

impl Layered {
    /// Creates a new hidden layered overlay window, or `None` if Win32 creation fails.
    pub fn new() -> Option<Layered> {
        // SAFETY: Passing null returns the current executable's module handle.
        let module = unsafe { GetModuleHandleW(std::ptr::null()) };
        CLASS.call_once(|| {
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: module,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: CLASS_NAME.as_ptr(),
            };
            // SAFETY: `wc` is fully initialized with a static NUL-terminated class name.
            unsafe { RegisterClassW(&wc) };
        });
        // SAFETY: `CLASS_NAME` is a static NUL-terminated UTF-16 string and `module` is valid.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                CLASS_NAME.as_ptr(),
                CLASS_NAME.as_ptr(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                module,
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        // SAFETY: Passing null retrieves the screen DC.
        let screen = unsafe { GetDC(std::ptr::null_mut()) };
        // SAFETY: `screen` is either a valid DC handle or null (compatible with the screen).
        let dc = unsafe { CreateCompatibleDC(screen) };
        if !screen.is_null() {
            // SAFETY: `screen` was returned by `GetDC(null)` and is released once.
            unsafe { ReleaseDC(std::ptr::null_mut(), screen) };
        }
        if dc.is_null() {
            // SAFETY: `hwnd` was just created and is not owned elsewhere.
            unsafe { DestroyWindow(hwnd) };
            return None;
        }
        Some(Layered {
            hwnd,
            dc,
            bitmap: std::ptr::null_mut(),
            bits: std::ptr::null_mut(),
            size: (0, 0),
            shown: false,
            pos: (i32::MIN, 0),
        })
    }

    fn ensure(&mut self, w: usize, h: usize) -> bool {
        if self.size == (w, h) && !self.bits.is_null() {
            return true;
        }
        let (Ok(bi_w), Ok(bi_h)) = (i32::try_from(w), i32::try_from(h)) else {
            return false;
        };
        let Some(neg_h) = bi_h.checked_neg() else {
            return false;
        };
        // SAFETY: `BITMAPINFO` is plain-old-data and valid when zero-initialized.
        let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = bi_w;
        bi.bmiHeader.biHeight = neg_h;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB;
        let mut bits = std::ptr::null_mut();
        // SAFETY: `self.dc` is a valid compatible DC and `bi`/`bits` are valid pointers.
        let bmp = unsafe {
            CreateDIBSection(
                self.dc,
                &bi,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            )
        };
        if bmp.is_null() || bits.is_null() {
            if !bmp.is_null() {
                // SAFETY: `bmp` was just created and is not selected into any DC.
                unsafe { DeleteObject(bmp) };
            }
            return false;
        }
        // The old bitmap is selected into the DC, and a selected bitmap can't be deleted:
        // select the new one first, which lets the old one go.
        // SAFETY: `self.dc` and `bmp` are valid GDI handles owned by `self`.
        unsafe { SelectObject(self.dc, bmp) };
        if !self.bitmap.is_null() {
            // SAFETY: The old bitmap is no longer selected into `self.dc`.
            unsafe { DeleteObject(self.bitmap) };
        }
        self.bitmap = bmp;
        self.bits = bits.cast();
        self.size = (w, h);
        true
    }

    /// Shows `canvas` with its top-left at screen pixel (x, y). Only the `dirty`
    /// rectangles ([x0, y0, x1, y1] in canvas pixels) changed since the last call, unless
    /// the window moved or changed size.
    pub fn present(&mut self, canvas: &Canvas, x: i32, y: i32, dirty: &[[i32; 4]]) {
        let resized = self.size != (canvas.w, canvas.h);
        if canvas.w == 0
            || canvas.h == 0
            || canvas
                .w
                .checked_mul(canvas.h)
                .is_none_or(|n| canvas.px.len() < n)
            || !self.ensure(canvas.w, canvas.h)
        {
            return;
        }
        let full = resized || !self.shown || self.pos != (x, y);
        // Windows takes one rectangle: the one around them all.
        let [x0, y0, x1, y1] = if full {
            for row in 0..canvas.h {
                let at = row * canvas.w;
                // SAFETY: `row < canvas.h` and `self.bits` matches `(canvas.w, canvas.h)`;
                // source and destination buffers do not overlap.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        canvas.px.as_ptr().add(at),
                        self.bits.add(at),
                        canvas.w,
                    );
                }
            }
            [0, 0, canvas.w, canvas.h]
        } else {
            let mut u = [0i32; 4];
            let mut any = false;
            for r in dirty {
                let [rx0, ry0, rx1, ry1] =
                    peerparty_gfx::raster::clamp_rect(*r, canvas.w, canvas.h);
                if rx0 >= rx1 || ry0 >= ry1 {
                    continue;
                }
                for row in ry0..ry1 {
                    let at = row * canvas.w + rx0;
                    // SAFETY: `rx0..rx1` and `ry0..ry1` are clamped to `(canvas.w, canvas.h)` and
                    // `self.bits` matches that DIB size; source and destination do not overlap.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            canvas.px.as_ptr().add(at),
                            self.bits.add(at),
                            rx1 - rx0,
                        );
                    }
                }
                u = peerparty_gfx::raster::union(
                    u,
                    [rx0 as i32, ry0 as i32, rx1 as i32, ry1 as i32],
                );
                any = true;
            }
            if !any {
                return;
            }
            peerparty_gfx::raster::clamp_rect(u, canvas.w, canvas.h)
        };
        let pos = POINT { x, y };
        let size = SIZE {
            cx: canvas.w as i32,
            cy: canvas.h as i32,
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let rect = RECT {
            left: x0 as i32,
            top: y0 as i32,
            right: x1 as i32,
            bottom: y1 as i32,
        };
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: std::ptr::null_mut(),
            pptDst: &pos,
            psize: &size,
            hdcSrc: self.dc,
            pptSrc: &src,
            crKey: 0,
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: if full { std::ptr::null() } else { &rect },
        };
        // SAFETY: `self.hwnd`, `self.dc`, and every pointer in `info` remain valid for the call.
        unsafe {
            UpdateLayeredWindowIndirect(self.hwnd, &info);
            if full {
                SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
        self.pos = (x, y);
        self.shown = true;
    }

    /// Hides the layered overlay window if currently visible.
    pub fn hide(&mut self) {
        if self.shown {
            // SAFETY: `self.hwnd` is a valid layered overlay window owned by `self`.
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            self.shown = false;
        }
    }
}

impl Drop for Layered {
    fn drop(&mut self) {
        // SAFETY: `self` exclusively owns `hwnd`, `dc`, and `bitmap`; delete DC before bitmap.
        unsafe {
            DestroyWindow(self.hwnd);
            // The DC first, so the bitmap is no longer selected into anything.
            DeleteDC(self.dc);
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
        }
    }
}
