//! Virtual-pane spoofing for `QueryDisplayConfig` and desktop-window rect queries
//! (`GetWindowRect` / `GetClientRect` on `GetDesktopWindow()`).

use windows_sys::Win32::Foundation::RECT;

use super::{
    GET_CLIENT_RECT, GET_WINDOW_RECT, GetRectFn, QUERY_DISPLAY_CONFIG, clamp_i32, in_pane,
    screen_for_caller,
};
use crate::sys::detour::DetourSlot;
use crate::sys::win::LastErrorGuard;

/// `DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE`.
pub(super) const DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE: u32 = 1;
/// `DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE`.
pub(super) const DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE: u32 = 3;

/// Win32 `DISPLAYCONFIG_MODE_INFO` (64 bytes on both 32-bit and 64-bit Windows).
///
/// Header (16 bytes): `infoType` (u32), `id` (u32), `adapterId` (LUID, 8 bytes).
/// Payload (48 bytes, 8-byte aligned): union of `DISPLAYCONFIG_TARGET_MODE` (48 B),
/// `DISPLAYCONFIG_SOURCE_MODE` (20 B: `width`, `height`, `pixelFormat`, `position.x`,
/// `position.y`), and `DISPLAYCONFIG_DESKTOP_IMAGE_INFO` (40 B: `PathSourceSize`,
/// `DesktopImageRegion`, `DesktopImageClip`).
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub(super) struct DisplayConfigModeInfo {
    pub(super) info_type: u32,
    pub(super) id: u32,
    pub(super) adapter_id_low: u32,
    pub(super) adapter_id_high: i32,
    pub(super) payload: [u8; 48],
}

const _: () = assert!(std::mem::size_of::<DisplayConfigModeInfo>() == 64);

