//! Unified System32-only `dwmapi.dll` loader, DWM window-attribute and thumbnail
//! API table, and shared Win32 DPI / client-rect / window-placement helpers for
//! `crates/app/app/src/ui/shell_win` and `host/src/compositor/win`.
//!
//! All `dwmapi.dll` lookups load strictly from System32 via
//! `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` to preserve the
//! `only_system_dlls` / `dll-search-check.ps1` security invariant.

#![expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "HWND/HMODULE are opaque Win32 handles, not dereferenced pointers"
)]

use std::ffi::CStr;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HMODULE, HWND, POINT, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
    MONITORINFO, MonitorFromPoint, MonitorFromRect,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowPlacement, IsIconic, SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SM_CYSIZEFRAME,
    WINDOWPLACEMENT,
};
use windows_sys::core::BOOL;

/// Null-terminated UTF-16 `"dwmapi.dll"`.
const DWMAPI_DLL: &[u16] = &[
    b'd' as u16,
    b'w' as u16,
    b'm' as u16,
    b'a' as u16,
    b'p' as u16,
    b'i' as u16,
    b'.' as u16,
    b'd' as u16,
    b'l' as u16,
    b'l' as u16,
    0,
];

/// Loads `dwmapi.dll` once, strictly from System32 (`LOAD_LIBRARY_SEARCH_SYSTEM32`).
fn dwmapi_module() -> Option<HMODULE> {
    static MOD: OnceLock<usize> = OnceLock::new();
    let raw = *MOD.get_or_init(|| {
        // SAFETY: `DWMAPI_DLL` is a static NUL-terminated UTF-16 string and System32 flag is valid.
        let h = unsafe {
            LoadLibraryExW(
                DWMAPI_DLL.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        h as usize
    });
    (raw != 0).then_some(raw as HMODULE)
}

fn dwmapi_proc(name: &CStr) -> Option<unsafe extern "system" fn() -> isize> {
    let module = dwmapi_module()?;
    // SAFETY: `module` is a live `dwmapi.dll` handle and `name` is a NUL-terminated ASCII symbol.
    unsafe { GetProcAddress(module, name.as_ptr().cast()) }
}

/// Function pointer signature for `DwmSetWindowAttribute`.
pub type DwmSetAttrFn = unsafe extern "system" fn(HWND, u32, *const i32, u32) -> i32;
/// Function pointer signature for `DwmExtendFrameIntoClientArea`.
pub type DwmExtendFrameFn = unsafe extern "system" fn(HWND, *const DwmMargins) -> i32;
/// Function pointer signature for `DwmFlush`.
pub type DwmFlushFn = unsafe extern "system" fn() -> i32;

/// Win32 `MARGINS` for `DwmExtendFrameIntoClientArea`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DwmMargins {
    /// Width of the left border margin in pixels.
    pub left: i32,
    /// Width of the right border margin in pixels.
    pub right: i32,
    /// Height of the top border margin in pixels.
    pub top: i32,
    /// Height of the bottom border margin in pixels.
    pub bottom: i32,
}

/// DWM thumbnail handle (`HTHUMBNAIL`).
pub type Thumbnail = isize;

/// `DWM_THUMBNAIL_PROPERTIES` (`dwmapi.h` wraps all structs in `#include <pshpack1.h>`).
#[repr(C, packed(1))]
pub struct ThumbnailProperties {
    /// Bitmask of `DWM_TNP_*` flags indicating which fields are active.
    pub flags: u32,
    /// Destination rectangle in the target window's client area.
    pub destination: RECT,
    /// Source rectangle within the source window.
    pub source: RECT,
    /// Thumbnail opacity (`0` = transparent, `255` = opaque).
    pub opacity: u8,
    /// Non-zero to render the thumbnail visibly.
    pub visible: BOOL,
    /// Non-zero to include only the source window's client area.
    pub client_area_only: BOOL,
}

/// `DWM_THUMBNAIL_PROPERTIES` flag enabling the `destination` rectangle.
pub const DWM_TNP_RECTDESTINATION: u32 = 0x1;
/// `DWM_THUMBNAIL_PROPERTIES` flag enabling the `opacity` field.
pub const DWM_TNP_OPACITY: u32 = 0x4;
/// `DWM_THUMBNAIL_PROPERTIES` flag enabling the `visible` field.
pub const DWM_TNP_VISIBLE: u32 = 0x8;
/// `DWM_THUMBNAIL_PROPERTIES` flag enabling the `client_area_only` field.
pub const DWM_TNP_SOURCECLIENTAREAONLY: u32 = 0x10;

impl ThumbnailProperties {
    /// Builds standard opaque client-area thumbnail properties for `destination`.
    pub const fn new(destination: RECT, visible: bool) -> Self {
        Self {
            flags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_OPACITY
                | DWM_TNP_VISIBLE
                | DWM_TNP_SOURCECLIENTAREAONLY,
            destination,
            source: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            opacity: 255,
            visible: if visible { 1 } else { 0 },
            client_area_only: 1,
        }
    }
}

/// Cached `dwmapi.dll` thumbnail API table loaded strictly from System32.
pub struct DwmThumbnails {
    /// Function pointer for `DwmRegisterThumbnail`.
    pub register: unsafe extern "system" fn(HWND, HWND, *mut Thumbnail) -> i32,
    /// Function pointer for `DwmUnregisterThumbnail`.
    pub unregister: unsafe extern "system" fn(Thumbnail) -> i32,
    /// Function pointer for `DwmUpdateThumbnailProperties`.
    pub update: unsafe extern "system" fn(Thumbnail, *const ThumbnailProperties) -> i32,
    /// Optional function pointer for `DwmQueryThumbnailSourceSize`.
    pub query_size: Option<unsafe extern "system" fn(Thumbnail, *mut SIZE) -> i32>,
}

/// Cached `dwmapi.dll` window-attribute, frame-extension, and flush API table.
struct DwmWindowApi {
    set_window_attribute: Option<DwmSetAttrFn>,
    extend_frame: Option<DwmExtendFrameFn>,
    flush: Option<DwmFlushFn>,
}

fn dwm_window_api() -> &'static DwmWindowApi {
    static API: OnceLock<DwmWindowApi> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: `dwmapi.dll` exports match the function pointer signatures in `dwmapi.h`.
        unsafe {
            DwmWindowApi {
                set_window_attribute: dwmapi_proc(c"DwmSetWindowAttribute").map(|p| {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, DwmSetAttrFn>(p)
                }),
                extend_frame: dwmapi_proc(c"DwmExtendFrameIntoClientArea").map(|p| {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, DwmExtendFrameFn>(p)
                }),
                flush: dwmapi_proc(c"DwmFlush").map(|p| {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, DwmFlushFn>(p)
                }),
            }
        }
    })
}

