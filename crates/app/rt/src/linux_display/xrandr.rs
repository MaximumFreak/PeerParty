use peerparty_base::sync::Mutex;
use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_ushort, c_void};
use std::sync::OnceLock;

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
    get_window_property: Option<XGetWindowPropertyFn>,
    xfree: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    rdb_string: Option<unsafe extern "C" fn(*mut Display) -> *const c_char>,
}

type XGetWindowPropertyFn = unsafe extern "C" fn(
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
) -> c_int;

#[repr(C)]
struct XTransform {
    matrix: [[c_int; 3]; 3],
}

#[repr(C)]
struct XRRCrtcTransformAttributes {
    pending_transform: XTransform,
    pending_filter: *mut c_char,
    pending_nparams: c_int,
    pending_params: *mut c_int,
    current_transform: XTransform,
    current_filter: *mut c_char,
    current_nparams: c_int,
    current_params: *mut c_int,
}

struct XrrFns {
    get_res: unsafe extern "C" fn(*mut Display, Window) -> *mut XRRScreenResources,
    free_res: unsafe extern "C" fn(*mut XRRScreenResources),
    get_out:
        unsafe extern "C" fn(*mut Display, *mut XRRScreenResources, RROutput) -> *mut XRROutputInfo,
    free_out: unsafe extern "C" fn(*mut XRROutputInfo),
    get_crtc:
        unsafe extern "C" fn(*mut Display, *mut XRRScreenResources, RRCrtc) -> *mut XRRCrtcInfo,
    free_crtc: unsafe extern "C" fn(*mut XRRCrtcInfo),
    get_primary: Option<unsafe extern "C" fn(*mut Display, Window) -> RROutput>,
    get_crtc_transform: Option<
        unsafe extern "C" fn(*mut Display, RRCrtc, *mut *mut XRRCrtcTransformAttributes) -> c_int,
    >,
}

fn dlopen_permanent(names: &[&CStr]) -> Option<*mut c_void> {
    names
        .iter()
        .map(|n| {
            // SAFETY: Each `n` is a valid NUL-terminated shared-library name; loaded handles
            // are intentionally kept open for the lifetime of the process.
            unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) }
        })
        .find(|h| !h.is_null())
}

unsafe extern "C" fn ignore_x11_error(_dpy: *mut Display, _err: *mut c_void) -> c_int {
    0
}

unsafe extern "C" fn log_x11_io_error(_dpy: *mut Display) -> c_int {
    crate::logging::shell_note("x11: fatal X11 I/O error; libX11 is exiting");
    0
}

/// Initializes Xlib thread safety (`XInitThreads`) and installs non-fatal/diagnostic X11
/// error handlers once, before the process's first `XOpenDisplay` call. Calling
/// `XInitThreads` after an earlier `XOpenDisplay` leaves existing `Display*` connections
/// with null lock tables and races libX11's global lock state across multi-monitor threads.
pub fn init_x11_threads() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let Some(lib) = dlopen_permanent(&[c"libX11.so.6", c"libX11.so"]) else {
            return;
        };
        // SAFETY: `lib` is a live `libX11` handle kept open permanently; symbol name is NUL-terminated.
        let init_p = unsafe { libc::dlsym(lib, c"XInitThreads".as_ptr()) };
        if !init_p.is_null() {
            // SAFETY: `XInitThreads` takes no arguments and returns `c_int`.
            let init_threads: unsafe extern "C" fn() -> c_int =
                unsafe { std::mem::transmute(init_p) };
            // SAFETY: Called once inside `INIT.call_once` before any `XOpenDisplay` call.
            unsafe { init_threads() };
        }
        // SAFETY: `lib` is a live `libX11` handle kept open permanently; symbol name is NUL-terminated.
        let err_p = unsafe { libc::dlsym(lib, c"XSetErrorHandler".as_ptr()) };
        if !err_p.is_null() {
            // SAFETY: Matches libX11's `XSetErrorHandler` C signature.
            let set_err: unsafe extern "C" fn(
                Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>,
            ) -> *mut c_void = unsafe { std::mem::transmute(err_p) };
            // SAFETY: `ignore_x11_error` matches libX11's error-handler callback ABI.
            unsafe { set_err(Some(ignore_x11_error)) };
        }
        // SAFETY: `lib` is a live `libX11` handle kept open permanently; symbol name is NUL-terminated.
        let io_err_p = unsafe { libc::dlsym(lib, c"XSetIOErrorHandler".as_ptr()) };
        if !io_err_p.is_null() {
            // SAFETY: Matches libX11's `XSetIOErrorHandler` C signature.
            let set_io_err: unsafe extern "C" fn(
                Option<unsafe extern "C" fn(*mut Display) -> c_int>,
            ) -> *mut c_void = unsafe { std::mem::transmute(io_err_p) };
            // SAFETY: `log_x11_io_error` matches libX11's I/O error-handler callback ABI.
            unsafe { set_io_err(Some(log_x11_io_error)) };
        }
    });
}

