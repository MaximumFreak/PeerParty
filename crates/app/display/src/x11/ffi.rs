//! Raw `dlopen` bindings for libX11 and libXinerama, X11 event/attribute structs,
//! EWMH property helpers, and Xinerama monitor matching.

use peerparty_base::sync::Mutex;
use std::ffi::{c_char, c_int, c_long, c_short, c_uint, c_ulong, c_void};

use peerparty_rt::display::MonitorBounds;

pub(super) type XGetWindowPropertyFn = unsafe extern "C" fn(
    *mut Display,
    Window,
    Atom,
    c_long,
    c_long,
    c_int,
    Atom,
    *mut Atom,
    *mut c_int,
    *mut c_ulong,
    *mut c_ulong,
    *mut *mut u8,
) -> c_int;

pub(super) type Display = c_void;
pub(super) type Window = c_ulong;
pub(super) type Atom = c_ulong;
pub(super) type KeySym = c_ulong;
type Pixmap = c_ulong;
pub(super) type Cursor = c_ulong;

#[repr(C)]
pub(super) struct XColor {
    pixel: c_ulong,
    red: u16,
    green: u16,
    blue: u16,
    flags: c_char,
    pad: c_char,
}

/// The libX11 functions the window uses.
pub(super) struct X {
    pub(super) open: unsafe extern "C" fn(*const c_char) -> *mut Display,
    pub(super) close: unsafe extern "C" fn(*mut Display) -> c_int,
    pub(super) default_screen: unsafe extern "C" fn(*mut Display) -> c_int,
    pub(super) root: unsafe extern "C" fn(*mut Display, c_int) -> Window,
    pub(super) width: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
    pub(super) height: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
    pub(super) black: unsafe extern "C" fn(*mut Display, c_int) -> c_ulong,
    pub(super) create: unsafe extern "C" fn(
        *mut Display,
        Window,
        c_int,
        c_int,
        u32,
        u32,
        u32,
        c_ulong,
        c_ulong,
    ) -> Window,
    pub(super) move_resize:
        unsafe extern "C" fn(*mut Display, Window, c_int, c_int, u32, u32) -> c_int,
    pub(super) destroy: unsafe extern "C" fn(*mut Display, Window) -> c_int,
    pub(super) store_name: unsafe extern "C" fn(*mut Display, Window, *const c_char) -> c_int,
    pub(super) select_input: unsafe extern "C" fn(*mut Display, Window, c_long) -> c_int,
    pub(super) intern: unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> Atom,
    pub(super) set_protocols: unsafe extern "C" fn(*mut Display, Window, *mut Atom, c_int) -> c_int,
    pub(super) change_property: unsafe extern "C" fn(
        *mut Display,
        Window,
        Atom,
        Atom,
        c_int,
        c_int,
        *const u8,
        c_int,
    ) -> c_int,
    pub(super) map: unsafe extern "C" fn(*mut Display, Window) -> c_int,
    pub(super) raise_window: Option<unsafe extern "C" fn(*mut Display, Window) -> c_int>,
    pub(super) lower_window: Option<unsafe extern "C" fn(*mut Display, Window) -> c_int>,
    pub(super) iconify_window: Option<unsafe extern "C" fn(*mut Display, Window, c_int) -> c_int>,
    pub(super) set_input_focus:
        Option<unsafe extern "C" fn(*mut Display, Window, c_int, c_ulong) -> c_int>,
    pub(super) get_window_attributes:
        Option<unsafe extern "C" fn(*mut Display, Window, *mut XWindowAttributes) -> c_int>,
    pub(super) flush: unsafe extern "C" fn(*mut Display) -> c_int,
    pub(super) pending: unsafe extern "C" fn(*mut Display) -> c_int,
    pub(super) next_event: unsafe extern "C" fn(*mut Display, *mut [c_long; 24]) -> c_int,
    pub(super) lookup_keysym: Option<unsafe extern "C" fn(*mut [c_long; 24], c_int) -> KeySym>,
    pub(super) get_input_focus:
        Option<unsafe extern "C" fn(*mut Display, *mut Window, *mut c_int) -> c_int>,
    pub(super) query_tree: Option<
        unsafe extern "C" fn(
            *mut Display,
            Window,
            *mut Window,
            *mut Window,
            *mut *mut Window,
            *mut c_uint,
        ) -> c_int,
    >,
    pub(super) xfree: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    pub(super) set_error_handler: Option<
        unsafe extern "C" fn(
            Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>,
        ) -> *mut c_void,
    >,
    pub(super) create_bitmap_from_data:
        Option<unsafe extern "C" fn(*mut Display, Window, *const c_char, c_uint, c_uint) -> Pixmap>,
    pub(super) create_pixmap_cursor: Option<
        unsafe extern "C" fn(
            *mut Display,
            Pixmap,
            Pixmap,
            *mut XColor,
            *mut XColor,
            c_uint,
            c_uint,
        ) -> Cursor,
    >,
    pub(super) free_pixmap: Option<unsafe extern "C" fn(*mut Display, Pixmap) -> c_int>,
    pub(super) define_cursor: Option<unsafe extern "C" fn(*mut Display, Window, Cursor) -> c_int>,
    pub(super) undefine_cursor: Option<unsafe extern "C" fn(*mut Display, Window) -> c_int>,
    pub(super) free_cursor: Option<unsafe extern "C" fn(*mut Display, Cursor) -> c_int>,
    pub(super) send_event: Option<
        unsafe extern "C" fn(*mut Display, Window, c_int, c_long, *mut [c_long; 24]) -> c_int,
    >,
    pub(super) translate_coordinates: Option<
        unsafe extern "C" fn(
            *mut Display,
            Window,
            Window,
            c_int,
            c_int,
            *mut c_int,
            *mut c_int,
            *mut Window,
        ) -> c_int,
    >,
    pub(super) get_window_property: Option<XGetWindowPropertyFn>,
    pub(super) delete_property: Option<unsafe extern "C" fn(*mut Display, Window, Atom) -> c_int>,
    pub(super) connection_number: Option<unsafe extern "C" fn(*mut Display) -> c_int>,
    pub(super) warp_pointer: Option<
        unsafe extern "C" fn(
            *mut Display,
            Window,
            Window,
            c_int,
            c_int,
            c_uint,
            c_uint,
            c_int,
            c_int,
        ) -> c_int,
    >,
    _lib: Lib,
}