/// Returns the cached `DwmSetWindowAttribute` function pointer from System32 `dwmapi.dll`.
pub fn dwm_set_window_attribute() -> Option<DwmSetAttrFn> {
    dwm_window_api().set_window_attribute
}

/// Returns the cached `dwmapi.dll` thumbnail API table from System32.
pub fn dwm_thumbnails() -> Option<&'static DwmThumbnails> {
    static THUMBS: OnceLock<Option<DwmThumbnails>> = OnceLock::new();
    THUMBS
        .get_or_init(|| {
            let (r, u, p) = (
                dwmapi_proc(c"DwmRegisterThumbnail")?,
                dwmapi_proc(c"DwmUnregisterThumbnail")?,
                dwmapi_proc(c"DwmUpdateThumbnailProperties")?,
            );
            let q = dwmapi_proc(c"DwmQueryThumbnailSourceSize");
            // SAFETY: dwmapi's exports match these signatures (dwmapi.h).
            unsafe {
                Some(DwmThumbnails {
                    register: std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        unsafe extern "system" fn(
                            *mut std::ffi::c_void,
                            *mut std::ffi::c_void,
                            *mut Thumbnail,
                        ) -> i32,
                    >(r),
                    unregister: std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        unsafe extern "system" fn(Thumbnail) -> i32,
                    >(u),
                    update: std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        unsafe extern "system" fn(Thumbnail, *const ThumbnailProperties) -> i32,
                    >(p),
                    query_size: q.map(|f| {
                        std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            unsafe extern "system" fn(Thumbnail, *mut SIZE) -> i32,
                        >(f)
                    }),
                })
            }
        })
        .as_ref()
}