fn x11_fns() -> Option<&'static X11Fns> {
    static FNS: OnceLock<Option<X11Fns>> = OnceLock::new();
    FNS.get_or_init(|| {
        init_x11_threads();
        let lib = dlopen_permanent(&[c"libX11.so.6", c"libX11.so"])?;
        macro_rules! sym {
            ($n:literal, $ty:ty) => {{
                // SAFETY: `lib` is a live `libX11` handle kept open permanently; `$n` is a NUL-terminated C literal.
                let p = unsafe { libc::dlsym(lib, $n.as_ptr()) };
                if p.is_null() {
                    return None;
                }
                // SAFETY: Each field of `X11Fns` matches the documented libX11 C signature for `$n`.
                unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
            }};
        }
        macro_rules! opt_sym {
            ($n:literal, $ty:ty) => {{
                // SAFETY: `lib` is a live `libX11` handle kept open permanently; `$n` is a NUL-terminated C literal.
                let p = unsafe { libc::dlsym(lib, $n.as_ptr()) };
                (!p.is_null()).then(|| {
                    // SAFETY: Non-null `$n` symbol matches the corresponding optional libX11 C signature.
                    unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
                })
            }};
        }
        Some(X11Fns {
            open: sym!(
                c"XOpenDisplay",
                unsafe extern "C" fn(*const c_char) -> *mut Display
            ),
            close: sym!(
                c"XCloseDisplay",
                unsafe extern "C" fn(*mut Display) -> c_int
            ),
            default_screen: sym!(
                c"XDefaultScreen",
                unsafe extern "C" fn(*mut Display) -> c_int
            ),
            width: sym!(
                c"XDisplayWidth",
                unsafe extern "C" fn(*mut Display, c_int) -> c_int
            ),
            height: sym!(
                c"XDisplayHeight",
                unsafe extern "C" fn(*mut Display, c_int) -> c_int
            ),
            root_win: sym!(
                c"XRootWindow",
                unsafe extern "C" fn(*mut Display, c_int) -> Window
            ),
            get_geometry: opt_sym!(
                c"XGetGeometry",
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
                ) -> c_int
            ),
            get_window_property: opt_sym!(c"XGetWindowProperty", XGetWindowPropertyFn),
            xfree: opt_sym!(c"XFree", unsafe extern "C" fn(*mut c_void) -> c_int),
            rdb_string: opt_sym!(
                c"XResourceManagerString",
                unsafe extern "C" fn(*mut Display) -> *const c_char
            ),
        })
    })
    .as_ref()
}