struct Lib(*mut c_void);

// SAFETY: `X` holds function pointers loaded from libX11 with XInitThreads called once.
unsafe impl Send for X {}
// SAFETY: `X` holds function pointers loaded from libX11 with XInitThreads called once.
unsafe impl Sync for X {}

/// Serializes one-shot helper X11 connections (`xwayland_focus_belongs_to_session`,
/// `demote_xwayland_game_windows`, `minimize_steam_windows`, `set_gamescope_app_focus`)
/// so concurrent multi-monitor Wayland threads never race `XOpenDisplay`/`XCloseDisplay`.
pub(super) static X11_HELPER_LOCK: Mutex<()> = Mutex::new(());
static X_LIB: std::sync::OnceLock<Option<X>> = std::sync::OnceLock::new();

impl X {
    pub(super) fn get() -> Option<&'static X> {
        X_LIB.get_or_init(Self::load).as_ref()
    }

    fn load() -> Option<X> {
        peerparty_rt::linux_display::init_x11_threads();
        let lib = [c"libX11.so.6", c"libX11.so"]
            .iter()
            .map(|n| {
                // SAFETY: `n` is a static NUL-terminated library name.
                unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) }
            })
            .find(|h| !h.is_null())?;
        let lib = Lib(lib);
        macro_rules! f {
            ($n:literal, $ty:ty) => {{
                // SAFETY: `lib.0` is a live `libX11` handle and `$n` is a NUL-terminated symbol.
                let p = unsafe { libc::dlsym(lib.0, $n.as_ptr()) };
                if p.is_null() {
                    return None;
                }
                // SAFETY: libX11 exports match the declared C ABI function pointer signatures.
                unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
            }};
        }
        macro_rules! opt {
            ($n:literal, $ty:ty) => {{
                // SAFETY: `lib.0` is a live `libX11` handle and `$n` is a NUL-terminated symbol.
                let p = unsafe { libc::dlsym(lib.0, $n.as_ptr()) };
                // SAFETY: libX11 exports match the declared C ABI function pointer signatures.
                (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, $ty>(p) })
            }};
        }
        Some(X {
            open: f!(
                c"XOpenDisplay",
                unsafe extern "C" fn(*const c_char) -> *mut Display
            ),
            close: f!(
                c"XCloseDisplay",
                unsafe extern "C" fn(*mut Display) -> c_int
            ),
            default_screen: f!(
                c"XDefaultScreen",
                unsafe extern "C" fn(*mut Display) -> c_int
            ),
            root: f!(
                c"XRootWindow",
                unsafe extern "C" fn(*mut Display, c_int) -> Window
            ),
            width: f!(
                c"XDisplayWidth",
                unsafe extern "C" fn(*mut Display, c_int) -> c_int
            ),
            height: f!(
                c"XDisplayHeight",
                unsafe extern "C" fn(*mut Display, c_int) -> c_int
            ),
            black: f!(
                c"XBlackPixel",
                unsafe extern "C" fn(*mut Display, c_int) -> c_ulong
            ),
            create: f!(
                c"XCreateSimpleWindow",
                unsafe extern "C" fn(
                    *mut Display,
                    Window,
                    c_int,
                    c_int,
                    u32,
                    u32,
                    u32,
                    c_ulong,
                    c_ulong,
                ) -> Window
            ),
            move_resize: f!(
                c"XMoveResizeWindow",
                unsafe extern "C" fn(*mut Display, Window, c_int, c_int, u32, u32) -> c_int
            ),
            destroy: f!(
                c"XDestroyWindow",
                unsafe extern "C" fn(*mut Display, Window) -> c_int
            ),
            store_name: f!(
                c"XStoreName",
                unsafe extern "C" fn(*mut Display, Window, *const c_char) -> c_int
            ),
            select_input: f!(
                c"XSelectInput",
                unsafe extern "C" fn(*mut Display, Window, c_long) -> c_int
            ),
            intern: f!(
                c"XInternAtom",
                unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> Atom
            ),
            set_protocols: f!(
                c"XSetWMProtocols",
                unsafe extern "C" fn(*mut Display, Window, *mut Atom, c_int) -> c_int
            ),
            change_property: f!(
                c"XChangeProperty",
                unsafe extern "C" fn(
                    *mut Display,
                    Window,
                    Atom,
                    Atom,
                    c_int,
                    c_int,
                    *const u8,
                    c_int,
                ) -> c_int
            ),
            map: f!(
                c"XMapWindow",
                unsafe extern "C" fn(*mut Display, Window) -> c_int
            ),
            raise_window: opt!(
                c"XRaiseWindow",
                unsafe extern "C" fn(*mut Display, Window) -> c_int
            ),
            lower_window: opt!(
                c"XLowerWindow",
                unsafe extern "C" fn(*mut Display, Window) -> c_int
            ),
            iconify_window: opt!(
                c"XIconifyWindow",
                unsafe extern "C" fn(*mut Display, Window, c_int) -> c_int
            ),
            set_input_focus: opt!(
                c"XSetInputFocus",
                unsafe extern "C" fn(*mut Display, Window, c_int, c_ulong) -> c_int
            ),
            get_window_attributes: opt!(
                c"XGetWindowAttributes",
                unsafe extern "C" fn(*mut Display, Window, *mut XWindowAttributes) -> c_int
            ),
            flush: f!(c"XFlush", unsafe extern "C" fn(*mut Display) -> c_int),
            pending: f!(c"XPending", unsafe extern "C" fn(*mut Display) -> c_int),
            next_event: f!(
                c"XNextEvent",
                unsafe extern "C" fn(*mut Display, *mut [c_long; 24]) -> c_int
            ),
            lookup_keysym: opt!(
                c"XLookupKeysym",
                unsafe extern "C" fn(*mut [c_long; 24], c_int) -> KeySym
            ),
            get_input_focus: opt!(
                c"XGetInputFocus",
                unsafe extern "C" fn(*mut Display, *mut Window, *mut c_int) -> c_int
            ),
            query_tree: opt!(
                c"XQueryTree",
                unsafe extern "C" fn(
                    *mut Display,
                    Window,
                    *mut Window,
                    *mut Window,
                    *mut *mut Window,
                    *mut c_uint,
                ) -> c_int
            ),
            xfree: opt!(c"XFree", unsafe extern "C" fn(*mut c_void) -> c_int),
            set_error_handler: opt!(
                c"XSetErrorHandler",
                unsafe extern "C" fn(
                    Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>,
                ) -> *mut c_void
            ),
            create_bitmap_from_data: opt!(
                c"XCreateBitmapFromData",
                unsafe extern "C" fn(*mut Display, Window, *const c_char, c_uint, c_uint) -> Pixmap
            ),
            create_pixmap_cursor: opt!(
                c"XCreatePixmapCursor",
                unsafe extern "C" fn(
                    *mut Display,
                    Pixmap,
                    Pixmap,
                    *mut XColor,
                    *mut XColor,
                    c_uint,
                    c_uint,
                ) -> Cursor
            ),
            free_pixmap: opt!(
                c"XFreePixmap",
                unsafe extern "C" fn(*mut Display, Pixmap) -> c_int
            ),
            define_cursor: opt!(
                c"XDefineCursor",
                unsafe extern "C" fn(*mut Display, Window, Cursor) -> c_int
            ),
            undefine_cursor: opt!(
                c"XUndefineCursor",
                unsafe extern "C" fn(*mut Display, Window) -> c_int
            ),
            free_cursor: opt!(
                c"XFreeCursor",
                unsafe extern "C" fn(*mut Display, Cursor) -> c_int
            ),
            send_event: opt!(
                c"XSendEvent",
                unsafe extern "C" fn(
                    *mut Display,
                    Window,
                    c_int,
                    c_long,
                    *mut [c_long; 24],
                ) -> c_int
            ),
            translate_coordinates: opt!(
                c"XTranslateCoordinates",
                unsafe extern "C" fn(
                    *mut Display,
                    Window,
                    Window,
                    c_int,
                    c_int,
                    *mut c_int,
                    *mut c_int,
                    *mut Window,
                ) -> c_int
            ),
            get_window_property: opt!(c"XGetWindowProperty", XGetWindowPropertyFn),
            delete_property: opt!(
                c"XDeleteProperty",
                unsafe extern "C" fn(*mut Display, Window, Atom) -> c_int
            ),
            connection_number: opt!(
                c"XConnectionNumber",
                unsafe extern "C" fn(*mut Display) -> c_int
            ),
            warp_pointer: opt!(
                c"XWarpPointer",
                unsafe extern "C" fn(
                    *mut Display,
                    Window,
                    Window,
                    c_int,
                    c_int,
                    c_uint,
                    c_uint,
                    c_int,
                    c_int,
                ) -> c_int
            ),
            _lib: lib,
        })
    }
}

