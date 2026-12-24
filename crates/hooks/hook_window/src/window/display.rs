use super::*;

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

/// Consolidated runtime state for display-driver caller detection and pane mode lists.
///
/// Lock discipline: `callers` and `mode_lists` are independent leaf mutexes; never hold
/// either across Win32 display-enumeration detours.
struct DisplayState {
    /// Modules looked at by `from_graphics_driver`, by base.
    callers: traced::Mutex<Vec<(usize, Caller)>>,
    /// The real numbered modes kept for `pane_mode`, per display (and A or W): the
    /// monitor's modes at its current resolution and colour depth, by their real numbers.
    mode_lists: traced::Mutex<Vec<(String, Vec<u32>)>>,
    /// Monitor handle `mode_lists` was built for; invalidated whenever a copy moves across monitors.
    mode_lists_monitor: std::sync::atomic::AtomicIsize,
    told_modes: AtomicBool,
}

impl DisplayState {
    const fn new() -> Self {
        Self {
            callers: traced::Mutex::new("window.display.callers", Vec::new()),
            mode_lists: traced::Mutex::new("window.display.mode_lists", Vec::new()),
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
    let ours = owner(from_graphics_driver as *const () as usize);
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
    let system = std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".into())
        .to_ascii_lowercase();
    let kind = if path.contains(r"\driverstore\") {
        Caller::Driver
    } else if path.starts_with(&format!(r"{system}\system32\"))
        || path.starts_with(&format!(r"{system}\syswow64\"))
    {
        Caller::Passed
    } else {
        Caller::Other
    };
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

pub(super) fn mode_list_key(wide: bool, flags: u32, dev: &str) -> String {
    format!("{}:{flags:x}:{dev}", if wide { "w" } else { "a" })
}

/// `EnumDisplaySettings*`'s numbered modes (`mode` 0, 1, ...) in a pane (`modes`): the
/// pane's size at each refresh rate the monitor has at its current resolution, and no
/// other size, as DXGI's and Direct3D 9's lists are. A game that checks its saved
/// resolution against the list (or picks the largest) finds the pane's. `call(i, buf)`
/// is the real call for mode `i`; `key` names the display. None: not answered here.
pub(super) fn pane_mode(
    key: String,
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
    let key = mode_list_key(wide, flags, &key);
    let cached = lock_ordered(
        &DISPLAY.mode_lists,
        LockLevel::Window,
        "window.display.mode_lists",
    )
    .iter()
    .find(|(k, _)| *k == key)
    .map(|(_, l)| l.clone());
    let list = match cached {
        Some(l) => l,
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
            let mut lists = lock_ordered(
                &DISPLAY.mode_lists,
                LockLevel::Window,
                "window.display.mode_lists",
            );
            if !lists.iter().any(|(k, _)| *k == key) {
                if lists.len() >= 64 {
                    lists.remove(0);
                }
                lists.push((key, l.clone()));
            }
            l
        }
    };
    if list.is_empty() {
        return None;
    }
    let Some(&real) = list.get(mode as usize) else {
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
                "window: the game lists the display's modes (EnumDisplaySettings): each reads as its pane's {w}x{h}, at the monitor's {} refresh rate(s)",
                list.len()
            );
        }
    }
    Some(ok)
}

trait DisplayChar: Copy {
    const WIDE: bool;
    const DEVMODE_SIZE: usize;
    const DEVMODE_PELS_WIDTH: usize;
    const DEVMODE_PELS_HEIGHT: usize;
    fn display_key(dev: *const Self) -> String;
}

impl DisplayChar for u16 {
    const WIDE: bool = true;
    const DEVMODE_SIZE: usize = DEVMODEW_SIZE;
    const DEVMODE_PELS_WIDTH: usize = DEVMODEW_PELS_WIDTH;
    const DEVMODE_PELS_HEIGHT: usize = DEVMODEW_PELS_HEIGHT;
    fn display_key(dev: *const Self) -> String {
        if dev.is_null() || !dev.is_aligned() {
            return String::new();
        }
        let Some(end) = crate::sys::win::readable_end(dev as usize) else {
            return String::new();
        };
        let max_len = (end.saturating_sub(dev as usize) / std::mem::size_of::<u16>()).min(64);
        let mut n = 0;
        // SAFETY: `n < max_len` stays inside the readable region reported by `readable_end`.
        while n < max_len && unsafe { *dev.add(n) } != 0 {
            n += 1;
        }
        // SAFETY: `dev[..n]` is non-null, aligned, and within the readable region.
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(dev, n) }).to_ascii_lowercase()
    }
}

impl DisplayChar for u8 {
    const WIDE: bool = false;
    const DEVMODE_SIZE: usize = DEVMODEA_SIZE;
    const DEVMODE_PELS_WIDTH: usize = DEVMODEA_PELS_WIDTH;
    const DEVMODE_PELS_HEIGHT: usize = DEVMODEA_PELS_HEIGHT;
    fn display_key(dev: *const Self) -> String {
        if dev.is_null() {
            return String::new();
        }
        let Some(end) = crate::sys::win::readable_end(dev as usize) else {
            return String::new();
        };
        let max_len = end.saturating_sub(dev as usize).min(64);
        let mut n = 0;
        // SAFETY: `n < max_len` stays inside the readable region reported by `readable_end`.
        while n < max_len && unsafe { *dev.add(n) } != 0 {
            n += 1;
        }
        // SAFETY: `dev[..n]` is non-null and within the readable region.
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(dev, n) }).to_ascii_lowercase()
    }
}