fn xrr_fns() -> Option<&'static XrrFns> {
    static FNS: OnceLock<Option<XrrFns>> = OnceLock::new();
    FNS.get_or_init(|| {
        let lib = dlopen_permanent(&[c"libXrandr.so.2", c"libXrandr.so"])?;
        macro_rules! sym {
            ($n:literal, $ty:ty) => {{
                // SAFETY: `lib` is a live `libXrandr` handle kept open permanently; `$n` is a NUL-terminated C literal.
                let p = unsafe { libc::dlsym(lib, $n.as_ptr()) };
                if p.is_null() {
                    return None;
                }
                // SAFETY: Each field of `XrrFns` matches the documented libXrandr C signature for `$n`.
                unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
            }};
        }
        let get_primary = {
            // SAFETY: `lib` is a live `libXrandr` handle kept open permanently.
            let p = unsafe { libc::dlsym(lib, c"XRRGetOutputPrimary".as_ptr()) };
            (!p.is_null()).then(|| {
                // SAFETY: Matches libXrandr's `XRRGetOutputPrimary` C signature.
                unsafe {
                    std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*mut Display, Window) -> RROutput,
                    >(p)
                }
            })
        };
        let get_crtc_transform = {
            // SAFETY: `lib` is a live `libXrandr` handle kept open permanently.
            let p = unsafe { libc::dlsym(lib, c"XRRGetCrtcTransform".as_ptr()) };
            (!p.is_null()).then(|| {
                // SAFETY: Matches libXrandr's `XRRGetCrtcTransform` C signature.
                unsafe {
                    std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(
                            *mut Display,
                            RRCrtc,
                            *mut *mut XRRCrtcTransformAttributes,
                        ) -> c_int,
                    >(p)
                }
            })
        };
        Some(XrrFns {
            get_res: sym!(
                c"XRRGetScreenResourcesCurrent",
                unsafe extern "C" fn(*mut Display, Window) -> *mut XRRScreenResources
            ),
            free_res: sym!(
                c"XRRFreeScreenResources",
                unsafe extern "C" fn(*mut XRRScreenResources)
            ),
            get_out: sym!(
                c"XRRGetOutputInfo",
                unsafe extern "C" fn(
                    *mut Display,
                    *mut XRRScreenResources,
                    RROutput,
                ) -> *mut XRROutputInfo
            ),
            free_out: sym!(
                c"XRRFreeOutputInfo",
                unsafe extern "C" fn(*mut XRROutputInfo)
            ),
            get_crtc: sym!(
                c"XRRGetCrtcInfo",
                unsafe extern "C" fn(
                    *mut Display,
                    *mut XRRScreenResources,
                    RRCrtc,
                ) -> *mut XRRCrtcInfo
            ),
            free_crtc: sym!(c"XRRFreeCrtcInfo", unsafe extern "C" fn(*mut XRRCrtcInfo)),
            get_primary,
            get_crtc_transform,
        })
    })
    .as_ref()
}

/// Reuses a persistent mutex-guarded X11 `Display*` across periodic monitor polls so
/// 2s/5s topology checks never `dlopen`/`XOpenDisplay`/`XCloseDisplay`/`dlclose` on
/// the host main thread. Reopens once automatically only if `f` reports a connection
/// error (`Err(())`), keeping the connection open on benign `Ok(None)` results.
fn with_display<T>(
    x11: &X11Fns,
    mut f: impl FnMut(*mut Display) -> Result<Option<T>, ()>,
) -> Option<T> {
    static CONN: Mutex<Option<usize>> = Mutex::new(None);
    let mut guard = CONN.lock();
    for attempt in 0..2 {
        let dpy = match *guard {
            Some(raw) => raw as *mut Display,
            None => {
                // SAFETY: Null display name tells `XOpenDisplay` to use `$DISPLAY`.
                let opened = unsafe { (x11.open)(std::ptr::null()) };
                if opened.is_null() {
                    return None;
                }
                *guard = Some(opened as usize);
                opened
            }
        };
        if let Ok(res) = f(dpy) {
            return res;
        }
        // Query failed (e.g. X11/XWayland server restarted): drop stale handle and retry once.
        *guard = None;
        // SAFETY: `dpy` is owned by `CONN`, just cleared above, so it is closed exactly once.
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
        // SAFETY: `dpy` and `root` are valid for the active X11 connection and all out-parameters
        // point to initialized stack storage; non-null `prop` is freed with `xfree` below.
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
            let s = (actual_format == 8 && nitems > 0).then(|| {
                // SAFETY: `actual_format == 8` means `prop` holds `nitems` initialized bytes
                // valid until `xfree(prop)` runs below.
                let bytes = unsafe { std::slice::from_raw_parts(prop, nitems as usize) };
                String::from_utf8_lossy(bytes).into_owned()
            });
            // SAFETY: `prop` is non-null and was allocated by `XGetWindowProperty`.
            unsafe { xfree(prop.cast()) };
            if s.is_some() {
                return s;
            }
        }
    }
    x11.rdb_string.and_then(|f| {
        // SAFETY: `dpy` is valid for the active X11 connection.
        let ptr = unsafe { f(dpy) };
        (!ptr.is_null()).then(|| {
            // SAFETY: Non-null `XResourceManagerString` return value is a NUL-terminated C string
            // owned by `dpy` for the duration of the connection lock.
            let cstr = unsafe { CStr::from_ptr(ptr) };
            cstr.to_string_lossy().into_owned()
        })
    })
}