pub(super) const NOTIFY_GRAB: c_int = 1;
pub(super) const NOTIFY_UNGRAB: c_int = 2;
pub(super) const NOTIFY_POINTER: c_int = 5;

/// Non-fatal Xlib error handler so querying transient foreign XIDs (e.g. closing popups
/// during `XQueryTree`) returns `0` cleanly instead of triggering libX11's `exit(1)`.
unsafe extern "C" fn ignore_x11_error(_dpy: *mut Display, _err: *mut c_void) -> c_int {
    0
}

pub(super) fn ensure_nonfatal_x11_errors(x: &X) {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        if let Some(set_handler) = x.set_error_handler {
            // SAFETY: Installs a process-wide non-fatal Xlib error handler returning 0.
            unsafe { set_handler(Some(ignore_x11_error)) };
        }
    });
}

/// Creates a 1x1 transparent X11 cursor so the native OS arrow can be hidden over this
/// compositor window while a software overlay cursor or controller-idle hide is active.
pub(super) fn create_blank_cursor(x: &X, dpy: *mut Display, win: Window) -> Cursor {
    let (Some(create_bmp), Some(create_cur), Some(free_pm)) = (
        x.create_bitmap_from_data,
        x.create_pixmap_cursor,
        x.free_pixmap,
    ) else {
        return 0;
    };
    let zero_bits: [c_char; 1] = [0];
    // SAFETY: `dpy` and `win` are valid X11 handles and `zero_bits` has 1 byte for a 1x1 bitmap.
    let pm = unsafe { create_bmp(dpy, win, zero_bits.as_ptr(), 1, 1) };
    if pm == 0 {
        return 0;
    }
    let mut color = XColor {
        pixel: 0,
        red: 0,
        green: 0,
        blue: 0,
        flags: 0,
        pad: 0,
    };
    // SAFETY: `dpy`, `pm`, and `color` pointers are valid for the cursor creation call.
    let cursor = unsafe { create_cur(dpy, pm, pm, &mut color, &mut color, 0, 0) };
    // SAFETY: `pm` is no longer needed after `XCreatePixmapCursor` and is freed once.
    unsafe { free_pm(dpy, pm) };
    cursor
}