/// Queries the current source dimensions of a registered DWM thumbnail, or `(0, 0)`.
pub fn dwm_thumbnail_source_size(dwm: &DwmThumbnails, thumbnail: Thumbnail) -> (u32, u32) {
    let Some(query) = dwm.query_size else {
        return (0, 0);
    };
    let mut sz = SIZE { cx: 0, cy: 0 };
    // SAFETY: `query` is `DwmQueryThumbnailSourceSize` and `sz` is a valid out-pointer.
    let hr = unsafe { query(thumbnail, &mut sz) };
    if hr >= 0 {
        (sz.cx.max(0) as u32, sz.cy.max(0) as u32)
    } else {
        (0, 0)
    }
}

/// Enables dark title bar chrome (`DWMWA_USE_IMMERSIVE_DARK_MODE`, Win10 2004+/Win11 & Win10 1903).
pub fn set_dark_titlebar(hwnd: HWND) {
    if let Some(f) = dwm_set_window_attribute() {
        let dark = 1i32;
        // SAFETY: `dark` is a 4-byte `BOOL` matching attributes 20 and 19.
        unsafe {
            let _ = f(hwnd, 20, &dark, 4);
            let _ = f(hwnd, 19, &dark, 4);
        }
    }
}

/// Extends the DWM frame by `top` pixels into the client area (`1` keeps native drop shadow
/// on custom-chrome `WS_OVERLAPPEDWINDOW`; `0` in fullscreen `WS_POPUP` preserves DirectFlip/MPO).
pub fn extend_frame_into_client(hwnd: HWND, top: i32) {
    if let Some(f) = dwm_window_api().extend_frame {
        let m = DwmMargins {
            left: 0,
            right: 0,
            top,
            bottom: 0,
        };
        // SAFETY: `m` is an initialized `MARGINS` struct passed by valid pointer.
        unsafe {
            let _ = f(hwnd, &m);
        }
    }
}

/// Sets Windows 11 `DWMWA_WINDOW_CORNER_PREFERENCE` (`1` = `DWMWCP_DONOTROUND`, `0` = `DWMWCP_DEFAULT`).
pub fn set_window_corner_preference(hwnd: HWND, pref: i32) {
    if let Some(f) = dwm_set_window_attribute() {
        // SAFETY: `pref` is a 4-byte enum value matching `DWMWA_WINDOW_CORNER_PREFERENCE` (33).
        unsafe {
            let _ = f(hwnd, 33, &pref, 4);
        }
    }
}

/// Enables or disables DWM window transition animations (`DWMWA_TRANSITIONS_FORCEDISABLED`).
pub fn set_dwm_transitions_disabled(hwnd: HWND, disabled: bool) {
    if let Some(f) = dwm_set_window_attribute() {
        let val = i32::from(disabled);
        // SAFETY: `val` is a 4-byte `BOOL` matching `DWMWA_TRANSITIONS_FORCEDISABLED` (3).
        unsafe {
            let _ = f(hwnd, 3, &val, 4);
        }
    }
}

/// Waits for DWM to complete the current composition pass (`DwmFlush`).
pub fn dwm_flush() {
    if let Some(f) = dwm_window_api().flush {
        // SAFETY: `DwmFlush` takes no arguments and is safe to invoke on the UI thread.
        unsafe {
            let _ = f();
        }
    }
}

/// Returns the window's effective DPI, clamped to at least 96.
pub fn window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: `GetDpiForWindow` accepts any HWND and returns 0 on invalid handles.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    dpi.max(96)
}

