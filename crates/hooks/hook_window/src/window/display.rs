use super::*;

mod caller;
mod monitors;

#[cfg(test)]
pub(super) use caller::{Caller, classify_caller_path, lookup_mode_list, mode_list_key};
pub use caller::{modes_for_caller, screen_for_caller};
#[cfg(test)]
pub(super) use monitors::{
    SPI_GETWORKAREA, SPI_SETMOUSETRAILS, clipped_pane_monitor_rect,
    should_noop_system_parameters_info, spoofed_work_area_rect,
};
pub(super) use monitors::{
    detour_enum_display_a, detour_enum_display_ex_a, detour_enum_display_ex_w,
    detour_enum_display_monitors, detour_enum_display_w, detour_monitor_from_point,
    detour_monitor_from_rect, detour_monitor_from_window, detour_system_parameters_info_a,
    detour_system_parameters_info_w, real_monitor_rects_for_pane,
};
pub use monitors::{monitor_device_name, pane_monitor};

pub(super) fn keep_display_mode(mode: usize) -> Option<i32> {
    let pane = in_pane();
    if !pane && !STATE.focus_spoof.load(Ordering::Relaxed) {
        return None;
    }
    if !crate::config::screen_on("windowed") {
        return None;
    }
    if mode != 0 && !STATE.told_display_mode.swap(true, Ordering::Relaxed) {
        log!(
            "window: the game changes the display mode (fullscreen): left as it is, as this copy {}",
            if pane {
                "is in a pane"
            } else {
                "shares the screen with other copies (it has no pane right now)"
            }
        );
    }
    // DISP_CHANGE_SUCCESSFUL.
    Some(0)
}

pub fn spoof_system_metric(
    index: i32,
    real: i32,
    vp: Option<(u32, u32)>,
    unswap_mouse_buttons: bool,
) -> i32 {
    // Virtual mouse state maps VK_LBUTTON/VK_RBUTTON directly to logical left/right;
    // reporting SM_SWAPBUTTON = 0 stops callers that swap them before GetAsyncKeyState
    // from inverting buttons on left-handed hosts.
    if index == SM_SWAPBUTTON {
        return if unswap_mouse_buttons { 0 } else { real };
    }
    let Some((w, h)) = vp else { return real };
    match index {
        SM_CXSCREEN | SM_CXFULLSCREEN | SM_CXVIRTUALSCREEN => clamp_i32(w),
        SM_CYSCREEN | SM_CYFULLSCREEN | SM_CYVIRTUALSCREEN => clamp_i32(h),
        SM_XVIRTUALSCREEN | SM_YVIRTUALSCREEN => 0,
        _ => real,
    }
}