/// Reads a 32-bit `CARDINAL`/`WINDOW` property from an X11 window (`AnyPropertyType = 0`),
/// preserving explicit `0` values (`Some(0)`) vs absent properties (`None`).
pub(super) fn read_cardinal_property_raw(
    x: &X,
    dpy: *mut Display,
    win: Window,
    prop_atom: Atom,
) -> Option<u32> {
    let (Some(get_prop), Some(xfree)) = (x.get_window_property, x.xfree) else {
        return None;
    };
    if win == 0 || prop_atom == 0 {
        return None;
    }
    let mut actual_type: Atom = 0;
    let mut actual_format: c_int = 0;
    let mut nitems: c_ulong = 0;
    let mut bytes_after: c_ulong = 0;
    let mut prop: *mut u8 = std::ptr::null_mut();
    // SAFETY: `dpy` is a valid X11 display and all out-pointers live for the call.
    let status = unsafe {
        get_prop(
            dpy,
            win,
            prop_atom,
            0,
            1,
            0,
            0,
            &mut actual_type,
            &mut actual_format,
            &mut nitems,
            &mut bytes_after,
            &mut prop,
        )
    };
    if status != 0 || prop.is_null() {
        return None;
    }
    let val = (actual_format == 32 && nitems >= 1).then(|| {
        // SAFETY: `XGetWindowProperty` returns `c_ulong`-aligned data for format 32 with `nitems >= 1`.
        unsafe { *(prop.cast::<c_ulong>()) as u32 }
    });
    // SAFETY: `prop` was allocated by `XGetWindowProperty` and is freed once via `XFree`.
    unsafe { xfree(prop.cast()) };
    val
}

