use super::*;

mod monitors;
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

/// The screen size the user32 screen calls answer (`virtual_size`), unless a graphics
/// driver asks: it gets the real one. A driver told the pane's size finds the game's
/// borderless window covering "the whole monitor" and takes the display for it as
/// fullscreen, drawing straight to the screen (zoomed, over every window including the
/// session's and the Start menu, and unseen by screen captures).
pub fn screen_for_caller() -> Option<(u32, u32)> {
    let size = virtual_size()?;
    (!from_graphics_driver() && crate::config::screen_on("screen_size")).then_some(size)
}

/// The size the display mode lists (DXGI's, Direct3D 9's, user32's) are made of in a
/// pane: as `screen_for_caller`, for `modes`.
pub fn modes_for_caller() -> Option<(u32, u32)> {
    let size = virtual_size()?;
    (!from_graphics_driver() && crate::config::screen_on("modes")).then_some(size)
}

/// What a module calling the screen calls is: Windows' own and PeerParty's are looked
/// past, to the module that called them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Caller {
    Passed,
    Driver,
    Other,
}

type ModeListEntry = ((bool, u32, String), Vec<u32>);

/// Consolidated runtime state for display-driver caller detection and pane mode lists.
///
/// Lock discipline: `callers` and `mode_lists` are independent leaf mutexes; never hold
/// either across Win32 display-enumeration detours.
struct DisplayState {
    /// Modules looked at by `from_graphics_driver`, by base.
    callers: traced::Mutex<Vec<(usize, Caller)>>,
    /// The real numbered modes kept for `pane_mode`, per display (and A or W): the
    /// monitor's modes at its current resolution and colour depth, by their real numbers.
    mode_lists: traced::Mutex<std::collections::VecDeque<ModeListEntry>>,
    /// Monitor handle `mode_lists` was built for; invalidated whenever a copy moves across monitors.
    mode_lists_monitor: std::sync::atomic::AtomicIsize,
    told_modes: AtomicBool,
}

impl DisplayState {
    const fn new() -> Self {
        Self {
            callers: traced::Mutex::new("window.display.callers", Vec::new()),
            mode_lists: traced::Mutex::new(
                "window.display.mode_lists",
                std::collections::VecDeque::new(),
            ),
            mode_lists_monitor: std::sync::atomic::AtomicIsize::new(0),
            told_modes: AtomicBool::new(false),
        }
    }
}

static DISPLAY: DisplayState = DisplayState::new();

/// Whether the call being answered comes from a graphics driver's module (one installed
/// in Windows' driver store, such as the OpenGL driver a game loads through
/// opengl32.dll), past PeerParty's and Windows' own modules on the stack.
#[inline(never)]
pub(super) fn from_graphics_driver() -> bool {
    let _err = LastErrorGuard::new();
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleHandleExW,
    };
    let mut frames = [std::ptr::null_mut(); 12];
    // SAFETY: `frames` is a valid writable stack buffer matching `frames.len()`.
    let n = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            1,
            frames.len() as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    } as usize;
    let owner = |addr: usize| {
        let mut m = std::ptr::null_mut();
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        // SAFETY: `addr` is queried with `FROM_ADDRESS | UNCHANGED_REFCOUNT` into valid local `m`.
        (unsafe { GetModuleHandleExW(flags, addr as *const u16, &mut m) } != 0)
            .then_some(m as usize)
    };
    static OUR_MODULE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let ours = *OUR_MODULE.get_or_init(|| owner(from_graphics_driver as *const () as usize));
    for &f in &frames[..n.min(frames.len())] {
        // Code outside any module (a game's generated code, another program's patch).
        let Some(m) = owner(f as usize) else {
            return false;
        };
        let kind = if Some(m) == ours {
            Caller::Passed
        } else {
            caller_kind(m)
        };
        match kind {
            Caller::Passed => continue,
            Caller::Driver => return true,
            Caller::Other => return false,
        }
    }
    false
}

pub(super) fn classify_caller_path(path: &str, sys32: &str, syswow64: &str) -> Caller {
    if path.contains(r"\driverstore\") {
        Caller::Driver
    } else if path.starts_with(sys32) || path.starts_with(syswow64) {
        Caller::Passed
    } else {
        Caller::Other
    }
}