/// Converts a Win32 DPI value to a UI scale factor (`>= 1.0`).
pub fn dpi_scale(dpi: u32) -> f32 {
    (dpi.max(96) as f32) / 96.0
}

/// Returns `hwnd`'s client dimensions `(width, height)`, or `None` if `GetClientRect` fails.
pub fn client_size_opt(hwnd: HWND) -> Option<(u32, u32)> {
    // SAFETY: `RECT` is a plain-old-data Win32 struct valid when zero-initialized.
    let mut r: RECT = unsafe { std::mem::zeroed() };
    // SAFETY: `r` is a valid out-pointer for `GetClientRect`.
    let ok = unsafe { GetClientRect(hwnd, &mut r) };
    if ok == 0 {
        return None;
    }
    Some((
        (r.right - r.left).max(0) as u32,
        (r.bottom - r.top).max(0) as u32,
    ))
}

/// Returns `hwnd`'s client dimensions clamped to at least `min_dim`, or `fallback` on failure.
pub fn client_size_or(hwnd: HWND, fallback: (u32, u32), min_dim: u32) -> (u32, u32) {
    match client_size_opt(hwnd) {
        Some((w, h)) => (w.max(min_dim), h.max(min_dim)),
        None => fallback,
    }
}

/// Returns `(x, y, width, height, dpi)` of `hwnd`'s client area in screen coordinates,
/// or `None` when minimized or if `GetClientRect` fails.
pub fn client_screen_bounds(hwnd: HWND) -> Option<(i32, i32, u32, u32, u32)> {
    // SAFETY: `IsIconic` accepts any HWND and returns 0 on invalid handles.
    let iconic = unsafe { IsIconic(hwnd) };
    if iconic != 0 {
        return None;
    }
    let (w, h) = client_size_opt(hwnd)?;
    let mut tl = POINT { x: 0, y: 0 };
    // SAFETY: `tl` is an initialized in/out `POINT` for `ClientToScreen`.
    unsafe { ClientToScreen(hwnd, &mut tl) };
    Some((tl.x, tl.y, w, h, window_dpi(hwnd)))
}

/// Returns the `(fx, fy)` maximized frame border overhang for `hwnd`'s current DPI
/// (`SM_CXSIZEFRAME + SM_CXPADDEDBORDER`, `SM_CYSIZEFRAME + SM_CXPADDEDBORDER`).
pub fn maximized_frame_padding(hwnd: HWND) -> (i32, i32) {
    let dpi = window_dpi(hwnd);
    // SAFETY: `GetSystemMetricsForDpi` takes scalar system-metric indices and DPI.
    let pad = unsafe { GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
    // SAFETY: `GetSystemMetricsForDpi` takes scalar system-metric indices and DPI.
    let fx = unsafe { GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) } + pad;
    // SAFETY: `GetSystemMetricsForDpi` takes scalar system-metric indices and DPI.
    let fy = unsafe { GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) } + pad;
    (fx, fy)
}

/// Queries `GetWindowPlacement` for `hwnd`, initializing `length` automatically.
pub fn window_placement(hwnd: HWND) -> Option<WINDOWPLACEMENT> {
    // SAFETY: `WINDOWPLACEMENT` is plain-old-data and valid when zero-initialized with `length` set.
    let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
    wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    // SAFETY: `wp` is initialized with its struct size for `GetWindowPlacement`.
    let ok = unsafe { GetWindowPlacement(hwnd, &mut wp) };
    (ok != 0).then_some(wp)
}