/// Reads a non-zero 32-bit `CARDINAL` property from an X11 window (including root).
pub(super) fn read_cardinal_property(
    x: &X,
    dpy: *mut Display,
    win: Window,
    prop_atom: Atom,
) -> Option<u32> {
    read_cardinal_property_raw(x, dpy, win, prop_atom).filter(|&v| v != 0)
}

/// Returns true if an `ATOM[]` property on `win` contains `target`.
pub(super) fn window_has_atom(
    x: &X,
    dpy: *mut Display,
    win: Window,
    prop_atom: Atom,
    target: Atom,
) -> bool {
    let (Some(get_prop), Some(xfree)) = (x.get_window_property, x.xfree) else {
        return false;
    };
    if win == 0 || prop_atom == 0 || target == 0 {
        return false;
    }
    let mut offset: c_long = 0;
    const MAX_ATOM_OFFSET: c_long = 1024;
    loop {
        let mut actual_type: Atom = 0;
        let mut actual_format: c_int = 0;
        let mut nitems: c_ulong = 0;
        let mut bytes_after: c_ulong = 0;
        let mut prop: *mut u8 = std::ptr::null_mut();
        // SAFETY: `dpy` is a valid X11 display and all out-pointers live for the call.
        let status = unsafe {
            get_prop(
                dpy,
                win,
                prop_atom,
                offset,
                32,
                0,
                XA_ATOM,
                &mut actual_type,
                &mut actual_format,
                &mut nitems,
                &mut bytes_after,
                &mut prop,
            )
        };
        if status != 0 || prop.is_null() {
            return false;
        }
        let found = if actual_format == 32 && nitems > 0 {
            // SAFETY: Format 32 `ATOM[]` data holds `nitems` `Atom` (`c_ulong`) entries.
            let slice = unsafe { std::slice::from_raw_parts(prop.cast::<Atom>(), nitems as usize) };
            slice.contains(&target)
        } else {
            false
        };
        // SAFETY: `prop` was allocated by `XGetWindowProperty` and is freed once via `XFree`.
        unsafe { xfree(prop.cast()) };
        if found {
            return true;
        }
        if actual_format != 32 || bytes_after == 0 || nitems == 0 {
            return false;
        }
        offset = offset.saturating_add(nitems as c_long);
        if offset >= MAX_ATOM_OFFSET {
            return false;
        }
    }
}

