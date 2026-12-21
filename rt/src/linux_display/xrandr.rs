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
#[allow(dead_code, reason = "mirrors C ABI XRRCrtcTransformAttributes layout")]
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
        .map(|n| unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) })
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
        let init_p = unsafe { libc::dlsym(lib, c"XInitThreads".as_ptr()) };
        if !init_p.is_null() {
            let init_threads: unsafe extern "C" fn() -> c_int =
                unsafe { std::mem::transmute(init_p) };
            unsafe { init_threads() };
        }
        let err_p = unsafe { libc::dlsym(lib, c"XSetErrorHandler".as_ptr()) };
        if !err_p.is_null() {
            let set_err: unsafe extern "C" fn(
                Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>,
            ) -> *mut c_void = unsafe { std::mem::transmute(err_p) };
            unsafe { set_err(Some(ignore_x11_error)) };
        }
        let io_err_p = unsafe { libc::dlsym(lib, c"XSetIOErrorHandler".as_ptr()) };
        if !io_err_p.is_null() {
            let set_io_err: unsafe extern "C" fn(
                Option<unsafe extern "C" fn(*mut Display) -> c_int>,
            ) -> *mut c_void = unsafe { std::mem::transmute(io_err_p) };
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
        let get_crtc_transform = {
            let p = unsafe { libc::dlsym(lib, c"XRRGetCrtcTransform".as_ptr()) };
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
            get_crtc_transform,
        })
    })
    .as_ref()
}

/// Reuses a persistent mutex-guarded X11 `Display*` across periodic monitor polls so
/// 2s/5s topology checks never `dlopen`/`XOpenDisplay`/`XCloseDisplay`/`dlclose` on
/// the host main thread. Reopens once automatically if the X11 connection dropped.
fn with_display<T>(x11: &X11Fns, mut f: impl FnMut(*mut Display) -> Option<T>) -> Option<T> {
    static CONN: Mutex<Option<usize>> = Mutex::new(None);
    let mut guard = CONN.lock();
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
            let s = (actual_format == 8 && nitems > 0).then(|| {
                String::from_utf8_lossy(unsafe {
                    std::slice::from_raw_parts(prop, nitems as usize)
                })
                .into_owned()
            });
            unsafe { xfree(prop.cast()) };
            if s.is_some() {
                return s;
            }
        }
    }
    x11.rdb_string.and_then(|f| {
        let ptr = unsafe { f(dpy) };
        (!ptr.is_null()).then(|| {
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned()
        })
    })
}

pub fn x11_desktop_dpi() -> Option<u32> {
    let x11 = x11_fns()?;
    with_display(x11, |dpy| {
        let scr = unsafe { (x11.default_screen)(dpy) };
        let root = unsafe { (x11.root_win)(dpy, scr) };
        read_resource_manager(x11, dpy, root)
            .as_deref()
            .and_then(parse_xft_dpi)
    })
}

pub fn x11_root_size() -> Option<(u32, u32)> {
    let x11 = x11_fns()?;
    with_display(x11, |dpy| {
        let scr = unsafe { (x11.default_screen)(dpy) };
        if let Some(get_geom) = x11.get_geometry {
            let root = unsafe { (x11.root_win)(dpy, scr) };
            let (mut r, mut x, mut y, mut w, mut h, mut bw, mut depth) = (0, 0, 0, 0, 0, 0, 0);
            if unsafe {
                get_geom(
                    dpy, root, &mut r, &mut x, &mut y, &mut w, &mut h, &mut bw, &mut depth,
                )
            } != 0
                && w > 0
                && h > 0
            {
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
        let primary_out = xrr
            .get_primary
            .map(|f| unsafe { f(dpy, root) })
            .unwrap_or(0);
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
        let wl_scales = if super::in_gamescope() {
            Vec::new()
        } else {
            super::wayland_outputs::scale_map()
        };
        let (qt_scales, kwin_scales) = super::read_kde_scale_maps();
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
                            let ok = unsafe { get_tf(dpy, oi.crtc, &mut attrs) } != 0
                                && !attrs.is_null();
                            if ok {
                                let m = unsafe { &(*attrs).current_transform.matrix };
                                let s = super::xrr_transform_scale(m[0][0], m[1][1], m[2][2]);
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
                    unsafe { (xrr.free_crtc)(ci_ptr) };
                }
            }
            unsafe { (xrr.free_out)(oi_ptr) };
        }
        unsafe { (xrr.free_res)(res) };
        let out_list = super::filter_phantom_monitors(out_list);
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