pub(super) fn caller_kind(m: usize) -> Caller {
    if let Some(&(_, k)) = lock_ordered(
        &DISPLAY.callers,
        LockLevel::Window,
        "window.display.callers",
    )
    .iter()
    .find(|(b, _)| *b == m)
    {
        return k;
    }
    let mut buf = [0u16; 520];
    // SAFETY: `buf` is a writable UTF-16 buffer of length `buf.len()`, and `m` is an `HMODULE`.
    let len = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(
            m as _,
            buf.as_mut_ptr(),
            buf.len() as u32,
        )
    } as usize;
    if len == 0 {
        return Caller::Other;
    }
    let path = String::from_utf16_lossy(&buf[..len.min(buf.len())]).to_ascii_lowercase();
    static SYSTEM_PREFIXES: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
    let (sys32, syswow64) = SYSTEM_PREFIXES.get_or_init(|| {
        let system = std::env::var("SystemRoot")
            .unwrap_or_else(|_| r"C:\Windows".into())
            .to_ascii_lowercase();
        (
            format!(r"{system}\system32\"),
            format!(r"{system}\syswow64\"),
        )
    });
    let kind = classify_caller_path(&path, sys32, syswow64);
    if kind == Caller::Driver {
        let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
        log!(
            "window: {name} (a graphics driver) asks for the screen's size: it's told the real one, not the pane's (told the pane's, it takes the display for the game's window as fullscreen)"
        );
    }
    let mut c = lock_ordered(
        &DISPLAY.callers,
        LockLevel::Window,
        "window.display.callers",
    );
    if c.len() < 256 {
        c.push((m, kind));
    }
    kind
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

/// Offset of `dmPosition` (`POINTL`: `x: i32`, `y: i32`) in `DEVMODEW` (76) and `DEVMODEA` (44).
pub(super) const DEVMODEW_POSITION: usize = 76;
pub(super) const DEVMODEA_POSITION: usize = 44;

pub(super) fn patch_devmode(mode: u32, dm: *mut u8, off_size: usize, off_w: usize, off_h: usize) {
    if dm.is_null()
        || (mode != ENUM_CURRENT_SETTINGS && mode != ENUM_REGISTRY_SETTINGS && mode != 0)
    {
        return;
    }
    // SAFETY: `dm` is non-null and Win32 `DEVMODE*` starts with `dmSize` at `off_size`.
    let dm_size = unsafe { (dm.add(off_size) as *const u16).read_unaligned() } as usize;
    let needed = off_w.max(off_h) + std::mem::size_of::<u32>();
    if dm_size < needed {
        return;
    }
    let Some((w, h)) = screen_for_caller() else {
        return;
    };
    // SAFETY: `dm_size >= needed` ensures `off_w`, `off_h`, and (when checked) `off_pos` are in bounds.
    unsafe {
        (dm.add(off_w) as *mut u32).write_unaligned(w);
        (dm.add(off_h) as *mut u32).write_unaligned(h);
        // Zero `dmPosition` on ENUM_CURRENT_SETTINGS so copies on secondary monitors (e.g.
        // x = 1920) see virtual origin (0, 0) matching GetMonitorInfo's rcMonitor.
        if mode == ENUM_CURRENT_SETTINGS {
            let off_pos = if off_size == DEVMODEW_SIZE {
                DEVMODEW_POSITION
            } else {
                DEVMODEA_POSITION
            };
            if dm_size >= off_pos + 8 {
                (dm.add(off_pos) as *mut i32).write_unaligned(0);
                (dm.add(off_pos + 4) as *mut i32).write_unaligned(0);
            }
        }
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

/// `DEVMODEW` and `DEVMODEA`'s sizes, without driver data.
pub(super) const DEVMODEW_FULL: u16 = 220;
pub(super) const DEVMODEA_FULL: u16 = 156;

#[cfg(test)]
pub(super) fn mode_list_key(wide: bool, flags: u32, dev: &str) -> String {
    format!("{}:{flags:x}:{dev}", if wide { "w" } else { "a" })
}

/// Pure helper: looks up `(list.get(mode), list.len())` for `(wide, flags, dev)` in `lists`
/// without cloning the cached `Vec<u32>`.
pub(super) fn lookup_mode_list(
    lists: &std::collections::VecDeque<ModeListEntry>,
    wide: bool,
    flags: u32,
    dev: &str,
    mode: u32,
) -> Option<(Option<u32>, usize)> {
    lists
        .iter()
        .find(|((w, f, d), _)| *w == wide && *f == flags && d == dev)
        .map(|(_, l)| (l.get(mode as usize).copied(), l.len()))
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
    // SAFETY: `dm` is non-null and Win32 `DEVMODE*` holds `dmSize` at `off_size`.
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
                buf[off_size..off_size + 2].copy_from_slice(&full.to_le_bytes());
            };
            let read = |buf: &[u8; 512], off: usize| {
                u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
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