pub fn x11_desktop_dpi() -> Option<u32> {
    let x11 = x11_fns()?;
    with_display(x11, |dpy| {
        // SAFETY: `dpy` is valid for the active X11 connection.
        let scr = unsafe { (x11.default_screen)(dpy) };
        // SAFETY: `dpy` and `scr` are valid for the active X11 connection.
        let root = unsafe { (x11.root_win)(dpy, scr) };
        Ok(read_resource_manager(x11, dpy, root)
            .as_deref()
            .and_then(parse_xft_dpi))
    })
}

pub fn x11_root_size() -> Option<(u32, u32)> {
    let x11 = x11_fns()?;
    with_display(x11, |dpy| {
        // SAFETY: `dpy` is valid for the active X11 connection.
        let scr = unsafe { (x11.default_screen)(dpy) };
        if let Some(get_geom) = x11.get_geometry {
            // SAFETY: `dpy` and `scr` are valid for the active X11 connection.
            let root = unsafe { (x11.root_win)(dpy, scr) };
            let (mut r, mut x, mut y, mut w, mut h, mut bw, mut depth) = (0, 0, 0, 0, 0, 0, 0);
            // SAFETY: `dpy`/`root` are valid and all out-parameters are initialized stack locals.
            let got = unsafe {
                get_geom(
                    dpy, root, &mut r, &mut x, &mut y, &mut w, &mut h, &mut bw, &mut depth,
                )
            };
            if got != 0 && w > 0 && h > 0 {
                return Ok(Some((w, h)));
            }
        }
        // SAFETY: `dpy` and `scr` are valid for the active X11 connection.
        let w = unsafe { (x11.width)(dpy, scr) };
        // SAFETY: `dpy` and `scr` are valid for the active X11 connection.
        let h = unsafe { (x11.height)(dpy, scr) };
        if w > 0 && h > 0 {
            Ok(Some((w as u32, h as u32)))
        } else {
            Err(())
        }
    })
}