/// Pure helper: patches `DISPLAYCONFIG_MODE_INFO` entries returned by `QueryDisplayConfig`
/// so source mode dimensions/positions and desktop image rects match the virtual split-screen
/// pane `(0, 0, w, h)` reported by `GetMonitorInfo`, `EnumDisplaySettings`, and
/// `IDXGIOutput::GetDesc`. Target mode entries (physical panel timings) are left untouched.
pub(super) fn patch_display_config_modes(modes: &mut [DisplayConfigModeInfo], w: u32, h: u32) {
    let wi = clamp_i32(w);
    let hi = clamp_i32(h);
    for m in modes {
        match m.info_type {
            DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE => {
                // DISPLAYCONFIG_SOURCE_MODE:
                //   0..4:   width (u32)
                //   4..8:   height (u32)
                //   8..12:  pixelFormat (u32, preserved)
                //   12..16: position.x (i32)
                //   16..20: position.y (i32)
                if let Some(s) = m.payload.get_mut(0..4) {
                    s.copy_from_slice(&w.to_ne_bytes());
                }
                if let Some(s) = m.payload.get_mut(4..8) {
                    s.copy_from_slice(&h.to_ne_bytes());
                }
                if let Some(s) = m.payload.get_mut(12..16) {
                    s.copy_from_slice(&0i32.to_ne_bytes());
                }
                if let Some(s) = m.payload.get_mut(16..20) {
                    s.copy_from_slice(&0i32.to_ne_bytes());
                }
            }
            DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE => {
                // DISPLAYCONFIG_DESKTOP_IMAGE_INFO:
                //   0..8:   PathSourceSize (POINTL { x, y })
                //   8..24:  DesktopImageRegion (RECTL { left, top, right, bottom })
                //   24..40: DesktopImageClip (RECTL { left, top, right, bottom })
                if let Some(s) = m.payload.get_mut(0..4) {
                    s.copy_from_slice(&wi.to_ne_bytes());
                }
                if let Some(s) = m.payload.get_mut(4..8) {
                    s.copy_from_slice(&hi.to_ne_bytes());
                }
                for base in [8usize, 24usize] {
                    if let Some(r) = m.payload.get_mut(base..base + 16)
                        && let [l, t, ri, b] = r.as_chunks_mut::<4>().0
                    {
                        l.copy_from_slice(&0i32.to_ne_bytes());
                        t.copy_from_slice(&0i32.to_ne_bytes());
                        ri.copy_from_slice(&wi.to_ne_bytes());
                        b.copy_from_slice(&hi.to_ne_bytes());
                    }
                }
            }
            _ => {}
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// Spoofs `QueryDisplayConfig` source modes and desktop image rects to the virtual pane
    /// `(0, 0, w, h)` so engines that reconcile `QueryDisplayConfig` against `GetMonitorInfo`
    /// or `IDXGIOutput::GetDesc` see a consistent desktop topology.
    pub(super) unsafe extern "system" fn detour_query_display_config(
        flags: u32,
        num_path_array_elements: *mut u32,
        path_array: *mut u8,
        num_mode_info_array_elements: *mut u32,
        mode_info_array: *mut DisplayConfigModeInfo,
        current_topology_id: *mut u32,
    ) -> i32 {
        const ERROR_GEN_FAILURE: i32 = 31;
        let Some(hook) = QUERY_DISPLAY_CONFIG.get() else {
            return ERROR_GEN_FAILURE;
        };
        // SAFETY: Forwards caller arguments verbatim to the original `QueryDisplayConfig`.
        let status = unsafe {
            hook.call(
                flags,
                num_path_array_elements,
                path_array,
                num_mode_info_array_elements,
                mode_info_array,
                current_topology_id,
            )
        };
        if status == 0
            && !num_mode_info_array_elements.is_null()
            && !mode_info_array.is_null()
            && in_pane()
        {
            let _err = LastErrorGuard::new();
            if let Some((w, h)) = screen_for_caller() {
                // SAFETY: `status == 0` (`ERROR_SUCCESS`) guarantees Windows initialized
                // `*num_mode_info_array_elements` entries in `mode_info_array`.
                let count = unsafe { *num_mode_info_array_elements } as usize;
                if count > 0 {
                    // SAFETY: `mode_info_array` is non-null and valid for `count` elements.
                    let modes = unsafe { std::slice::from_raw_parts_mut(mode_info_array, count) };
                    patch_display_config_modes(modes, w, h);
                }
            }
        }
        status
    }
}

/// Pure helper: returns the spoofed virtual-pane rect `(0, 0, w, h)` when `hwnd` is the
/// desktop window (`GetDesktopWindow()`) and virtual-screen spoofing is active. Engines
/// that match `GetWindowRect(GetDesktopWindow())` against `IDXGIOutput::GetDesc()`'s
/// `DesktopCoordinates` otherwise see the physical desktop rect while DXGI reports the
/// split-screen pane rect, causing display-matching loops to spin indefinitely.
pub(super) fn spoof_desktop_rect(
    hwnd: isize,
    desktop: isize,
    screen: Option<(u32, u32)>,
) -> Option<RECT> {
    if hwnd == 0 || desktop == 0 || hwnd != desktop {
        return None;
    }
    let (w, h) = screen?;
    Some(RECT {
        left: 0,
        top: 0,
        right: clamp_i32(w),
        bottom: clamp_i32(h),
    })
}

fn desktop_window_rect_impl(cell: &DetourSlot<GetRectFn>, hwnd: isize, rect: *mut RECT) -> i32 {
    let Some(hook) = cell.get() else { return 0 };
    // SAFETY: Forwards caller arguments to the original `GetWindowRect`/`GetClientRect`.
    let ok = unsafe { hook.call(hwnd, rect) };
    if ok != 0 && hwnd != 0 && !rect.is_null() && in_pane() {
        let _err = LastErrorGuard::new();
        // SAFETY: `GetDesktopWindow` takes no arguments and returns the desktop HWND.
        let desktop =
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetDesktopWindow() } as isize;
        if hwnd == desktop
            && let Some(r) = spoof_desktop_rect(hwnd, desktop, screen_for_caller())
        {
            // SAFETY: `rect` is non-null and initialized by a successful `Get*Rect` call.
            unsafe { *rect = r };
        }
    }
    ok
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_window_rect(hwnd: isize, rect: *mut RECT) -> i32 {
        desktop_window_rect_impl(&GET_WINDOW_RECT, hwnd, rect)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_client_rect(hwnd: isize, rect: *mut RECT) -> i32 {
        desktop_window_rect_impl(&GET_CLIENT_RECT, hwnd, rect)
    }
}
