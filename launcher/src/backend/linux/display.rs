//! Linux / SteamOS multi-monitor discovery:
//!
//! 1. **XRandR (`libXrandr.so.2`)**: enumerates all active CRTC outputs on X11 and XWayland
//!    with their exact virtual-desktop coordinates `(x, y, width, height)`, refresh rate,
//!    primary flag, and connector name (`HDMI-A-1`, `DP-1`, `eDP-1`, ...).
//! 2. **DRM sysfs (`/sys/class/drm/*/status` + `enabled` + `modes`)**: fallback when XRandR
//!    isn't available, enumerating every connected & enabled panel (e.g. a docked Steam Deck
//!    with both its internal `eDP-1` screen and an external TV) and skipping disabled outputs.
//! 3. **Gamescope awareness**: under SteamOS Gaming Mode (`GAMESCOPE_WAYLAND_DISPLAY`),
//!    queries the active XWayland screen size rather than assuming 1280x800, and exposes
//!    `has_hidden_drm_outputs()` so the UI can note when a docked TV + Deck screen are both
//!    physically connected while Gamescope presents a single virtual output.

use std::path::Path;

use crate::host::{MonitorBounds, MonitorInfo};

/// Parses a `WxH` or `WxH@Hz` mode token (e.g. `"1920x1080"`, `"2560x1440@120"`),
/// returning `(width, height, refresh_hz)`.
pub fn parse_mode_line(line: &str) -> Option<(u32, u32, u32)> {
    let line = line.trim();
    let (dims, hz_str) = match line.split_once('@') {
        Some((d, h)) => (d, Some(h)),
        None => (line, None),
    };
    let (w, h) = dims.split_once('x').or_else(|| dims.split_once('X'))?;
    let w: u32 = w.trim().parse().ok().filter(|&n| n >= 320)?;
    let h: u32 = h.trim().parse().ok().filter(|&n| n >= 200)?;
    let hz: u32 = hz_str.and_then(|s| s.trim().trim_end_matches(|c: char| !c.is_ascii_digit()).parse().ok()).filter(|&n| n >= 24 && n <= 500).unwrap_or(60);
    Some((w, h, hz))
}

/// Cleans a DRM sysfs connector directory name (`card0-HDMI-A-1` -> `HDMI-A-1`).
pub fn clean_drm_connector(dir_name: &str) -> String {
    if let Some((_, rest)) = dir_name.split_once('-')
        && dir_name.starts_with("card")
    {
        return rest.to_string();
    }
    dir_name.to_string()
}

/// Computes a display's refresh rate in Hz from an XRandR `XRRModeInfo` dotClock and
/// total raster size `(hTotal, vTotal)`.
pub fn xrr_mode_hz(dot_clock: u64, h_total: u32, v_total: u32) -> u32 {
    let denom = u64::from(h_total).saturating_mul(u64::from(v_total));
    if dot_clock == 0 || denom == 0 {
        return 60;
    }
    let hz = ((dot_clock + denom / 2) / denom) as u32;
    hz.clamp(24, 500)
}

/// Parses `Xft.dpi` from an X11 `XResourceManagerString` dump (e.g. `"Xft.dpi:\t144"`).
/// Uses desktop-configured logical DPI rather than raw physical panel PPI so 7" handhelds
/// (215+ PPI) aren't scaled up to 2.2x+ while 4K living-room TVs drop to 1.0x.
pub fn parse_xft_dpi(rdb: &str) -> Option<u32> {
    for line in rdb.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Xft.dpi:")
            && let Ok(v) = rest.trim().parse::<f64>()
            && v.is_finite()
            && v >= 48.0
        {
            return Some((v.round() as u32).clamp(72, 384));
        }
    }
    None
}