pub(super) fn patch_monitor_info(mon: isize, mi: *mut MonitorInfo) {
    if mi.is_null() {
        return;
    }
    let Some((w, h)) = screen_for_caller() else {
        return;
    };
    // SAFETY: Caller passed a non-null `LPMONITORINFO` from Win32 `GetMonitorInfo*`.
    let mi = unsafe { &mut *mi };
    if (mi.cb_size as usize) < std::mem::size_of::<MonitorInfo>() {
        return;
    }
    let r = RECT {
        left: 0,
        top: 0,
        right: clamp_i32(w),
        bottom: clamp_i32(h),
    };
    mi.rc_monitor = r;
    mi.rc_work = r;
    // In a pane, EnumDisplayMonitors lists only the pane's monitor: mark it primary so
    // callers expecting MONITORINFOF_PRIMARY among enumerated monitors still find one
    // when the pane sits on a secondary monitor.
    const MONITORINFOF_PRIMARY: u32 = 1;
    if pane_monitor() == Some(mon) {
        mi.dw_flags |= MONITORINFOF_PRIMARY;
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_change_display_ex_w(device: usize, mode: usize, hwnd: isize, flags: u32, param: usize) -> i32 {
        keep_display_mode(mode).unwrap_or_else(|| CHANGE_DISPLAY_EX_W.get().map_or(-1, |h| {
            // SAFETY: Forwards original Win32 arguments to the hooked `ChangeDisplaySettingsExW`.
            unsafe { h.call(device, mode, hwnd, flags, param) }
        }))
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_change_display_ex_a(device: usize, mode: usize, hwnd: isize, flags: u32, param: usize) -> i32 {
        keep_display_mode(mode).unwrap_or_else(|| CHANGE_DISPLAY_EX_A.get().map_or(-1, |h| {
            // SAFETY: Forwards original Win32 arguments to the hooked `ChangeDisplaySettingsExA`.
            unsafe { h.call(device, mode, hwnd, flags, param) }
        }))
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_change_display_w(mode: usize, flags: u32) -> i32 {
        keep_display_mode(mode).unwrap_or_else(|| CHANGE_DISPLAY_W.get().map_or(-1, |h| {
            // SAFETY: Forwards original Win32 arguments to the hooked `ChangeDisplaySettingsW`.
            unsafe { h.call(mode, flags) }
        }))
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_change_display_a(mode: usize, flags: u32) -> i32 {
        keep_display_mode(mode).unwrap_or_else(|| CHANGE_DISPLAY_A.get().map_or(-1, |h| {
            // SAFETY: Forwards original Win32 arguments to the hooked `ChangeDisplaySettingsA`.
            unsafe { h.call(mode, flags) }
        }))
    }
}

fn resolve_system_metric(index: i32, real: i32) -> i32 {
    if !spoofed_metric(index) {
        return real;
    }
    if index == SM_SWAPBUTTON {
        return spoof_system_metric(index, real, None, in_pane() || focus_spoofed());
    }
    spoof_system_metric(index, real, screen_for_caller(), false)
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_system_metrics(index: i32) -> i32 {
        let real = match GET_METRICS.get() {
            // SAFETY: Calls original `GetSystemMetrics` trampoline with the caller's index.
            Some(h) => unsafe { h.call(index) },
            None => 0,
        };
        resolve_system_metric(index, real)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_system_metrics_for_dpi(index: i32, dpi: u32) -> i32 {
        let real = GET_METRICS_DPI.get().map_or(0, |h| {
            // SAFETY: Calls original `GetSystemMetricsForDpi` trampoline with caller arguments.
            unsafe { h.call(index, dpi) }
        });
        resolve_system_metric(index, real)
    }
}

/// Whether `spoof_system_metric` changes metric `index`: the rest skip the session's
/// lock (a game asks for metrics often, most of them not these).
pub(super) fn spoofed_metric(index: i32) -> bool {
    matches!(
        index,
        SM_CXSCREEN
            | SM_CXFULLSCREEN
            | SM_SWAPBUTTON
            | SM_XVIRTUALSCREEN
            | SM_YVIRTUALSCREEN
            | SM_CXVIRTUALSCREEN
            | SM_CYSCREEN
            | SM_CYFULLSCREEN
            | SM_CYVIRTUALSCREEN
    )
}

fn get_monitor_info_impl(
    cell: &DetourSlot<GetMonitorInfoFn>,
    mon: isize,
    mi: *mut MonitorInfo,
) -> i32 {
    let Some(h) = cell.get() else { return 0 };
    // SAFETY: Forwards caller's `HMONITOR` and `LPMONITORINFO` to the original `GetMonitorInfo*`.
    let ok = unsafe { h.call(mon, mi) };
    if ok != 0 {
        let _err = LastErrorGuard::new();
        patch_monitor_info(mon, mi);
    }
    ok
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_monitor_info_w(mon: isize, mi: *mut MonitorInfo) -> i32 {
        get_monitor_info_impl(&MONITOR_INFO_W, mon, mi)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_monitor_info_a(mon: isize, mi: *mut MonitorInfo) -> i32 {
        get_monitor_info_impl(&MONITOR_INFO_A, mon, mi)
    }
}