fn enum_display_impl<C: DisplayChar>(
    dev: *const C,
    mode: u32,
    dm: *mut u8,
    flags: u32,
    call: impl Fn(u32, *mut u8) -> i32,
) -> i32 {
    if let Some(r) = pane_mode(C::display_key(dev), C::WIDE, flags, mode, dm, &call) {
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
    pub(super) unsafe extern "system" fn detour_enum_display_w(dev: *const u16, mode: u32, dm: *mut u8) -> i32 {
        let Some(h) = ENUM_DISP_W.get() else { return 0 };
        enum_display_impl(dev, mode, dm, 0, |i, b| {
            // SAFETY: Forwards `dev` and buffer `b` to original `EnumDisplaySettingsW`.
            unsafe { h.call(dev, i, b) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_enum_display_a(dev: *const u8, mode: u32, dm: *mut u8) -> i32 {
        let Some(h) = ENUM_DISP_A.get() else { return 0 };
        enum_display_impl(dev, mode, dm, 0, |i, b| {
            // SAFETY: Forwards `dev` and buffer `b` to original `EnumDisplaySettingsA`.
            unsafe { h.call(dev, i, b) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_enum_display_ex_w(dev: *const u16, mode: u32, dm: *mut u8, flags: u32) -> i32 {
        let Some(h) = ENUM_DISP_EX_W.get() else { return 0 };
        enum_display_impl(dev, mode, dm, flags, |i, b| {
            // SAFETY: Forwards `dev`, buffer `b`, and `flags` to original `EnumDisplaySettingsExW`.
            unsafe { h.call(dev, i, b, flags) }
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_enum_display_ex_a(dev: *const u8, mode: u32, dm: *mut u8, flags: u32) -> i32 {
        let Some(h) = ENUM_DISP_EX_A.get() else { return 0 };
        enum_display_impl(dev, mode, dm, flags, |i, b| {
            // SAFETY: Forwards `dev`, buffer `b`, and `flags` to original `EnumDisplaySettingsExA`.
            unsafe { h.call(dev, i, b, flags) }
        })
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

pub(super) type MonitorEnumProc = unsafe extern "system" fn(isize, isize, *mut RECT, isize) -> i32;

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
    pub(super) unsafe extern "system" fn detour_monitor_from_window(h: isize, flags: u32) -> isize {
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
    pub(super) unsafe extern "system" fn detour_monitor_from_rect(rect: *const RECT, flags: u32) -> isize {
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
    pub(super) unsafe extern "system" fn detour_monitor_from_point(pt: POINT, flags: u32) -> isize {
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
pub(super) fn real_monitor_rects_for_pane(h: isize, pane: PaneRect) -> Option<(RECT, RECT)> {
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
pub(super) fn clipped_pane_monitor_rect(w: u32, h: u32, clip: Option<RECT>) -> Option<RECT> {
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
    pub(super) unsafe extern "system" fn detour_enum_display_monitors(hdc: isize, clip: *const RECT, f: Option<MonitorEnumProc>, data: isize) -> i32 {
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
pub(super) const SPI_GETWORKAREA: u32 = 0x0030;

/// `SPI_SETMOUSETRAILS`: mutates the global desktop mouse-trail setting, which should
/// not leak out of a split-screen pane when an engine toggles it on cursor hide/show.
pub(super) const SPI_SETMOUSETRAILS: u32 = 0x005D;

/// Pure helper: whether `SystemParametersInfoA/W(action, ...)` should be no-oped
/// (returning `TRUE` / `1`) instead of mutating global desktop state.
pub(super) fn should_noop_system_parameters_info(action: u32, in_pane: bool) -> bool {
    in_pane && action == SPI_SETMOUSETRAILS
}

/// Pure helper: returns the spoofed `SPI_GETWORKAREA` `RECT` (`(0, 0, w, h)`, matching
/// `GetMonitorInfo`'s `rcWork`) when `action == SPI_GETWORKAREA`, `pv_param != 0`, and
/// virtual-screen spoofing is active (`screen` is `Some((w, h))`).
pub(super) fn spoofed_work_area_rect(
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
    pub(super) unsafe extern "system" fn detour_system_parameters_info_w(
        action: u32,
        param: u32,
        pv_param: usize,
        win_ini: u32,
    ) -> i32 {
        system_parameters_info_impl(&SYSTEM_PARAMETERS_INFO_W, action, param, pv_param, win_ini)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_system_parameters_info_a(
        action: u32,
        param: u32,
        pv_param: usize,
        win_ini: u32,
    ) -> i32 {
        system_parameters_info_impl(&SYSTEM_PARAMETERS_INFO_A, action, param, pv_param, win_ini)
    }
}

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
                m.payload[0..4].copy_from_slice(&w.to_ne_bytes());
                m.payload[4..8].copy_from_slice(&h.to_ne_bytes());
                m.payload[12..16].copy_from_slice(&0i32.to_ne_bytes());
                m.payload[16..20].copy_from_slice(&0i32.to_ne_bytes());
            }
            DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE => {
                // DISPLAYCONFIG_DESKTOP_IMAGE_INFO:
                //   0..8:   PathSourceSize (POINTL { x, y })
                //   8..24:  DesktopImageRegion (RECTL { left, top, right, bottom })
                //   24..40: DesktopImageClip (RECTL { left, top, right, bottom })
                m.payload[0..4].copy_from_slice(&wi.to_ne_bytes());
                m.payload[4..8].copy_from_slice(&hi.to_ne_bytes());
                for base in [8usize, 24usize] {
                    m.payload[base..base + 4].copy_from_slice(&0i32.to_ne_bytes());
                    m.payload[base + 4..base + 8].copy_from_slice(&0i32.to_ne_bytes());
                    m.payload[base + 8..base + 12].copy_from_slice(&wi.to_ne_bytes());
                    m.payload[base + 12..base + 16].copy_from_slice(&hi.to_ne_bytes());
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