/// Clamps a global X11 `Xft.dpi` value to a per-monitor logical DPI that fits `height`.
/// Linux X11 / XWayland exposes only a single global `Xft.dpi` across all outputs, so
/// without per-output clamping a docked 4K TV at 200% KDE scale (`192` DPI) leaks into
/// a 1280x800 Steam Deck internal display's `MonitorBounds.dpi` and `InstanceSpec.dpi`.
pub fn effective_output_dpi(global_dpi: u32, height: u32) -> u32 {
    let max_scale = ((height as f32) / 640.0).clamp(1.0, 2.5);
    let max_dpi = ((96.0 * max_scale).round() as u32).max(96);
    global_dpi.min(max_dpi)
}

/// Derives logical DPI from desktop toolkit scale environment variables (`QT_SCALE_FACTOR`
/// or `GDK_SCALE`), returning `None` when unset or invalid.
pub fn env_scale_dpi(qt: Option<&str>, gdk: Option<&str>) -> Option<u32> {
    for raw in [qt, gdk].into_iter().flatten() {
        if let Ok(f) = raw.trim().parse::<f64>()
            && f.is_finite()
            && (0.5..=4.0).contains(&f)
        {
            return Some(((96.0 * f).round() as u32).clamp(72, 384));
        }
    }
    None
}

/// Reads enabled & connected monitors from a DRM sysfs root (normally `/sys/class/drm`).
/// Places external displays (HDMI/DP) ahead of internal panels (`eDP`) when both are
/// active if no primary is indicated, laying them out side-by-side cleanly when sysfs has
/// no virtual-desktop coordinates.
pub fn read_drm_monitors(drm_root: &Path) -> Vec<MonitorInfo> {
    let Ok(entries) = std::fs::read_dir(drm_root) else {
        return Vec::new();
    };
    let mut found: Vec<(bool, String, u32, u32, u32)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let status = std::fs::read_to_string(p.join("status")).unwrap_or_default();
        if status.trim() != "connected" {
            continue;
        }
        // Skip physically connected panels that the compositor disabled (e.g. Deck lid/dock).
        if let Ok(enabled) = std::fs::read_to_string(p.join("enabled"))
            && enabled.trim() == "disabled"
        {
            continue;
        }
        let modes = std::fs::read_to_string(p.join("modes")).unwrap_or_default();
        let Some((w, h, hz)) = modes.lines().find_map(parse_mode_line) else {
            continue;
        };
        let raw_name = entry.file_name().to_string_lossy().into_owned();
        let name = clean_drm_connector(&raw_name);
        // Handheld internal panels (Steam Deck eDP-1) often advertise 800x1280 portrait in DRM
        // while the compositor rotates them to 1280x800 landscape.
        let is_internal = name.starts_with("eDP") || name.starts_with("DSI") || name.starts_with("LVDS");
        let (w, h) = if is_internal && h > w { (h, w) } else { (w, h) };
        found.push((!is_internal, name, w, h, hz));
    }
    // External (TV / monitor) first if active, else internal; deterministic by name.
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut x = 0i32;
    let env_dpi = env_scale_dpi(
        std::env::var("QT_SCALE_FACTOR").ok().as_deref(),
        std::env::var("GDK_SCALE").ok().as_deref(),
    )
    .unwrap_or(96);
    found
        .into_iter()
        .enumerate()
        .map(|(idx, (_, name, w, h, hz))| {
            let b = MonitorBounds { x, y: 0, width: w, height: h, dpi: effective_output_dpi(env_dpi, w.min(h)) };
            x = x.saturating_add(w as i32);
            MonitorInfo { bounds: b, name, refresh_hz: hz, primary: idx == 0 }
        })
        .collect()
}

/// Collapses mirrored/cloned displays that occupy identical virtual-desktop rectangles
/// `(x, y, width, height)` into a single entry (preserving `primary` if either twin is
/// primary), so KDE/SteamOS "Unify Outputs" doesn't spawn stacked fullscreen windows.
pub fn dedupe_mirrored_monitors(monitors: Vec<MonitorInfo>) -> Vec<MonitorInfo> {
    let mut out: Vec<MonitorInfo> = Vec::with_capacity(monitors.len());
    for m in monitors {
        if let Some(existing) = out.iter_mut().find(|e| {
            e.bounds.x == m.bounds.x
                && e.bounds.y == m.bounds.y
                && e.bounds.width == m.bounds.width
                && e.bounds.height == m.bounds.height
        }) {
            if m.primary && !existing.primary {
                *existing = m;
            }
            continue;
        }
        out.push(m);
    }
    out
}