/// Reads the `_NET_WM_PID` cardinal property from an X11 window, if present.
pub(super) fn window_net_wm_pid(
    x: &X,
    dpy: *mut Display,
    win: Window,
    net_wm_pid: Atom,
) -> Option<u32> {
    if win <= 1 {
        return None;
    }
    read_cardinal_property(x, dpy, win, net_wm_pid)
}

#[repr(C)]
pub(super) struct XFocusChangeEvent {
    pub(super) kind: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: *mut Display,
    pub(super) window: Window,
    pub(super) mode: c_int,
    pub(super) detail: c_int,
}

#[repr(C)]
pub(super) struct XConfigureEvent {
    pub(super) kind: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: *mut Display,
    pub(super) event: Window,
    pub(super) window: Window,
    pub(super) x: c_int,
    pub(super) y: c_int,
    pub(super) width: c_int,
    pub(super) height: c_int,
    pub(super) border_width: c_int,
    pub(super) above: Window,
    pub(super) override_redirect: c_int,
}

#[repr(C)]
pub(super) struct XButtonEvent {
    pub(super) kind: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: *mut Display,
    pub(super) window: Window,
    pub(super) root: Window,
    pub(super) subwindow: Window,
    pub(super) time: c_ulong,
    pub(super) x: c_int,
    pub(super) y: c_int,
    pub(super) x_root: c_int,
    pub(super) y_root: c_int,
    pub(super) state: c_uint,
    pub(super) button: c_uint,
    pub(super) same_screen: c_int,
}

#[repr(C)]
pub(super) struct XMotionEvent {
    pub(super) kind: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: *mut Display,
    pub(super) window: Window,
    pub(super) root: Window,
    pub(super) subwindow: Window,
    pub(super) time: c_ulong,
    pub(super) x: c_int,
    pub(super) y: c_int,
    pub(super) x_root: c_int,
    pub(super) y_root: c_int,
    pub(super) state: c_uint,
    pub(super) is_hint: c_char,
    pub(super) same_screen: c_int,
}

#[repr(C)]
pub(super) struct XClientMessageEvent {
    pub(super) kind: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: *mut Display,
    pub(super) window: Window,
    pub(super) message_type: Atom,
    pub(super) format: c_int,
    pub(super) data: [c_long; 5],
}

#[repr(C)]
pub(super) struct XVisibilityEvent {
    pub(super) kind: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: *mut Display,
    pub(super) window: Window,
    pub(super) state: c_int,
}

#[repr(C)]
pub(super) struct XMapEvent {
    pub(super) kind: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: *mut Display,
    pub(super) event: Window,
    pub(super) window: Window,
    pub(super) override_redirect: c_int,
}

#[repr(C)]
pub(super) struct XWindowAttributes {
    pub(super) x: c_int,
    pub(super) y: c_int,
    pub(super) width: c_int,
    pub(super) height: c_int,
    pub(super) border_width: c_int,
    pub(super) depth: c_int,
    pub(super) visual: *mut c_void,
    pub(super) root: Window,
    pub(super) class: c_int,
    pub(super) bit_gravity: c_int,
    pub(super) win_gravity: c_int,
    pub(super) backing_store: c_int,
    pub(super) backing_planes: c_ulong,
    pub(super) backing_pixel: c_ulong,
    pub(super) save_under: c_int,
    pub(super) colormap: c_ulong,
    pub(super) map_installed: c_int,
    pub(super) map_state: c_int,
    pub(super) all_event_masks: c_long,
    pub(super) your_event_mask: c_long,
    pub(super) do_not_propagate_mask: c_long,
    pub(super) override_redirect: c_int,
    pub(super) screen: *mut c_void,
}

pub(super) const IS_VIEWABLE: c_int = 2;

