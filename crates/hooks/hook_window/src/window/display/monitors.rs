use super::super::*;
use super::caller::{
    DEVMODEA_FULL, DEVMODEW_FULL, DISPLAY, lookup_mode_list, modes_for_caller, patch_devmode,
    screen_for_caller,
};

trait DisplayChar: Copy {
    const WIDE: bool;
    const DEVMODE_SIZE: usize;
    const DEVMODE_PELS_WIDTH: usize;
    const DEVMODE_PELS_HEIGHT: usize;
    fn with_display_key<R>(dev: *const Self, f: impl FnOnce(&str) -> R) -> R;
}

impl DisplayChar for u16 {
    const WIDE: bool = true;
    const DEVMODE_SIZE: usize = DEVMODEW_SIZE;
    const DEVMODE_PELS_WIDTH: usize = DEVMODEW_PELS_WIDTH;
    const DEVMODE_PELS_HEIGHT: usize = DEVMODEW_PELS_HEIGHT;
    fn with_display_key<R>(dev: *const Self, f: impl FnOnce(&str) -> R) -> R {
        if dev.is_null() {
            return f("");
        }
        let Some(end) = crate::sys::win::readable_end(dev as usize) else {
            return f("");
        };
        let max_len = (end.saturating_sub(dev as usize) / std::mem::size_of::<u16>()).min(64);
        let mut buf = [0u16; 64];
        let mut n = 0;
        while n < max_len {
            // SAFETY: `n < max_len` stays inside the readable region reported by `readable_end`,
            // and `read_unaligned` handles arbitrary pointer alignment.
            let c = unsafe { dev.add(n).read_unaligned() };
            if c == 0 {
                break;
            }
            let Some(slot) = buf.get_mut(n) else {
                break;
            };
            *slot = c;
            n += 1;
        }
        // Each UTF-16 unit encodes to at most 3 UTF-8 bytes (<= 192 bytes for n <= 64).
        let mut utf8 = [0u8; 256];
        let mut pos = 0;
        let units = buf.get(..n).unwrap_or(&buf);
        for ch in std::char::decode_utf16(units.iter().copied()) {
            let mut c = ch.unwrap_or(char::REPLACEMENT_CHARACTER);
            if c.is_ascii() {
                c.make_ascii_lowercase();
            }
            if let Some(dst) = utf8.get_mut(pos..) {
                pos += c.encode_utf8(dst).len();
            }
        }
        f(utf8
            .get(..pos)
            .and_then(|s| std::str::from_utf8(s).ok())
            .unwrap_or(""))
    }
}

impl DisplayChar for u8 {
    const WIDE: bool = false;
    const DEVMODE_SIZE: usize = DEVMODEA_SIZE;
    const DEVMODE_PELS_WIDTH: usize = DEVMODEA_PELS_WIDTH;
    const DEVMODE_PELS_HEIGHT: usize = DEVMODEA_PELS_HEIGHT;
    fn with_display_key<R>(dev: *const Self, f: impl FnOnce(&str) -> R) -> R {
        if dev.is_null() {
            return f("");
        }
        let Some(end) = crate::sys::win::readable_end(dev as usize) else {
            return f("");
        };
        let max_len = end.saturating_sub(dev as usize).min(64);
        let mut n = 0;
        // SAFETY: `n < max_len` stays inside the readable region reported by `readable_end`.
        while n < max_len && unsafe { *dev.add(n) } != 0 {
            n += 1;
        }
        // SAFETY: `dev[..n]` is non-null and within the readable region.
        let bytes = unsafe { std::slice::from_raw_parts(dev, n) };
        if let Ok(s) = std::str::from_utf8(bytes) {
            let mut buf = [0u8; 64];
            if let Some(dst) = buf.get_mut(..n) {
                dst.copy_from_slice(s.as_bytes());
                dst.make_ascii_lowercase();
                f(std::str::from_utf8(dst).unwrap_or(""))
            } else {
                f("")
            }
        } else {
            let owned = String::from_utf8_lossy(bytes).to_ascii_lowercase();
            f(&owned)
        }
    }
}