/// Whether we are running inside SteamOS Gaming Mode (Gamescope nested compositor).
pub fn in_gamescope() -> bool {
    std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|v| v.eq_ignore_ascii_case("gamescope"))
}

/// Counts physically connected DRM displays (even if Gamescope hides secondary ones).
pub fn connected_drm_count() -> usize {
    #[cfg(unix)]
    {
        std::fs::read_dir("/sys/class/drm")
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| std::fs::read_to_string(e.path().join("status")).is_ok_and(|s| s.trim() == "connected"))
            .count()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Returns the unclamped global desktop logical DPI (`Xft.dpi` -> `QT_SCALE_FACTOR` /
/// `GDK_SCALE` -> `96`), matching the virtual-desktop scale factor used by `winit`/`eframe`
/// on X11 and XWayland.
#[cfg(unix)]
pub fn desktop_dpi() -> u32 {
    xrandr::x11_desktop_dpi()
        .or_else(|| {
            env_scale_dpi(
                std::env::var("QT_SCALE_FACTOR").ok().as_deref(),
                std::env::var("GDK_SCALE").ok().as_deref(),
            )
        })
        .unwrap_or(96)
}

/// Enumerates all active monitors on Linux / SteamOS:
/// `PEERPARTY_SCREEN` override -> XRandR -> X11 root screen -> DRM sysfs -> 1280x800 default.
#[cfg(unix)]
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    if let Some((w, h, hz)) = std::env::var("PEERPARTY_SCREEN").ok().as_deref().and_then(parse_mode_line) {
        return vec![MonitorInfo {
            bounds: MonitorBounds { x: 0, y: 0, width: w, height: h, dpi: 96 },
            name: "Display 1".into(),
            refresh_hz: hz,
            primary: true,
        }];
    }
    if let Some(xrr) = xrandr::enumerate()
        && !xrr.is_empty()
    {
        return xrr;
    }
    if let Some((w, h)) = xrandr::x11_root_size() {
        let dpi = env_scale_dpi(
            std::env::var("QT_SCALE_FACTOR").ok().as_deref(),
            std::env::var("GDK_SCALE").ok().as_deref(),
        )
        .unwrap_or(96);
        let dpi = effective_output_dpi(dpi, w.min(h));
        return vec![MonitorInfo {
            bounds: MonitorBounds { x: 0, y: 0, width: w, height: h, dpi },
            name: if in_gamescope() { "Gamescope".into() } else { "Display 1".into() },
            refresh_hz: 60,
            primary: true,
        }];
    }
    let drm = read_drm_monitors(Path::new("/sys/class/drm"));
    if !drm.is_empty() {
        return drm;
    }
    vec![MonitorInfo {
        bounds: MonitorBounds { x: 0, y: 0, width: 1280, height: 800, dpi: 96 },
        name: "Display 1".into(),
        refresh_hz: 60,
        primary: true,
    }]
}

#[cfg(unix)]
mod xrandr {
    use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_ushort, c_void};
    use std::sync::{Mutex, OnceLock};

    use super::{MonitorBounds, MonitorInfo, env_scale_dpi, parse_xft_dpi, xrr_mode_hz};

    type Display = c_void;
    type Window = c_ulong;
    type RROutput = c_ulong;
    type RRCrtc = c_ulong;
    type RRMode = c_ulong;
    type Time = c_ulong;

    const XA_RESOURCE_MANAGER: c_ulong = 23;
    const XA_STRING: c_ulong = 31;

    #[repr(C)]
    struct XRRModeInfo {
        id: RRMode,
        width: c_uint,
        height: c_uint,
        dot_clock: c_ulong,
        h_sync_start: c_uint,
        h_sync_end: c_uint,
        h_total: c_uint,
        h_skew: c_uint,
        v_sync_start: c_uint,
        v_sync_end: c_uint,
        v_total: c_uint,
        name: *mut c_char,
        name_length: c_uint,
        mode_flags: c_ulong,
    }

    #[repr(C)]
    struct XRRScreenResources {
        timestamp: Time,
        config_timestamp: Time,
        ncrtc: c_int,
        crtcs: *mut RRCrtc,
        noutput: c_int,
        outputs: *mut RROutput,
        nmode: c_int,
        modes: *mut XRRModeInfo,
    }

    #[repr(C)]
    struct XRRCrtcInfo {
        timestamp: Time,
        x: c_int,
        y: c_int,
        width: c_uint,
        height: c_uint,
        mode: RRMode,
        noutput: c_int,
        outputs: *mut RROutput,
        rotation: c_ushort,
        npossible: c_int,
        possible: *mut RROutput,
    }

    #[repr(C)]
    struct XRROutputInfo {
        timestamp: Time,
        crtc: RRCrtc,
        name: *mut c_char,
        name_len: c_int,
        mm_width: c_ulong,
        mm_height: c_ulong,
        connection: c_ushort,
        subpixel_order: c_ushort,
        ncrtc: c_int,
        crtcs: *mut RRCrtc,
        nclone: c_int,
        clones: *mut RROutput,
        nmode: c_int,
        npreferred: c_int,
        modes: *mut RRMode,
    }

    struct X11Fns {
        open: unsafe extern "C" fn(*const c_char) -> *mut Display,
        close: unsafe extern "C" fn(*mut Display) -> c_int,
        default_screen: unsafe extern "C" fn(*mut Display) -> c_int,
        width: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
        height: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
        root_win: unsafe extern "C" fn(*mut Display, c_int) -> Window,
        get_geometry: Option<
            unsafe extern "C" fn(
                *mut Display,
                Window,
                *mut Window,
                *mut c_int,
                *mut c_int,
                *mut c_uint,
                *mut c_uint,
                *mut c_uint,
                *mut c_uint,
            ) -> c_int,
        >,
        get_window_property: Option<
            unsafe extern "C" fn(
                *mut Display,
                Window,
                c_ulong,
                c_long,
                c_long,
                c_int,
                c_ulong,
                *mut c_ulong,
                *mut c_int,
                *mut c_ulong,
                *mut c_ulong,
                *mut *mut u8,
            ) -> c_int,
        >,
        xfree: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
        rdb_string: Option<unsafe extern "C" fn(*mut Display) -> *const c_char>,
    }

    struct XrrFns {
        get_res: unsafe extern "C" fn(*mut Display, Window) -> *mut XRRScreenResources,
        free_res: unsafe extern "C" fn(*mut XRRScreenResources),
        get_out: unsafe extern "C" fn(*mut Display, *mut XRRScreenResources, RROutput) -> *mut XRROutputInfo,
        free_out: unsafe extern "C" fn(*mut XRROutputInfo),
        get_crtc: unsafe extern "C" fn(*mut Display, *mut XRRScreenResources, RRCrtc) -> *mut XRRCrtcInfo,
        free_crtc: unsafe extern "C" fn(*mut XRRCrtcInfo),
        get_primary: Option<unsafe extern "C" fn(*mut Display, Window) -> RROutput>,
    }

    fn dlopen_permanent(names: &[&CStr]) -> Option<*mut c_void> {
        names
            .iter()
            .map(|n| unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) })
            .find(|h| !h.is_null())
    }

    fn x11_fns() -> Option<&'static X11Fns> {
        static FNS: OnceLock<Option<X11Fns>> = OnceLock::new();
        FNS.get_or_init(|| {
            let lib = dlopen_permanent(&[c"libX11.so.6", c"libX11.so"])?;
            macro_rules! sym {
                ($n:literal) => {{
                    let p = unsafe { libc::dlsym(lib, $n.as_ptr()) };
                    if p.is_null() {
                        return None;
                    }
                    unsafe { std::mem::transmute::<*mut c_void, _>(p) }
                }};
            }
            macro_rules! opt_sym {
                ($n:literal) => {{
                    let p = unsafe { libc::dlsym(lib, $n.as_ptr()) };
                    (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, _>(p) })
                }};
            }
            Some(X11Fns {
                open: sym!(c"XOpenDisplay"),
                close: sym!(c"XCloseDisplay"),
                default_screen: sym!(c"XDefaultScreen"),
                width: sym!(c"XDisplayWidth"),
                height: sym!(c"XDisplayHeight"),
                root_win: sym!(c"XRootWindow"),
                get_geometry: opt_sym!(c"XGetGeometry"),
                get_window_property: opt_sym!(c"XGetWindowProperty"),
                xfree: opt_sym!(c"XFree"),
                rdb_string: opt_sym!(c"XResourceManagerString"),
            })
        })
        .as_ref()
    }

    fn xrr_fns() -> Option<&'static XrrFns> {
        static FNS: OnceLock<Option<XrrFns>> = OnceLock::new();
        FNS.get_or_init(|| {
            let lib = dlopen_permanent(&[c"libXrandr.so.2", c"libXrandr.so"])?;
            macro_rules! sym {
                ($n:literal) => {{
                    let p = unsafe { libc::dlsym(lib, $n.as_ptr()) };
                    if p.is_null() {
                        return None;
                    }
                    unsafe { std::mem::transmute::<*mut c_void, _>(p) }
                }};
            }
            let get_primary = {
                let p = unsafe { libc::dlsym(lib, c"XRRGetOutputPrimary".as_ptr()) };
                (!p.is_null()).then(|| unsafe { std::mem::transmute(p) })
            };
            Some(XrrFns {
                get_res: sym!(c"XRRGetScreenResourcesCurrent"),
                free_res: sym!(c"XRRFreeScreenResources"),
                get_out: sym!(c"XRRGetOutputInfo"),
                free_out: sym!(c"XRRFreeOutputInfo"),
                get_crtc: sym!(c"XRRGetCrtcInfo"),
                free_crtc: sym!(c"XRRFreeCrtcInfo"),
                get_primary,
            })
        })
        .as_ref()
    }

    /// Reuses a persistent mutex-guarded X11 `Display*` across periodic monitor polls so
    /// 2s/5s topology checks never `dlopen`/`XOpenDisplay`/`XCloseDisplay`/`dlclose` on
    /// the host main thread. Reopens once automatically if the X11 connection dropped.
    fn with_display<T>(x11: &X11Fns, mut f: impl FnMut(*mut Display) -> Option<T>) -> Option<T> {
        static CONN: Mutex<Option<usize>> = Mutex::new(None);
        let mut guard = CONN.lock().unwrap_or_else(|e| e.into_inner());
        for attempt in 0..2 {
            let dpy = match *guard {
                Some(raw) => raw as *mut Display,
                None => {
                    let opened = unsafe { (x11.open)(std::ptr::null()) };
                    if opened.is_null() {
                        return None;
                    }
                    *guard = Some(opened as usize);
                    opened
                }
            };
            if let Some(res) = f(dpy) {
                return Some(res);
            }
            // Query failed (e.g. X11/XWayland server restarted): drop stale handle and retry once.
            *guard = None;
            unsafe { (x11.close)(dpy) };
            if attempt == 1 {
                return None;
            }
        }
        None
    }

    /// Reads the live root `RESOURCE_MANAGER` property so `Xft.dpi` updates (e.g. SteamOS
    /// KDE scaling changes on dock/undock) are picked up on the persistent `Display*`.
    fn read_resource_manager(x11: &X11Fns, dpy: *mut Display, root: Window) -> Option<String> {
        if let (Some(get_prop), Some(xfree)) = (x11.get_window_property, x11.xfree) {
            let mut actual_type: c_ulong = 0;
            let mut actual_format: c_int = 0;
            let mut nitems: c_ulong = 0;
            let mut bytes_after: c_ulong = 0;
            let mut prop: *mut u8 = std::ptr::null_mut();
            let status = unsafe {
                get_prop(
                    dpy,
                    root,
                    XA_RESOURCE_MANAGER,
                    0,
                    16_384,
                    0,
                    XA_STRING,
                    &mut actual_type,
                    &mut actual_format,
                    &mut nitems,
                    &mut bytes_after,
                    &mut prop,
                )
            };
            if status == 0 && !prop.is_null() {
                let s = (actual_format == 8 && nitems > 0)
                    .then(|| String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(prop, nitems as usize) }).into_owned());
                unsafe { xfree(prop.cast()) };
                if s.is_some() {
                    return s;
                }
            }
        }
        x11.rdb_string.and_then(|f| {
            let ptr = unsafe { f(dpy) };
            (!ptr.is_null()).then(|| unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned())
        })
    }

    pub fn x11_desktop_dpi() -> Option<u32> {
        let x11 = x11_fns()?;
        with_display(x11, |dpy| {
            let scr = unsafe { (x11.default_screen)(dpy) };
            let root = unsafe { (x11.root_win)(dpy, scr) };
            read_resource_manager(x11, dpy, root).as_deref().and_then(parse_xft_dpi)
        })
    }

    pub fn x11_root_size() -> Option<(u32, u32)> {
        let x11 = x11_fns()?;
        with_display(x11, |dpy| {
            let scr = unsafe { (x11.default_screen)(dpy) };
            if let Some(get_geom) = x11.get_geometry {
                let root = unsafe { (x11.root_win)(dpy, scr) };
                let (mut r, mut x, mut y, mut w, mut h, mut bw, mut depth) = (0, 0, 0, 0, 0, 0, 0);
                if unsafe { get_geom(dpy, root, &mut r, &mut x, &mut y, &mut w, &mut h, &mut bw, &mut depth) } != 0 && w > 0 && h > 0 {
                    return Some((w, h));
                }
            }
            let w = unsafe { (x11.width)(dpy, scr) };
            let h = unsafe { (x11.height)(dpy, scr) };
            (w > 0 && h > 0).then_some((w as u32, h as u32))
        })
    }

    pub fn enumerate() -> Option<Vec<MonitorInfo>> {
        let x11 = x11_fns()?;
        let xrr = xrr_fns()?;
        with_display(x11, |dpy| {
            let scr = unsafe { (x11.default_screen)(dpy) };
            let root = unsafe { (x11.root_win)(dpy, scr) };
            let res = unsafe { (xrr.get_res)(dpy, root) };
            if res.is_null() {
                return None;
            }
            let desktop_dpi = read_resource_manager(x11, dpy, root)
                .as_deref()
                .and_then(parse_xft_dpi)
                .or_else(|| {
                    env_scale_dpi(
                        std::env::var("QT_SCALE_FACTOR").ok().as_deref(),
                        std::env::var("GDK_SCALE").ok().as_deref(),
                    )
                })
                .unwrap_or(96);
            let primary_out = xrr.get_primary.map(|f| unsafe { f(dpy, root) }).unwrap_or(0);
            let r = unsafe { &*res };
            let modes = if !r.modes.is_null() && r.nmode > 0 {
                unsafe { std::slice::from_raw_parts(r.modes, r.nmode as usize) }
            } else {
                &[]
            };
            let outputs = if !r.outputs.is_null() && r.noutput > 0 {
                unsafe { std::slice::from_raw_parts(r.outputs, r.noutput as usize) }
            } else {
                &[]
            };
            let mut out_list: Vec<MonitorInfo> = Vec::new();
            for &oid in outputs {
                let oi_ptr = unsafe { (xrr.get_out)(dpy, res, oid) };
                if oi_ptr.is_null() {
                    continue;
                }
                let oi = unsafe { &*oi_ptr };
                // connection == 0 is RR_Connected; crtc != 0 means actively driven.
                if oi.connection == 0 && oi.crtc != 0 {
                    let ci_ptr = unsafe { (xrr.get_crtc)(dpy, res, oi.crtc) };
                    if !ci_ptr.is_null() {
                        let ci = unsafe { &*ci_ptr };
                        if ci.width > 0 && ci.height > 0 {
                            let name = if !oi.name.is_null() && oi.name_len > 0 {
                                let bytes = unsafe { std::slice::from_raw_parts(oi.name.cast::<u8>(), oi.name_len as usize) };
                                String::from_utf8_lossy(bytes).trim().to_string()
                            } else {
                                format!("Output {}", out_list.len() + 1)
                            };
                            let hz = modes
                                .iter()
                                .find(|m| m.id == ci.mode)
                                .map_or(60, |m| xrr_mode_hz(m.dot_clock as u64, m.h_total, m.v_total));
                            let primary = oid == primary_out;
                            out_list.push(MonitorInfo {
                                bounds: MonitorBounds {
                                    x: ci.x,
                                    y: ci.y,
                                    width: ci.width,
                                    height: ci.height,
                                    dpi: super::effective_output_dpi(desktop_dpi, ci.width.min(ci.height)),
                                },
                                name,
                                refresh_hz: hz,
                                primary,
                            });
                        }
                        unsafe { (xrr.free_crtc)(ci_ptr) };
                    }
                }
                unsafe { (xrr.free_out)(oi_ptr) };
            }
            unsafe { (xrr.free_res)(res) };
            let mut out_list = super::dedupe_mirrored_monitors(out_list);
            if out_list.is_empty() {
                return None;
            }
            if !out_list.iter().any(|m| m.primary) {
                out_list[0].primary = true;
            }
            out_list.sort_by_key(|m| (!m.primary, m.bounds.x, m.bounds.y));
            Some(out_list)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_drm_and_mode_lines() {
        assert_eq!(parse_mode_line("1920x1080"), Some((1920, 1080, 60)));
        assert_eq!(parse_mode_line("2560x1440@144Hz"), Some((2560, 1440, 144)));
        assert_eq!(parse_mode_line("bad"), None);
        assert_eq!(clean_drm_connector("card0-HDMI-A-1"), "HDMI-A-1");
        assert_eq!(clean_drm_connector("card1-eDP-1"), "eDP-1");
        assert_eq!(xrr_mode_hz(148_500_000, 2200, 1125), 60);
        assert_eq!(xrr_mode_hz(594_000_000, 4400, 2250), 60);
        assert_eq!(parse_xft_dpi("Xcursor.size:\t24\nXft.dpi:\t144\n"), Some(144));
        assert_eq!(parse_xft_dpi("Xft.dpi: 120.4\n"), Some(120));
        assert_eq!(parse_xft_dpi("Xcursor.size: 24\n"), None);
        assert_eq!(env_scale_dpi(Some("1.5"), None), Some(144));
        assert_eq!(env_scale_dpi(None, Some("2")), Some(192));
        assert_eq!(env_scale_dpi(Some("bad"), Some("0")), None);
        assert_eq!(effective_output_dpi(192, 2160), 192, "4K TV keeps 200% KDE Xft.dpi");
        assert_eq!(effective_output_dpi(192, 800), 120, "Steam Deck 1280x800 clamps leaked 200% Xft.dpi");
        assert_eq!(effective_output_dpi(96, 800), 96, "100% DPI passes through unchanged");
        assert_eq!(effective_output_dpi(144, 1080), 144, "1080p keeps 150% DPI");
        assert_eq!(effective_output_dpi(288, 2160), 240, "ceiling caps at 2.5x (240 DPI)");

        // Mock docked Steam Deck: portrait internal eDP-1 + external 1080p HDMI-A-1 + disabled DP-1.
        let dir = std::env::temp_dir().join(format!("peerparty-drm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("card0-eDP-1")).unwrap();
        std::fs::write(dir.join("card0-eDP-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card0-eDP-1/enabled"), "enabled\n").unwrap();
        std::fs::write(dir.join("card0-eDP-1/modes"), "800x1280\n").unwrap();

        std::fs::create_dir_all(dir.join("card0-HDMI-A-1")).unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/enabled"), "enabled\n").unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/modes"), "1920x1080\n1280x720\n").unwrap();

        std::fs::create_dir_all(dir.join("card0-DP-1")).unwrap();
        std::fs::write(dir.join("card0-DP-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card0-DP-1/enabled"), "disabled\n").unwrap();
        std::fs::write(dir.join("card0-DP-1/modes"), "3840x2160\n").unwrap();

        let mons = read_drm_monitors(&dir);
        assert_eq!(mons.len(), 2, "disabled DP-1 is skipped");
        assert_eq!(mons[0].name, "HDMI-A-1");
        assert_eq!((mons[0].bounds.x, mons[0].bounds.width, mons[0].bounds.height, mons[0].primary), (0, 1920, 1080, true));
        assert_eq!(mons[1].name, "eDP-1");
        assert_eq!((mons[1].bounds.x, mons[1].bounds.width, mons[1].bounds.height, mons[1].primary), (1920, 1280, 800, false));
        let _ = std::fs::remove_dir_all(&dir);

        // Mirrored outputs at identical (0, 0, 1920, 1080) collapse to one entry, keeping primary.
        let mirrored = vec![
            MonitorInfo {
                bounds: MonitorBounds { x: 0, y: 0, width: 1920, height: 1080, dpi: 96 },
                name: "eDP-1".into(),
                refresh_hz: 60,
                primary: false,
            },
            MonitorInfo {
                bounds: MonitorBounds { x: 0, y: 0, width: 1920, height: 1080, dpi: 96 },
                name: "HDMI-A-1".into(),
                refresh_hz: 60,
                primary: true,
            },
            MonitorInfo {
                bounds: MonitorBounds { x: 1920, y: 0, width: 1280, height: 800, dpi: 96 },
                name: "DP-1".into(),
                refresh_hz: 60,
                primary: false,
            },
        ];
        let deduped = dedupe_mirrored_monitors(mirrored);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].name, "HDMI-A-1");
        assert!(deduped[0].primary);
        assert_eq!(deduped[1].name, "DP-1");
    }

    #[test]
    fn read_drm_monitors_clamps_high_dpi_on_small_panel() {
        struct EnvGuard(&'static str, Option<std::ffi::OsString>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match &self.1 {
                    Some(v) => unsafe { std::env::set_var(self.0, v) },
                    None => unsafe { std::env::remove_var(self.0) },
                }
            }
        }
        let _qt = EnvGuard("QT_SCALE_FACTOR", std::env::var_os("QT_SCALE_FACTOR"));
        unsafe { std::env::set_var("QT_SCALE_FACTOR", "2") };

        let dir = std::env::temp_dir().join(format!("peerparty-drm-dpi-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("card0-eDP-1")).unwrap();
        std::fs::write(dir.join("card0-eDP-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card0-eDP-1/enabled"), "enabled\n").unwrap();
        std::fs::write(dir.join("card0-eDP-1/modes"), "800x1280\n").unwrap();

        std::fs::create_dir_all(dir.join("card0-HDMI-A-1")).unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/status"), "connected\n").unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/enabled"), "enabled\n").unwrap();
        std::fs::write(dir.join("card0-HDMI-A-1/modes"), "3840x2160\n").unwrap();

        let mons = read_drm_monitors(&dir);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(mons.len(), 2);
        assert_eq!(mons[0].name, "HDMI-A-1");
        assert_eq!(mons[0].bounds.dpi, 192, "4K external display keeps 200% QT_SCALE_FACTOR");
        assert_eq!(mons[1].name, "eDP-1");
        assert_eq!(mons[1].bounds.dpi, effective_output_dpi(192, 800), "800p internal panel clamps leaked 200% DPI");
        assert_eq!(mons[1].bounds.dpi, 120);
    }
}
