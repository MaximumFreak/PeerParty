//! Display geometry and monitor enumeration shared across platforms.

pub use crate::display_types::{MonitorBounds, MonitorInfo};

impl MonitorBounds {
    /// The primary monitor (where a session's window opens).
    #[cfg(windows)]
    pub fn primary() -> MonitorBounds {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };
        // SAFETY: `GetSystemMetrics` takes scalar metric constants and has no preconditions.
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        // SAFETY: `GetDpiForSystem` takes no arguments and has no preconditions.
        let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() };
        MonitorBounds {
            x: 0,
            y: 0,
            width: w.max(1) as u32,
            height: h.max(1) as u32,
            dpi: if dpi == 0 { 96 } else { dpi },
        }
    }

    /// The primary monitor (from `PEERPARTY_SCREEN`, XRandR, X11 root, DRM, or 1280x800).
    #[cfg(unix)]
    pub fn primary() -> MonitorBounds {
        crate::linux_display::enumerate_monitors()
            .into_iter()
            .next()
            .map_or(
                MonitorBounds {
                    x: 0,
                    y: 0,
                    width: 1280,
                    height: 800,
                    dpi: 96,
                },
                |m| m.bounds,
            )
    }

    /// Every monitor, numbered as `--monitor` and the game page number them: the main one
    /// first, then the others left to right (top to bottom where they're level). Windows'
    /// own numbers aren't used: they don't follow where the monitors are, and change when
    /// one is plugged into another port.
    #[cfg(windows)]
    pub fn all() -> Vec<MonitorBounds> {
        use windows_sys::Win32::Foundation::{LPARAM, RECT};
        use windows_sys::Win32::Graphics::Gdi::{
            EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
        };
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> i32 {
            // SAFETY: `EnumDisplayMonitors` passes `&mut found` cast to `LPARAM`, which lives
            // for the entire synchronous enumeration call.
            let out = unsafe { &mut *(out as *mut Vec<(bool, MonitorBounds)>) };
            // SAFETY: `MONITORINFO` is a plain-old-data Win32 struct where all zeros are valid.
            let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            // SAFETY: `m` is a valid monitor handle from `EnumDisplayMonitors` and `cbSize` is set.
            if unsafe { GetMonitorInfoW(m, &mut info) } == 0 {
                return 1;
            }
            let (mut dx, mut dy) = (0u32, 0u32);
            // SAFETY: `m` is a valid monitor handle and `dx`/`dy` are valid out-parameters.
            let dpi_hr = unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
            let dpi = if dpi_hr == 0 && dx != 0 { dx } else { 96 };
            let r = info.rcMonitor;
            let bounds = MonitorBounds {
                x: r.left,
                y: r.top,
                width: (r.right - r.left).max(1) as u32,
                height: (r.bottom - r.top).max(1) as u32,
                dpi,
            };
            let primary = info.dwFlags & 1 != 0;
            out.push((primary, bounds));
            1
        }
        let mut found: Vec<(bool, MonitorBounds)> = Vec::new();
        // SAFETY: `found` outlives the synchronous `EnumDisplayMonitors` callback invocations,
        // and `each` matches the `MONITORENUMPROC` signature.
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(each),
                &mut found as *mut _ as LPARAM,
            )
        };
        if found.is_empty() {
            vec![MonitorBounds::primary()]
        } else {
            in_order(found)
        }
    }

    /// Every monitor, numbered as `--monitor` and the game page number them: the main one
    /// first, then the others left to right (top to bottom where they're level).
    #[cfg(unix)]
    pub fn all() -> Vec<MonitorBounds> {
        let info = MonitorBounds::all_info();
        if info.is_empty() {
            vec![MonitorBounds::primary()]
        } else {
            info.into_iter().map(|m| m.bounds).collect()
        }
    }

    /// Every connected monitor with friendly display name, refresh rate, and primary flag.
    #[cfg(windows)]
    pub fn all_info() -> Vec<MonitorInfo> {
        use windows_sys::Win32::Foundation::{LPARAM, RECT};
        use windows_sys::Win32::Graphics::Gdi::{
            DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW,
            EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR,
            MONITORINFOEXW,
        };
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> i32 {
            // SAFETY: `EnumDisplayMonitors` passes `&mut found` cast to `LPARAM`, which lives
            // for the entire synchronous enumeration call.
            let out = unsafe { &mut *(out as *mut Vec<MonitorInfo>) };
            // SAFETY: `MONITORINFOEXW` is a plain-old-data Win32 struct where all zeros are valid.
            let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            // SAFETY: `m` is a valid monitor handle from `EnumDisplayMonitors` and `cbSize` is set.
            let got_info = unsafe { GetMonitorInfoW(m, &mut info.monitorInfo) };
            if got_info == 0 {
                return 1;
            }
            let (mut dx, mut dy) = (0u32, 0u32);
            // SAFETY: `m` is a valid monitor handle and `dx`/`dy` are valid out-parameters.
            let dpi_hr = unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
            let dpi = if dpi_hr == 0 && dx != 0 { dx } else { 96 };
            let r = info.monitorInfo.rcMonitor;
            let bounds = MonitorBounds {
                x: r.left,
                y: r.top,
                width: (r.right - r.left).max(1) as u32,
                height: (r.bottom - r.top).max(1) as u32,
                dpi,
            };
            let primary = info.monitorInfo.dwFlags & 1 != 0;
            // SAFETY: `DEVMODEW` is a plain-old-data Win32 struct where all zeros are valid.
            let mut dm: DEVMODEW = unsafe { std::mem::zeroed() };
            dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            // SAFETY: `info.szDevice` is NUL-terminated by `GetMonitorInfoW` and `dm.dmSize` is set.
            let got_settings = unsafe {
                EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm)
            };
            let refresh_hz = if got_settings != 0 && dm.dmDisplayFrequency > 1 {
                dm.dmDisplayFrequency
            } else {
                60
            };
            // SAFETY: `DISPLAY_DEVICEW` is a plain-old-data Win32 struct where all zeros are valid.
            let mut dd: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
            dd.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
            // SAFETY: `info.szDevice` is NUL-terminated by `GetMonitorInfoW` and `dd.cb` is set.
            let got_device = unsafe { EnumDisplayDevicesW(info.szDevice.as_ptr(), 0, &mut dd, 0) };
            let mut name = if got_device != 0 {
                let len = dd
                    .DeviceString
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(dd.DeviceString.len());
                String::from_utf16_lossy(dd.DeviceString.get(..len).unwrap_or(&dd.DeviceString))
                    .trim()
                    .to_string()
            } else {
                String::new()
            };
            if name.is_empty() || name.eq_ignore_ascii_case("Generic PnP Monitor") {
                let len = info
                    .szDevice
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.szDevice.len());
                name = String::from_utf16_lossy(info.szDevice.get(..len).unwrap_or(&info.szDevice))
                    .trim_start_matches(r"\\.\")
                    .to_string();
            }
            out.push(MonitorInfo {
                bounds,
                name,
                refresh_hz,
                primary,
            });
            1
        }
        let mut found: Vec<MonitorInfo> = Vec::new();
        // SAFETY: `found` outlives the synchronous `EnumDisplayMonitors` callback invocations,
        // and `each` matches the `MONITORENUMPROC` signature.
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(each),
                &mut found as *mut _ as LPARAM,
            )
        };
        found.sort_by_key(|m| (!m.primary, m.bounds.x, m.bounds.y));
        if found.is_empty() {
            let b = MonitorBounds::primary();
            vec![MonitorInfo {
                bounds: b,
                name: "Display 1".into(),
                refresh_hz: 60,
                primary: true,
            }]
        } else {
            found
        }
    }

    /// Every connected monitor with friendly display name, refresh rate, and primary flag.
    #[cfg(unix)]
    pub fn all_info() -> Vec<MonitorInfo> {
        let found = crate::linux_display::enumerate_monitors();
        if found.is_empty() {
            let b = MonitorBounds::primary();
            vec![MonitorInfo {
                bounds: b,
                name: "Display 1".into(),
                refresh_hz: 60,
                primary: true,
            }]
        } else {
            found
        }
    }

    /// Selects monitor `n` (from 1, as `all` numbers them) from an already-enumerated
    /// `all` slice, else the first/primary one, with why when `n` wasn't there.
    pub fn select_from(all: &[MonitorBounds], n: Option<u32>) -> (MonitorBounds, Option<String>) {
        let primary = all.first().copied().unwrap_or_else(MonitorBounds::primary);
        match n {
            None | Some(1) => (primary, None),
            Some(n) => match n.checked_sub(1).and_then(|i| all.get(i as usize)) {
                Some(b) => (*b, None),
                None => (
                    primary,
                    Some(format!(
                        "monitor {n} was asked for, but this PC has {}: the session opens on the main one",
                        all.len()
                    )),
                ),
            },
        }
    }

    /// Monitor `n` (from 1, as `all` numbers them), else the main one, with why when `n`
    /// wasn't there.
    pub fn numbered(n: Option<u32>) -> (MonitorBounds, Option<String>) {
        let all = MonitorBounds::all();
        Self::select_from(&all, n)
    }
}

/// Monitors (each with whether it's the main one) in `MonitorBounds::all`'s order.
pub fn in_order(mut found: Vec<(bool, MonitorBounds)>) -> Vec<MonitorBounds> {
    found.sort_by_key(|(main, b)| (!*main, b.x, b.y));
    found.into_iter().map(|(_, b)| b).collect()
}