pub fn enumerate() -> Option<Vec<MonitorInfo>> {
    let x11 = x11_fns()?;
    let xrr = xrr_fns()?;
    let wl_scales = if super::in_gamescope() {
        Vec::new()
    } else {
        super::wayland_outputs::scale_map()
    };
    let (qt_scales, kwin_scales) = super::read_kde_scale_maps();
    with_display(x11, |dpy| {
        // SAFETY: `dpy` is valid for the active X11 connection.
        let scr = unsafe { (x11.default_screen)(dpy) };
        // SAFETY: `dpy` and `scr` are valid for the active X11 connection.
        let root = unsafe { (x11.root_win)(dpy, scr) };
        // SAFETY: `dpy` and `root` are valid; non-null `res` is freed with `xrr.free_res` below.
        let res = unsafe { (xrr.get_res)(dpy, root) };
        if res.is_null() {
            return Err(());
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
        let primary_out = xrr
            .get_primary
            .map(|f| {
                // SAFETY: `dpy` and `root` are valid for the active X11 connection.
                unsafe { f(dpy, root) }
            })
            .unwrap_or(0);
        // SAFETY: `res` was checked non-null above and remains live until `free_res` below.
        let r = unsafe { &*res };
        let modes = if !r.modes.is_null() && r.nmode > 0 {
            // SAFETY: `r.modes` is non-null with `r.nmode` initialized entries owned by `res`.
            unsafe { std::slice::from_raw_parts(r.modes, r.nmode as usize) }
        } else {
            &[]
        };
        let outputs = if !r.outputs.is_null() && r.noutput > 0 {
            // SAFETY: `r.outputs` is non-null with `r.noutput` initialized entries owned by `res`.
            unsafe { std::slice::from_raw_parts(r.outputs, r.noutput as usize) }
        } else {
            &[]
        };
        let mut out_list: Vec<MonitorInfo> = Vec::new();
        for &oid in outputs {
            // SAFETY: `dpy`, `res`, and `oid` are valid; non-null `oi_ptr` is freed via `free_out`.
            let oi_ptr = unsafe { (xrr.get_out)(dpy, res, oid) };
            if oi_ptr.is_null() {
                continue;
            }
            // SAFETY: `oi_ptr` was checked non-null above and remains live until `free_out`.
            let oi = unsafe { &*oi_ptr };
            // connection == 0 is RR_Connected; crtc != 0 means actively driven.
            if oi.connection == 0 && oi.crtc != 0 {
                // SAFETY: `dpy`, `res`, and `oi.crtc` are valid; non-null `ci_ptr` is freed via `free_crtc`.
                let ci_ptr = unsafe { (xrr.get_crtc)(dpy, res, oi.crtc) };
                if !ci_ptr.is_null() {
                    // SAFETY: `ci_ptr` was checked non-null above and remains live until `free_crtc`.
                    let ci = unsafe { &*ci_ptr };
                    if ci.width > 0 && ci.height > 0 {
                        let name = if !oi.name.is_null() && oi.name_len > 0 {
                            // SAFETY: `oi.name` is non-null with `oi.name_len` initialized bytes owned by `oi`.
                            let bytes = unsafe {
                                std::slice::from_raw_parts(
                                    oi.name.cast::<u8>(),
                                    oi.name_len as usize,
                                )
                            };
                            String::from_utf8_lossy(bytes).trim().to_string()
                        } else {
                            format!("Output {}", out_list.len() + 1)
                        };
                        let hz = modes
                            .iter()
                            .find(|m| m.id == ci.mode)
                            .map_or(60, |m| xrr_mode_hz(m.dot_clock, m.h_total, m.v_total));
                        let primary = oid == primary_out;
                        let xrr_scale = if let (Some(get_tf), Some(xfree)) =
                            (xrr.get_crtc_transform, x11.xfree)
                        {
                            let mut attrs: *mut XRRCrtcTransformAttributes = std::ptr::null_mut();
                            // SAFETY: `dpy` and `oi.crtc` are valid; non-null `attrs` is freed with `xfree`.
                            let tf_ok = unsafe { get_tf(dpy, oi.crtc, &mut attrs) };
                            if tf_ok != 0 && !attrs.is_null() {
                                // SAFETY: `attrs` was checked non-null above and stays live until `xfree`.
                                let m = unsafe { &(*attrs).current_transform.matrix };
                                let s = super::xrr_transform_scale(m[0][0], m[1][1], m[2][2]);
                                // SAFETY: `attrs` was allocated by `XRRGetCrtcTransform`.
                                unsafe { xfree(attrs.cast()) };
                                s
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let wl_scale = super::lookup_connector_scale(&wl_scales, &name);
                        let qt_scale = super::lookup_connector_scale(&qt_scales, &name);
                        let kwin_scale = super::lookup_connector_scale(&kwin_scales, &name);
                        let (dpi, per_output) = super::resolve_output_dpi(
                            ci.width.min(ci.height),
                            wl_scale,
                            qt_scale,
                            kwin_scale,
                            xrr_scale,
                            desktop_dpi,
                        );
                        super::record_output_dpi_source(&name, per_output);
                        out_list.push(MonitorInfo {
                            bounds: MonitorBounds {
                                x: ci.x,
                                y: ci.y,
                                width: ci.width,
                                height: ci.height,
                                dpi,
                            },
                            name,
                            refresh_hz: hz,
                            primary,
                        });
                    }
                    // SAFETY: `ci_ptr` is a non-null pointer owned by `XRRGetCrtcInfo` above.
                    unsafe { (xrr.free_crtc)(ci_ptr) };
                }
            }
            // SAFETY: `oi_ptr` is a non-null pointer owned by `XRRGetOutputInfo` above.
            unsafe { (xrr.free_out)(oi_ptr) };
        }
        // SAFETY: `res` is a non-null pointer owned by `XRRGetScreenResourcesCurrent` above.
        unsafe { (xrr.free_res)(res) };
        let out_list = super::filter_phantom_monitors(out_list);
        let mut out_list = super::dedupe_mirrored_monitors(out_list);
        if !out_list.is_empty() {
            if !out_list.iter().any(|m| m.primary)
                && let Some(first) = out_list.first_mut()
            {
                first.primary = true;
            }
            out_list.sort_by_key(|m| (!m.primary, m.bounds.x, m.bounds.y));
        }
        Ok(Some(out_list))
    })
    .filter(|list| !list.is_empty())
}