pub(super) const KEY_PRESS_MASK: c_long = 1 << 0;
pub(super) const KEY_RELEASE_MASK: c_long = 1 << 1;
pub(super) const BUTTON_PRESS_MASK: c_long = 1 << 2;
pub(super) const BUTTON_RELEASE_MASK: c_long = 1 << 3;
pub(super) const POINTER_MOTION_MASK: c_long = 1 << 6;
pub(super) const LEAVE_WINDOW_MASK: c_long = 1 << 5;
pub(super) const VISIBILITY_CHANGE_MASK: c_long = 1 << 16;
pub(super) const STRUCTURE_NOTIFY: c_long = 1 << 17;
pub(super) const SUBSTRUCTURE_NOTIFY_MASK: c_long = 1 << 19;
const SUBSTRUCTURE_REDIRECT_MASK: c_long = 1 << 20;
pub(super) const FOCUS_CHANGE_MASK: c_long = 1 << 21;

#[repr(C)]
struct XineramaScreenInfo {
    screen_number: c_int,
    x_org: c_short,
    y_org: c_short,
    width: c_short,
    height: c_short,
}

/// Finds the 0-based Xinerama screen index matching `target` (exact rectangle match first,
/// otherwise the screen with the largest positive overlap area). Returns `None` when fewer
/// than 2 screens are present or none overlap `target`.
pub(super) fn match_xinerama_monitor(
    screens: &[(i32, i32, u32, u32)],
    target: MonitorBounds,
) -> Option<usize> {
    if screens.len() < 2 || target.width == 0 || target.height == 0 {
        return None;
    }
    if let Some(idx) = screens.iter().position(|&(x, y, w, h)| {
        x == target.x && y == target.y && w == target.width && h == target.height
    }) {
        return Some(idx);
    }
    let tx1 = i64::from(target.x) + i64::from(target.width);
    let ty1 = i64::from(target.y) + i64::from(target.height);
    let mut best: Option<(usize, u64)> = None;
    for (idx, &(sx, sy, sw, sh)) in screens.iter().enumerate() {
        let ix0 = i64::from(target.x).max(i64::from(sx));
        let iy0 = i64::from(target.y).max(i64::from(sy));
        let ix1 = tx1.min(i64::from(sx) + i64::from(sw));
        let iy1 = ty1.min(i64::from(sy) + i64::from(sh));
        if ix1 > ix0 && iy1 > iy0 {
            let area = ((ix1 - ix0) as u64).saturating_mul((iy1 - iy0) as u64);
            if best.is_none_or(|(_, b)| area > b) {
                best = Some((idx, area));
            }
        }
    }
    best.map(|(idx, _)| idx)
}

struct XineramaFns {
    is_active: unsafe extern "C" fn(*mut Display) -> c_int,
    query_screens: unsafe extern "C" fn(*mut Display, *mut c_int) -> *mut XineramaScreenInfo,
}

fn xinerama_fns() -> Option<&'static XineramaFns> {
    static FNS: std::sync::OnceLock<Option<XineramaFns>> = std::sync::OnceLock::new();
    FNS.get_or_init(|| {
        let lib = [c"libXinerama.so.1", c"libXinerama.so"]
            .iter()
            .map(|n| {
                // SAFETY: `n` is a static NUL-terminated library name.
                unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) }
            })
            .find(|h| !h.is_null())?;
        // Intentionally keep libXinerama mapped for process lifetime: Xinerama* registers
        // an XextAddDisplay close_display hook on `dpy` that runs on `XCloseDisplay`.
        // SAFETY: `lib` is a live `libXinerama` handle and symbol names are NUL-terminated.
        let is_active_p = unsafe { libc::dlsym(lib, c"XineramaIsActive".as_ptr()) };
        // SAFETY: `lib` is a live `libXinerama` handle and symbol names are NUL-terminated.
        let query_p = unsafe { libc::dlsym(lib, c"XineramaQueryScreens".as_ptr()) };
        if is_active_p.is_null() || query_p.is_null() {
            return None;
        }
        // SAFETY: libXinerama exports match the declared C ABI function pointer signatures.
        let (is_active, query_screens) = unsafe {
            (
                std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut Display) -> c_int>(
                    is_active_p,
                ),
                std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut Display, *mut c_int) -> *mut XineramaScreenInfo,
                >(query_p),
            )
        };
        Some(XineramaFns {
            is_active,
            query_screens,
        })
    })
    .as_ref()
}