fn enum_display_impl<C: DisplayChar>(
    dev: *const C,
    mode: u32,
    dm: *mut u8,
    flags: u32,
    call: impl Fn(u32, *mut u8) -> i32,
) -> i32 {
    if let Some(r) = C::with_display_key(dev, |key| pane_mode(key, C::WIDE, flags, mode, dm, &call))
    {
        return r;
    }
    let ok = call(mode, dm);
    if ok != 0 {
        patch_devmode(
            mode,
            dm,
            C::DEVMODE_SIZE,
            C::DEVMODE_PELS_WIDTH,
            C::DEVMODE_PELS_HEIGHT,
        );
    }
    ok
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_enum_display_w(dev: *const u16, mode: u32, dm: *mut u8) -> i32 {
        let Some(h) = ENUM_DISP_W.get() else { return 0 };
        enum_display_impl(dev, mode, dm, 0, |i, b| {
            // SAFETY: Forwards `dev` and buffer `b` to original `EnumDisplaySettingsW`.
            unsafe { h.call(dev, i, b) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_enum_display_a(dev: *const u8, mode: u32, dm: *mut u8) -> i32 {
        let Some(h) = ENUM_DISP_A.get() else { return 0 };
        enum_display_impl(dev, mode, dm, 0, |i, b| {
            // SAFETY: Forwards `dev` and buffer `b` to original `EnumDisplaySettingsA`.
            unsafe { h.call(dev, i, b) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_enum_display_ex_w(dev: *const u16, mode: u32, dm: *mut u8, flags: u32) -> i32 {
        let Some(h) = ENUM_DISP_EX_W.get() else { return 0 };
        enum_display_impl(dev, mode, dm, flags, |i, b| {
            // SAFETY: Forwards `dev`, buffer `b`, and `flags` to original `EnumDisplaySettingsExW`.
            unsafe { h.call(dev, i, b, flags) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_enum_display_ex_a(dev: *const u8, mode: u32, dm: *mut u8, flags: u32) -> i32 {
        let Some(h) = ENUM_DISP_EX_A.get() else { return 0 };
        enum_display_impl(dev, mode, dm, flags, |i, b| {
            // SAFETY: Forwards `dev`, buffer `b`, and `flags` to original `EnumDisplaySettingsExA`.
            unsafe { h.call(dev, i, b, flags) }
        })
    }
}

pub(in crate::window) type MonitorEnumProc =
    unsafe extern "system" fn(isize, isize, *mut RECT, isize) -> i32;

/// The monitor holding the current split-screen pane (the single monitor
/// `detour_enum_display_monitors` exposes to the game), or `None` outside a pane.
pub fn pane_monitor() -> Option<isize> {
    let pane = current_pane()?;
    let at = windows_sys::Win32::Foundation::POINT {
        x: pane.x.saturating_add(clamp_i32(pane.width / 2)),
        y: pane.y.saturating_add(clamp_i32(pane.height / 2)),
    };
    // MONITOR_DEFAULTTOPRIMARY; call through the original trampoline so hooking
    // MonitorFromPoint cannot recurse back into pane_monitor().
    let mon = match MONITOR_FROM_POINT.get() {
        // SAFETY: Calls original `MonitorFromPoint` trampoline with pane midpoint.
        Some(h) => unsafe { h.call(at, 1) },
        // SAFETY: `MonitorFromPoint` takes a `POINT` and flag value by copy.
        None => unsafe { windows_sys::Win32::Graphics::Gdi::MonitorFromPoint(at, 1) as isize },
    };
    (mon != 0).then_some(mon)
}

/// Returns the pane's `HMONITOR` when display spoofing is active for this caller
/// (matching the graphics-driver bypass and pane check used by `EnumDisplayMonitors`
/// and `GetMonitorInfoW`).
fn spoofed_pane_monitor() -> Option<isize> {
    screen_for_caller()?;
    pane_monitor()
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_monitor_from_window(h: isize, flags: u32) -> isize {
        if (h != 0 || flags != 0)
            && let Some(mon) = spoofed_pane_monitor()
        {
            return mon;
        }
        MONITOR_FROM_WINDOW
            .get()
            .map_or(0, |hook| {
                // SAFETY: Forwards caller arguments to original `MonitorFromWindow`.
                unsafe { hook.call(h, flags) }
            })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_monitor_from_rect(rect: *const RECT, flags: u32) -> isize {
        if !rect.is_null()
            && let Some(mon) = spoofed_pane_monitor()
        {
            return mon;
        }
        MONITOR_FROM_RECT
            .get()
            .map_or(0, |hook| {
                // SAFETY: Forwards caller arguments to original `MonitorFromRect`.
                unsafe { hook.call(rect, flags) }
            })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_monitor_from_point(pt: POINT, flags: u32) -> isize {
        if let Some(mon) = spoofed_pane_monitor() {
            return mon;
        }
        MONITOR_FROM_POINT
            .get()
            .map_or(0, |hook| {
                // SAFETY: Forwards caller arguments to original `MonitorFromPoint`.
                unsafe { hook.call(pt, flags) }
            })
    }
}

/// The Win32 display device name (such as `\\.\DISPLAY1`) of `mon`, read past
/// PeerParty's `GetMonitorInfoA` detour.
pub fn monitor_device_name(mon: isize) -> Option<[u8; 32]> {
    if mon == 0 {
        return None;
    }
    let mut info = MonitorInfoExA {
        base: MonitorInfo {
            cb_size: std::mem::size_of::<MonitorInfoExA>() as u32,
            rc_monitor: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            rc_work: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            dw_flags: 0,
        },
        sz_device: [0u8; 32],
    };
    let ok = match MONITOR_INFO_A.get() {
        // SAFETY: `info` has `cb_size == size_of::<MonitorInfoExA>()`, valid for `GetMonitorInfoA`.
        Some(h) => unsafe { h.call(mon, &mut info.base) },
        // SAFETY: `info` has `cb_size == size_of::<MonitorInfoExA>()`, valid for `GetMonitorInfoA`.
        None => unsafe {
            windows_sys::Win32::Graphics::Gdi::GetMonitorInfoA(
                mon as _,
                (&mut info.base as *mut MonitorInfo).cast(),
            )
        },
    };
    (ok != 0 && info.sz_device[0] != 0).then_some(info.sz_device)
}

/// Returns the real (unhooked) `(rcMonitor, rcWork)` for the monitor containing
/// `pane` (falling back to `h`'s monitor), bypassing PeerParty's `MonitorFrom*`
/// and `GetMonitorInfoW` detours.
pub(in crate::window) fn real_monitor_rects_for_pane(
    h: isize,
    pane: PaneRect,
) -> Option<(RECT, RECT)> {
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    let rect = RECT {
        left: pane.x,
        top: pane.y,
        right: pane.x.saturating_add(clamp_i32(pane.width)),
        bottom: pane.y.saturating_add(clamp_i32(pane.height)),
    };
    let mut mon = match MONITOR_FROM_RECT.get() {
        // SAFETY: `rect` is a valid initialized `RECT` passed to original `MonitorFromRect`.
        Some(hook) => unsafe { hook.call(&rect, MONITOR_DEFAULTTONEAREST) },
        // SAFETY: `rect` is a valid initialized `RECT` passed to `MonitorFromRect`.
        None => unsafe {
            windows_sys::Win32::Graphics::Gdi::MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST)
                as isize
        },
    };
    if mon == 0 && h != 0 {
        mon = match MONITOR_FROM_WINDOW.get() {
            // SAFETY: Calls original `MonitorFromWindow` trampoline with non-zero HWND `h`.
            Some(hook) => unsafe { hook.call(h, MONITOR_DEFAULTTONEAREST) },
            // SAFETY: `MonitorFromWindow` accepts any `HWND` value safely.
            None => unsafe {
                windows_sys::Win32::Graphics::Gdi::MonitorFromWindow(
                    h as HWND,
                    MONITOR_DEFAULTTONEAREST,
                ) as isize
            },
        };
    }
    if mon == 0 {
        return None;
    }
    let mut info = MonitorInfo {
        cb_size: std::mem::size_of::<MonitorInfo>() as u32,
        rc_monitor: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        rc_work: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        dw_flags: 0,
    };
    let ok = match MONITOR_INFO_W.get() {
        // SAFETY: `info` has `cb_size == size_of::<MonitorInfo>()`, valid for `GetMonitorInfoW`.
        Some(hook) => unsafe { hook.call(mon, &mut info) },
        // SAFETY: `info` has `cb_size == size_of::<MonitorInfo>()`, valid for `GetMonitorInfoW`.
        None => unsafe {
            windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(
                mon as _,
                (&mut info as *mut MonitorInfo).cast(),
            )
        },
    };
    (ok != 0).then_some((info.rc_monitor, info.rc_work))
}

/// Pure helper: computes the virtual-pane rect passed to `EnumDisplayMonitors`'s callback
/// when `hdc == 0`—the full `(0, 0, w, h)` pane rect when `clip` is `None`, or its
/// non-empty intersection with `clip` when `Some`. Returns `None` if `clip` is empty,
/// inverted, or disjoint from the virtual pane.
pub(in crate::window) fn clipped_pane_monitor_rect(
    w: u32,
    h: u32,
    clip: Option<RECT>,
) -> Option<RECT> {
    let pane = RECT {
        left: 0,
        top: 0,
        right: clamp_i32(w),
        bottom: clamp_i32(h),
    };
    let inter = match clip {
        None => pane,
        Some(c) => {
            if c.left >= c.right || c.top >= c.bottom {
                return None;
            }
            RECT {
                left: pane.left.max(c.left),
                top: pane.top.max(c.top),
                right: pane.right.min(c.right),
                bottom: pane.bottom.min(c.bottom),
            }
        }
    };
    (inter.left < inter.right && inter.top < inter.bottom).then_some(inter)
}

crate::sys::ffi::ffi_fn! {
    /// `EnumDisplayMonitors` of the whole desktop in a pane: one monitor, the one the pane
    /// is on, the pane's size (as `GetMonitorInfo` says it), intersected with any `clip`
    /// rect when `hdc == 0`. A game that lists monitors to pick the biggest, or probes
    /// `EnumDisplayMonitors(NULL, &rect, ...)` using zeroed `DEVMODE.dmPosition` on a
    /// secondary monitor, finds only its pane.
    pub(in crate::window) unsafe extern "system" fn detour_enum_display_monitors(hdc: isize, clip: *const RECT, f: Option<MonitorEnumProc>, data: isize) -> i32 {
        let Some(hook) = ENUM_MONITORS.get() else { return 0 };
        let (Some(mon), Some((w, h)), Some(f)) = (pane_monitor(), screen_for_caller(), f) else {
            // SAFETY: Forwards caller arguments to the original `EnumDisplayMonitors`.
            return unsafe { hook.call(hdc, clip, f, data) };
        };
        if hdc != 0 {
            // SAFETY: Forwards caller arguments to the original `EnumDisplayMonitors`.
            return unsafe { hook.call(hdc, clip, Some(f), data) };
        }
        // SAFETY: `clip` is checked non-null and points to a caller-supplied `RECT`.
        let clip_rect = (!clip.is_null()).then(|| unsafe { *clip });
        if let Some(mut r) = clipped_pane_monitor_rect(w, h, clip_rect) {
            // SAFETY: Invokes the caller-supplied `MONITORENUMPROC` with valid local `&mut r`.
            unsafe { f(mon, 0, &mut r, data) };
        }
        1
    }
}

/// `SPI_GETWORKAREA`: retrieves the primary display's work area (`RECT`), spoofed to the
/// virtual pane rect `(0, 0, w, h)` to match `GetMonitorInfo`'s `rcWork`.
pub(in crate::window) const SPI_GETWORKAREA: u32 = 0x0030;

/// `SPI_SETMOUSETRAILS`: mutates the global desktop mouse-trail setting, which should
/// not leak out of a split-screen pane when an engine toggles it on cursor hide/show.
pub(in crate::window) const SPI_SETMOUSETRAILS: u32 = 0x005D;

/// Pure helper: whether `SystemParametersInfoA/W(action, ...)` should be no-oped
/// (returning `TRUE` / `1`) instead of mutating global desktop state.
pub(in crate::window) fn should_noop_system_parameters_info(action: u32, in_pane: bool) -> bool {
    in_pane && action == SPI_SETMOUSETRAILS
}

/// Pure helper: returns the spoofed `SPI_GETWORKAREA` `RECT` (`(0, 0, w, h)`, matching
/// `GetMonitorInfo`'s `rcWork`) when `action == SPI_GETWORKAREA`, `pv_param != 0`, and
/// virtual-screen spoofing is active (`screen` is `Some((w, h))`).
pub(in crate::window) fn spoofed_work_area_rect(
    action: u32,
    pv_param: usize,
    screen: Option<(u32, u32)>,
) -> Option<RECT> {
    if action != SPI_GETWORKAREA || pv_param == 0 {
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

fn system_parameters_info_impl(
    cell: &DetourSlot<SystemParametersInfoFn>,
    action: u32,
    param: u32,
    pv_param: usize,
    win_ini: u32,
) -> i32 {
    if should_noop_system_parameters_info(action, in_pane()) {
        return 1;
    }
    if action == SPI_GETWORKAREA
        && pv_param != 0
        && in_pane()
        && let Some(r) = spoofed_work_area_rect(action, pv_param, screen_for_caller())
    {
        // SAFETY: Win32 `SPI_GETWORKAREA` expects a non-null `PRECT` in `pvParam`.
        unsafe { (pv_param as *mut RECT).write_unaligned(r) };
        return 1;
    }
    cell.get().map_or(0, |h| {
        // SAFETY: Forwards caller arguments to original `SystemParametersInfo*`.
        unsafe { h.call(action, param, pv_param, win_ini) }
    })
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_system_parameters_info_w(
        action: u32,
        param: u32,
        pv_param: usize,
        win_ini: u32,
    ) -> i32 {
        system_parameters_info_impl(&SYSTEM_PARAMETERS_INFO_W, action, param, pv_param, win_ini)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(in crate::window) unsafe extern "system" fn detour_system_parameters_info_a(
        action: u32,
        param: u32,
        pv_param: usize,
        win_ini: u32,
    ) -> i32 {
        system_parameters_info_impl(&SYSTEM_PARAMETERS_INFO_A, action, param, pv_param, win_ini)
    }
}

/// `EnumDisplaySettings*`'s numbered modes (`mode` 0, 1, ...) in a pane (`modes`): the
/// pane's size at each refresh rate the monitor has at its current resolution, and no
/// other size, as DXGI's and Direct3D 9's lists are. A game that checks its saved
/// resolution against the list (or picks the largest) finds the pane's. `call(i, buf)`
/// is the real call for mode `i`; `dev` names the display. None: not answered here.
pub(super) fn pane_mode(
    dev: &str,
    wide: bool,
    flags: u32,
    mode: u32,
    dm: *mut u8,
    call: impl Fn(u32, *mut u8) -> i32,
) -> Option<i32> {
    if dm.is_null() || mode == ENUM_CURRENT_SETTINGS || mode == ENUM_REGISTRY_SETTINGS {
        return None;
    }
    let cur_mon = pane_monitor().unwrap_or(0);
    if DISPLAY.mode_lists_monitor.swap(cur_mon, Ordering::AcqRel) != cur_mon {
        lock_ordered(
            &DISPLAY.mode_lists,
            LockLevel::Window,
            "window.display.mode_lists",
        )
        .clear();
    }
    let (w, h) = modes_for_caller()?;
    let (off_size, off_w, off_h, full) = if wide {
        (
            DEVMODEW_SIZE,
            DEVMODEW_PELS_WIDTH,
            DEVMODEW_PELS_HEIGHT,
            DEVMODEW_FULL,
        )
    } else {
        (
            DEVMODEA_SIZE,
            DEVMODEA_PELS_WIDTH,
            DEVMODEA_PELS_HEIGHT,
            DEVMODEA_FULL,
        )
    };
    if !crate::sys::read::readable(dm as usize, off_size + 2) {
        return None;
    }
    // SAFETY: `crate::sys::read::readable` verified `dm[off_size..off_size + 2]` is readable.
    let dm_size = unsafe { (dm.add(off_size) as *const u16).read_unaligned() } as usize;
    if dm_size < off_h + 4 {
        return None;
    }
    let cached = lookup_mode_list(
        &lock_ordered(
            &DISPLAY.mode_lists,
            LockLevel::Window,
            "window.display.mode_lists",
        ),
        wide,
        flags,
        dev,
        mode,
    );
    let (real_opt, list_len) = match cached {
        Some(hit) => hit,
        None => {
            let mut buf = [0u8; 512];
            let fresh = |buf: &mut [u8; 512]| {
                buf.fill(0);
                if let Some(dst) = buf.get_mut(off_size..off_size + 2) {
                    dst.copy_from_slice(&full.to_le_bytes());
                }
            };
            let read = |buf: &[u8; 512], off: usize| {
                buf.get(off..off + 4)
                    .and_then(|s| s.try_into().ok())
                    .map_or(0, u32::from_le_bytes)
            };
            fresh(&mut buf);
            if call(ENUM_CURRENT_SETTINGS, buf.as_mut_ptr()) == 0 {
                return None;
            }
            // dmBitsPerPel is just before dmPelsWidth.
            let cur = (read(&buf, off_w), read(&buf, off_h), read(&buf, off_w - 4));
            let mut l = Vec::new();
            for i in 0..4096u32 {
                fresh(&mut buf);
                if call(i, buf.as_mut_ptr()) == 0 {
                    break;
                }
                if (read(&buf, off_w), read(&buf, off_h), read(&buf, off_w - 4)) == cur {
                    l.push(i);
                }
            }
            let entry = (l.get(mode as usize).copied(), l.len());
            let mut lists = lock_ordered(
                &DISPLAY.mode_lists,
                LockLevel::Window,
                "window.display.mode_lists",
            );
            if !lists
                .iter()
                .any(|((kw, kf, kd), _)| *kw == wide && *kf == flags && kd == dev)
            {
                if lists.len() >= 64 {
                    lists.pop_front();
                }
                lists.push_back(((wide, flags, dev.to_owned()), l));
            }
            entry
        }
    };
    if list_len == 0 {
        return None;
    }
    let Some(real) = real_opt else {
        return Some(0);
    };
    let ok = call(real, dm);
    if ok != 0 {
        // SAFETY: `dm_size >= off_h + 4` was validated above and `off_w < off_h`.
        unsafe {
            (dm.add(off_w) as *mut u32).write_unaligned(w);
            (dm.add(off_h) as *mut u32).write_unaligned(h);
        }
        if !DISPLAY.told_modes.swap(true, Ordering::Relaxed) {
            log!(
                "window: the game lists the display's modes (EnumDisplaySettings): each reads as its pane's {w}x{h}, at the monitor's {list_len} refresh rate(s)"
            );
        }
    }
    Some(ok)
}