/// Converts a `WINDOWPLACEMENT::rcNormalPosition` (workspace coordinates, offset by the
/// primary monitor's work-area origin when a top/left taskbar is docked) to screen coordinates.
pub fn workspace_rect_to_screen(rc: RECT) -> RECT {
    // SAFETY: `MonitorFromPoint` takes a value `POINT` and valid fallback flag.
    let hprim = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    if hprim.is_null() {
        return rc;
    }
    // SAFETY: `MONITORINFO` is plain-old-data and valid when zero-initialized with `cbSize` set.
    let mut mi: MONITORINFO = unsafe { std::mem::zeroed() };
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    // SAFETY: `hprim` is a non-null monitor handle and `mi.cbSize` is initialized.
    let ok = unsafe { GetMonitorInfoW(hprim, &mut mi) };
    if ok == 0 {
        return rc;
    }
    RECT {
        left: rc.left.saturating_add(mi.rcWork.left),
        top: rc.top.saturating_add(mi.rcWork.top),
        right: rc.right.saturating_add(mi.rcWork.left),
        bottom: rc.bottom.saturating_add(mi.rcWork.top),
    }
}

/// Keeps a windowed restore-glide target on-screen when the launcher's original
/// monitor was unplugged mid-session, while leaving windows still substantially
/// visible on a surviving monitor untouched (preserving 7 px DWM shadow overhangs).
pub fn clamp_rect_to_monitor_work(dst: RECT, monitor: RECT, work: RECT) -> RECT {
    if work.right <= work.left || work.bottom <= work.top {
        return dst;
    }
    let w = dst.right.saturating_sub(dst.left).max(1);
    let h = dst.bottom.saturating_sub(dst.top).max(1);
    let inter_w = dst
        .right
        .min(monitor.right)
        .saturating_sub(dst.left.max(monitor.left))
        .max(0);
    let inter_h = dst
        .bottom
        .min(monitor.bottom)
        .saturating_sub(dst.top.max(monitor.top))
        .max(0);
    let min_w = (w / 4).clamp(1, 120);
    let min_h = (h / 4).clamp(1, 80);
    if inter_w >= min_w && inter_h >= min_h {
        return dst;
    }
    let work_w = work.right.saturating_sub(work.left).max(1);
    let work_h = work.bottom.saturating_sub(work.top).max(1);
    let cw = w.min(work_w);
    let ch = h.min(work_h);
    let left = dst
        .left
        .clamp(work.left, work.right.saturating_sub(cw).max(work.left));
    let top = dst
        .top
        .clamp(work.top, work.bottom.saturating_sub(ch).max(work.top));
    RECT {
        left,
        top,
        right: left.saturating_add(cw),
        bottom: top.saturating_add(ch),
    }
}

/// Clamps `dst` onto the nearest surviving monitor's work area when off-screen.
pub fn clamp_rect_to_surviving_monitor(dst: RECT) -> RECT {
    // SAFETY: `dst` is a valid `RECT` passed by pointer with `MONITOR_DEFAULTTONEAREST`.
    let hmon = unsafe { MonitorFromRect(&dst, MONITOR_DEFAULTTONEAREST) };
    if hmon.is_null() {
        return dst;
    }
    // SAFETY: `MONITORINFO` is plain-old-data and valid when zero-initialized with `cbSize` set.
    let mut mi: MONITORINFO = unsafe { std::mem::zeroed() };
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    // SAFETY: `hmon` is a non-null monitor handle and `mi.cbSize` is initialized.
    let ok = unsafe { GetMonitorInfoW(hmon, &mut mi) };
    if ok == 0 {
        return dst;
    }
    clamp_rect_to_monitor_work(dst, mi.rcMonitor, mi.rcWork)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dwmapi_loads_system32_exports_and_thumbnail_layout_matches_abi() {
        assert_eq!(std::mem::size_of::<ThumbnailProperties>(), 45);
        assert_eq!(std::mem::offset_of!(ThumbnailProperties, opacity), 36);
        assert_eq!(std::mem::offset_of!(ThumbnailProperties, visible), 37);
        assert_eq!(
            std::mem::offset_of!(ThumbnailProperties, client_area_only),
            41
        );
        assert!(dwm_set_window_attribute().is_some());
        assert!(dwm_thumbnails().is_some());
    }

    #[test]
    fn dpi_scale_clamps_below_96() {
        assert_eq!(dpi_scale(0), 1.0);
        assert_eq!(dpi_scale(96), 1.0);
        assert_eq!(dpi_scale(192), 2.0);
    }
}