/// Queries `libXinerama` for the active Xinerama screen list and resolves the monitor index
/// corresponding to `target_bounds` for `_NET_WM_FULLSCREEN_MONITORS`.
pub(super) fn xinerama_monitor_index(
    x: &X,
    dpy: *mut Display,
    target: MonitorBounds,
) -> Option<usize> {
    let xfree = x.xfree?;
    let fns = xinerama_fns()?;
    // SAFETY: `dpy` is a valid open X11 display connection.
    let active = unsafe { (fns.is_active)(dpy) };
    if active == 0 {
        return None;
    }
    let mut count: c_int = 0;
    // SAFETY: `dpy` is valid and `count` is a valid out-pointer.
    let ptr = unsafe { (fns.query_screens)(dpy, &mut count) };
    if ptr.is_null() {
        return None;
    }
    if count <= 0 {
        // SAFETY: `ptr` was allocated by `XineramaQueryScreens` and is freed once via `XFree`.
        unsafe { xfree(ptr.cast()) };
        return None;
    }
    // SAFETY: `XineramaQueryScreens` returned `count` valid `XineramaScreenInfo` entries.
    let raw_screens = unsafe { std::slice::from_raw_parts(ptr, count as usize) };
    let screens: Vec<(i32, i32, u32, u32)> = raw_screens
        .iter()
        .map(|s| {
            (
                i32::from(s.x_org),
                i32::from(s.y_org),
                u32::try_from(s.width).unwrap_or(0),
                u32::try_from(s.height).unwrap_or(0),
            )
        })
        .collect();
    // SAFETY: `ptr` was allocated by `XineramaQueryScreens` and is freed once via `XFree`.
    unsafe { xfree(ptr.cast()) };
    match_xinerama_monitor(&screens, target)
}

/// Sends a 32-bit EWMH `ClientMessage` to the X11 root window for `win`.
pub(super) fn send_ewmh_client_message(
    x: &X,
    dpy: *mut Display,
    root: Window,
    win: Window,
    message_type: Atom,
    data: [c_long; 5],
) {
    let Some(send_event) = x.send_event else {
        return;
    };
    let mut raw = [0 as c_long; 24];
    // SAFETY: `raw` is 24 `c_long` words (matching `XEvent` size and alignment), and `dpy`/`root`
    // are valid X11 handles for the synchronous `XSendEvent` call.
    unsafe {
        std::ptr::write(
            raw.as_mut_ptr().cast::<XClientMessageEvent>(),
            XClientMessageEvent {
                kind: CLIENT_MESSAGE,
                serial: 0,
                send_event: 1,
                display: dpy,
                window: win,
                message_type,
                format: 32,
                data,
            },
        );
        send_event(
            dpy,
            root,
            0,
            SUBSTRUCTURE_NOTIFY_MASK | SUBSTRUCTURE_REDIRECT_MASK,
            &mut raw,
        );
    }
}

/// X11 `PropertyNotify` event type and root-window `PropertyChangeMask`.
pub(super) const PROPERTY_NOTIFY: c_int = 28;
pub(super) const PROPERTY_CHANGE_MASK: c_long = 1 << 22;

#[repr(C)]
pub(super) struct XPropertyEvent {
    pub(super) type_: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: *mut Display,
    pub(super) window: Window,
    pub(super) atom: Atom,
    pub(super) time: c_ulong,
    pub(super) state: c_int,
}

pub(super) const KEY_PRESS: c_int = 2;
pub(super) const KEY_RELEASE: c_int = 3;
pub(super) const BUTTON_PRESS: c_int = 4;
pub(super) const BUTTON_RELEASE: c_int = 5;
pub(super) const MOTION_NOTIFY: c_int = 6;
pub(super) const LEAVE_NOTIFY: c_int = 8;
pub(super) const FOCUS_IN: c_int = 9;
pub(super) const FOCUS_OUT: c_int = 10;
pub(super) const VISIBILITY_NOTIFY: c_int = 15;
pub(super) const VISIBILITY_UNOBSCURED: c_int = 0;
pub(super) const MAP_NOTIFY: c_int = 19;
pub(super) const CONFIGURE_NOTIFY: c_int = 22;
pub(super) const CLIENT_MESSAGE: c_int = 33;
pub(super) const XA_ATOM: Atom = 4;
pub(super) const XA_CARDINAL: Atom = 6;
pub(super) const XA_WM_NORMAL_HINTS: Atom = 40;
pub(super) const XA_WM_SIZE_HINTS: Atom = 41;
