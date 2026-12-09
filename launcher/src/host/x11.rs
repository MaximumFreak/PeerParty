//! The Linux session's window (compositor.rs): an X11 borderless/fullscreen window per
//! active monitor that draws its copies' frames itself via Vulkan (vkblit.rs), supporting
//! multi-monitor placement, Fit/Fill UV crops, Picture-in-Picture Z-order, RingHeader
//! frame pacing, alpha-composited Layout Studio overlays, and X11 keyboard/mouse events.
//!
//! Under Gamescope (SteamOS Game Mode) and Wayland desktops (KDE Plasma / GNOME), it runs
//! via XWayland cleanly alongside Proton games. libX11 and libvulkan are loaded dynamically
//! at run time.

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_short, c_uint, c_ulong, c_void};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, FLAG_HIDDEN};
use peerparty_protocol::input_shm::{MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2};
use peerparty_protocol::session::PaneRect;

use super::compositor::MonitorBounds;
use super::ring::{PixelFrames, RingBlock};
use super::vkblit::{BlitPane, Blitter, FRAMES, OverlayPixels, PRESENT_SRC, Pfn, UNDEFINED, vkfn};

type Display = c_void;
type Window = c_ulong;
type Atom = c_ulong;
type KeySym = c_ulong;
type Pixmap = c_ulong;
type Cursor = c_ulong;

#[repr(C)]
struct XColor {
    pixel: c_ulong,
    red: u16,
    green: u16,
    blue: u16,
    flags: c_char,
    pad: c_char,
}

/// The libX11 functions the window uses.
struct X {
    open: unsafe extern "C" fn(*const c_char) -> *mut Display,
    close: unsafe extern "C" fn(*mut Display) -> c_int,
    default_screen: unsafe extern "C" fn(*mut Display) -> c_int,
    root: unsafe extern "C" fn(*mut Display, c_int) -> Window,
    width: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
    height: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
    black: unsafe extern "C" fn(*mut Display, c_int) -> c_ulong,
    create: unsafe extern "C" fn(*mut Display, Window, c_int, c_int, u32, u32, u32, c_ulong, c_ulong) -> Window,
    move_resize: unsafe extern "C" fn(*mut Display, Window, c_int, c_int, u32, u32) -> c_int,
    destroy: unsafe extern "C" fn(*mut Display, Window) -> c_int,
    store_name: unsafe extern "C" fn(*mut Display, Window, *const c_char) -> c_int,
    select_input: unsafe extern "C" fn(*mut Display, Window, c_long) -> c_int,
    intern: unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> Atom,
    set_protocols: unsafe extern "C" fn(*mut Display, Window, *mut Atom, c_int) -> c_int,
    change_property: unsafe extern "C" fn(*mut Display, Window, Atom, Atom, c_int, c_int, *const u8, c_int) -> c_int,
    map: unsafe extern "C" fn(*mut Display, Window) -> c_int,
    raise_window: Option<unsafe extern "C" fn(*mut Display, Window) -> c_int>,
    lower_window: Option<unsafe extern "C" fn(*mut Display, Window) -> c_int>,
    iconify_window: Option<unsafe extern "C" fn(*mut Display, Window, c_int) -> c_int>,
    set_input_focus: Option<unsafe extern "C" fn(*mut Display, Window, c_int, c_ulong) -> c_int>,
    get_window_attributes: Option<unsafe extern "C" fn(*mut Display, Window, *mut XWindowAttributes) -> c_int>,
    flush: unsafe extern "C" fn(*mut Display) -> c_int,
    pending: unsafe extern "C" fn(*mut Display) -> c_int,
    next_event: unsafe extern "C" fn(*mut Display, *mut [c_long; 24]) -> c_int,
    lookup_keysym: Option<unsafe extern "C" fn(*mut [c_long; 24], c_int) -> KeySym>,
    get_input_focus: Option<unsafe extern "C" fn(*mut Display, *mut Window, *mut c_int) -> c_int>,
    query_tree: Option<unsafe extern "C" fn(*mut Display, Window, *mut Window, *mut Window, *mut *mut Window, *mut c_uint) -> c_int>,
    xfree: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    set_error_handler: Option<unsafe extern "C" fn(Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>) -> *mut c_void>,
    create_bitmap_from_data: Option<unsafe extern "C" fn(*mut Display, Window, *const c_char, c_uint, c_uint) -> Pixmap>,
    create_pixmap_cursor: Option<unsafe extern "C" fn(*mut Display, Pixmap, Pixmap, *mut XColor, *mut XColor, c_uint, c_uint) -> Cursor>,
    free_pixmap: Option<unsafe extern "C" fn(*mut Display, Pixmap) -> c_int>,
    define_cursor: Option<unsafe extern "C" fn(*mut Display, Window, Cursor) -> c_int>,
    undefine_cursor: Option<unsafe extern "C" fn(*mut Display, Window) -> c_int>,
    free_cursor: Option<unsafe extern "C" fn(*mut Display, Cursor) -> c_int>,
    send_event: Option<unsafe extern "C" fn(*mut Display, Window, c_int, c_long, *mut [c_long; 24]) -> c_int>,
    translate_coordinates: Option<unsafe extern "C" fn(*mut Display, Window, Window, c_int, c_int, *mut c_int, *mut c_int, *mut Window) -> c_int>,
    get_window_property: Option<
        unsafe extern "C" fn(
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
        ) -> c_int,
    >,
    delete_property: Option<unsafe extern "C" fn(*mut Display, Window, Atom) -> c_int>,
    connection_number: Option<unsafe extern "C" fn(*mut Display) -> c_int>,
    warp_pointer: Option<unsafe extern "C" fn(*mut Display, Window, Window, c_int, c_int, c_uint, c_uint, c_int, c_int) -> c_int>,
    _lib: Lib,
}

struct Lib(*mut c_void);

unsafe impl Send for X {}
unsafe impl Sync for X {}

/// Serializes one-shot helper X11 connections (`xwayland_focus_belongs_to_session`,
/// `demote_xwayland_game_windows`, `minimize_steam_windows`, `set_gamescope_launcher_focus`)
/// so concurrent multi-monitor Wayland threads never race `XOpenDisplay`/`XCloseDisplay`.
static X11_HELPER_LOCK: Mutex<()> = Mutex::new(());
static X_LIB: std::sync::OnceLock<Option<X>> = std::sync::OnceLock::new();

impl X {
    fn get() -> Option<&'static X> {
        X_LIB.get_or_init(Self::load).as_ref()
    }

    fn load() -> Option<X> {
        crate::backend::linux::display::init_x11_threads();
        let lib = [c"libX11.so.6", c"libX11.so"].iter().map(|n| unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) }).find(|h| !h.is_null())?;
        let lib = Lib(lib);
        macro_rules! f {
            ($n:literal) => {{
                let p = unsafe { libc::dlsym(lib.0, $n.as_ptr()) };
                if p.is_null() {
                    return None;
                }
                unsafe { std::mem::transmute::<*mut c_void, _>(p) }
            }};
        }
        let lookup_p = unsafe { libc::dlsym(lib.0, c"XLookupKeysym".as_ptr()) };
        let lookup_keysym = (!lookup_p.is_null()).then(|| unsafe { std::mem::transmute(lookup_p) });
        let focus_p = unsafe { libc::dlsym(lib.0, c"XGetInputFocus".as_ptr()) };
        let get_input_focus = (!focus_p.is_null()).then(|| unsafe { std::mem::transmute(focus_p) });
        let tree_p = unsafe { libc::dlsym(lib.0, c"XQueryTree".as_ptr()) };
        let query_tree = (!tree_p.is_null()).then(|| unsafe { std::mem::transmute(tree_p) });
        let free_p = unsafe { libc::dlsym(lib.0, c"XFree".as_ptr()) };
        let xfree = (!free_p.is_null()).then(|| unsafe { std::mem::transmute(free_p) });
        let err_p = unsafe { libc::dlsym(lib.0, c"XSetErrorHandler".as_ptr()) };
        let set_error_handler = (!err_p.is_null()).then(|| unsafe { std::mem::transmute(err_p) });
        let bmp_p = unsafe { libc::dlsym(lib.0, c"XCreateBitmapFromData".as_ptr()) };
        let create_bitmap_from_data = (!bmp_p.is_null()).then(|| unsafe { std::mem::transmute(bmp_p) });
        let pcur_p = unsafe { libc::dlsym(lib.0, c"XCreatePixmapCursor".as_ptr()) };
        let create_pixmap_cursor = (!pcur_p.is_null()).then(|| unsafe { std::mem::transmute(pcur_p) });
        let fpm_p = unsafe { libc::dlsym(lib.0, c"XFreePixmap".as_ptr()) };
        let free_pixmap = (!fpm_p.is_null()).then(|| unsafe { std::mem::transmute(fpm_p) });
        let dcur_p = unsafe { libc::dlsym(lib.0, c"XDefineCursor".as_ptr()) };
        let define_cursor = (!dcur_p.is_null()).then(|| unsafe { std::mem::transmute(dcur_p) });
        let ucur_p = unsafe { libc::dlsym(lib.0, c"XUndefineCursor".as_ptr()) };
        let undefine_cursor = (!ucur_p.is_null()).then(|| unsafe { std::mem::transmute(ucur_p) });
        let fcur_p = unsafe { libc::dlsym(lib.0, c"XFreeCursor".as_ptr()) };
        let free_cursor = (!fcur_p.is_null()).then(|| unsafe { std::mem::transmute(fcur_p) });
        let send_p = unsafe { libc::dlsym(lib.0, c"XSendEvent".as_ptr()) };
        let send_event = (!send_p.is_null()).then(|| unsafe { std::mem::transmute(send_p) });
        let trans_p = unsafe { libc::dlsym(lib.0, c"XTranslateCoordinates".as_ptr()) };
        let translate_coordinates = (!trans_p.is_null()).then(|| unsafe { std::mem::transmute(trans_p) });
        let gwp_p = unsafe { libc::dlsym(lib.0, c"XGetWindowProperty".as_ptr()) };
        let get_window_property = (!gwp_p.is_null()).then(|| unsafe { std::mem::transmute(gwp_p) });
        let del_p = unsafe { libc::dlsym(lib.0, c"XDeleteProperty".as_ptr()) };
        let delete_property = (!del_p.is_null()).then(|| unsafe { std::mem::transmute(del_p) });
        let conn_p = unsafe { libc::dlsym(lib.0, c"XConnectionNumber".as_ptr()) };
        let connection_number = (!conn_p.is_null()).then(|| unsafe { std::mem::transmute(conn_p) });
        let warp_p = unsafe { libc::dlsym(lib.0, c"XWarpPointer".as_ptr()) };
        let warp_pointer = (!warp_p.is_null()).then(|| unsafe { std::mem::transmute(warp_p) });
        let raise_p = unsafe { libc::dlsym(lib.0, c"XRaiseWindow".as_ptr()) };
        let raise_window = (!raise_p.is_null()).then(|| unsafe { std::mem::transmute(raise_p) });
        let lower_p = unsafe { libc::dlsym(lib.0, c"XLowerWindow".as_ptr()) };
        let lower_window = (!lower_p.is_null()).then(|| unsafe { std::mem::transmute(lower_p) });
        let iconify_p = unsafe { libc::dlsym(lib.0, c"XIconifyWindow".as_ptr()) };
        let iconify_window = (!iconify_p.is_null()).then(|| unsafe { std::mem::transmute(iconify_p) });
        let set_focus_p = unsafe { libc::dlsym(lib.0, c"XSetInputFocus".as_ptr()) };
        let set_input_focus = (!set_focus_p.is_null()).then(|| unsafe { std::mem::transmute(set_focus_p) });
        let attrs_p = unsafe { libc::dlsym(lib.0, c"XGetWindowAttributes".as_ptr()) };
        let get_window_attributes = (!attrs_p.is_null()).then(|| unsafe { std::mem::transmute(attrs_p) });
        Some(X {
            open: f!(c"XOpenDisplay"),
            close: f!(c"XCloseDisplay"),
            default_screen: f!(c"XDefaultScreen"),
            root: f!(c"XRootWindow"),
            width: f!(c"XDisplayWidth"),
            height: f!(c"XDisplayHeight"),
            black: f!(c"XBlackPixel"),
            create: f!(c"XCreateSimpleWindow"),
            move_resize: f!(c"XMoveResizeWindow"),
            destroy: f!(c"XDestroyWindow"),
            store_name: f!(c"XStoreName"),
            select_input: f!(c"XSelectInput"),
            intern: f!(c"XInternAtom"),
            set_protocols: f!(c"XSetWMProtocols"),
            change_property: f!(c"XChangeProperty"),
            map: f!(c"XMapWindow"),
            raise_window,
            lower_window,
            iconify_window,
            set_input_focus,
            get_window_attributes,
            flush: f!(c"XFlush"),
            pending: f!(c"XPending"),
            next_event: f!(c"XNextEvent"),
            lookup_keysym,
            get_input_focus,
            query_tree,
            xfree,
            set_error_handler,
            create_bitmap_from_data,
            create_pixmap_cursor,
            free_pixmap,
            define_cursor,
            undefine_cursor,
            free_cursor,
            send_event,
            translate_coordinates,
            get_window_property,
            delete_property,
            connection_number,
            warp_pointer,
            _lib: lib,
        })
    }
}

pub(super) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Active X11 compositor window IDs across monitors so `FOCUS_OUT` when switching focus
/// between two PeerParty compositor windows does not wipe held keys.
static PEER_XIDS: Mutex<Vec<Window>> = Mutex::new(Vec::new());
/// Number of active native Wayland compositor windows (so `peer_focused()` tracks Wayland
/// keyboard focus cleanly alongside X11 windows).
static WAYLAND_WINDOWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Per-monitor bitmask of native Wayland compositor surfaces currently holding
/// `wl_keyboard` focus so switching between Monitor 0 and Monitor 1 never drops focus.
static WAYLAND_FOCUSED_MASK: AtomicU64 = AtomicU64::new(0);
/// Serializes `PEER_FOCUSED` updates across Wayland monitor threads so a slow X11
/// roundtrip on Monitor 0's `Leave` cannot clobber a concurrent `Enter` on Monitor 1.
static WAYLAND_FOCUS_LOCK: Mutex<()> = Mutex::new(());
/// Active game instance PIDs belonging to this session so a newly mapped Proton/Wine game
/// window receiving X11 focus in Desktop Mode does not falsely mark PeerParty unfocused.
static SESSION_PIDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// Tracks whether any PeerParty compositor window currently holds input focus in
/// Desktop Mode (always treated as focused under Gamescope or with no open window).
static PEER_FOCUSED: AtomicBool = AtomicBool::new(true);

const IDLE_CURSOR_HIDE: Duration = Duration::from_millis(1500);

/// RAII guard tracking an active native Wayland compositor window.
pub(super) struct WaylandWindowGuard(usize);

impl WaylandWindowGuard {
    pub(super) fn register(monitor: usize) -> Self {
        WAYLAND_WINDOWS.fetch_add(1, Ordering::AcqRel);
        PEER_FOCUSED.store(true, Ordering::Release);
        Self(monitor)
    }
}

impl Drop for WaylandWindowGuard {
    fn drop(&mut self) {
        let bit = 1u64 << self.0.min(63);
        WAYLAND_FOCUSED_MASK.fetch_and(!bit, Ordering::AcqRel);
        let prev = WAYLAND_WINDOWS.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 && lock(&PEER_XIDS).is_empty() {
            WAYLAND_FOCUSED_MASK.store(0, Ordering::Release);
            PEER_FOCUSED.store(true, Ordering::Release);
            lock(&SESSION_PIDS).clear();
        }
    }
}

/// Checks whether the current XWayland input focus belongs to one of PeerParty's own
/// session game windows (e.g. a newly mapped Proton/Wine XWayland window that briefly
/// pulled KWin keyboard focus away from our native Wayland compositor).
fn xwayland_focus_belongs_to_session() -> bool {
    if std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty()) {
        return false;
    }
    let _guard = lock(&X11_HELPER_LOCK);
    let Some(x) = X::get() else { return false };
    let Some(get_focus) = x.get_input_focus else { return false };
    ensure_nonfatal_x11_errors(x);
    let dpy = unsafe { (x.open)(std::ptr::null()) };
    if dpy.is_null() {
        return false;
    }
    let mut focus_win: Window = 0;
    let mut revert: c_int = 0;
    unsafe { get_focus(dpy, &mut focus_win, &mut revert) };
    let net_wm_pid = unsafe { (x.intern)(dpy, c"_NET_WM_PID".as_ptr(), 0) };
    let wine_style = unsafe { (x.intern)(dpy, c"_WINE_HWND_STYLE".as_ptr(), 0) };
    let has_session = !lock(&SESSION_PIDS).is_empty();
    let belongs = focus_win > 1
        && (focus_belongs_to_peer(x, dpy, focus_win, net_wm_pid)
            || (has_session
                && window_net_wm_pid(x, dpy, focus_win, net_wm_pid).is_none()
                && read_cardinal_property_raw(x, dpy, focus_win, wine_style).is_some()));
    unsafe { (x.close)(dpy) };
    belongs
}

/// Returns whether any native Wayland compositor surface currently holds `wl_keyboard` focus.
pub(super) fn wayland_any_focused() -> bool {
    WAYLAND_FOCUSED_MASK.load(Ordering::Acquire) != 0
}

/// Updates Desktop Mode focus state from native Wayland `wl_keyboard::Enter` / `Leave` on
/// `monitor`. Returns the effective `peer_focused` state after the transition.
pub(super) fn set_wayland_focus(monitor: usize, entered: bool) -> bool {
    let bit = 1u64 << monitor.min(63);
    let prev_mask = if entered {
        WAYLAND_FOCUSED_MASK.fetch_or(bit, Ordering::AcqRel)
    } else {
        WAYLAND_FOCUSED_MASK.fetch_and(!bit, Ordering::AcqRel)
    };
    let initial_next_mask = super::wayland::wayland_focus_mask_update(prev_mask, monitor, entered);
    let (xw_session, couch) = if initial_next_mask == 0 && WAYLAND_WINDOWS.load(Ordering::Acquire) > 0 {
        let couch = crate::host::is_couch_session();
        let xw = xwayland_focus_belongs_to_session();
        if xw {
            demote_xwayland_game_windows();
        }
        (xw, couch)
    } else {
        (false, false)
    };
    // Re-read the live mask under lock after the blocking X11 check so a concurrent
    // `wl_keyboard::Enter` on another monitor can never be overwritten with `false`.
    let _focus_guard = lock(&WAYLAND_FOCUS_LOCK);
    let live_mask = WAYLAND_FOCUSED_MASK.load(Ordering::Acquire);
    let next_focused = super::wayland::wayland_effective_focus(live_mask, xw_session, couch);
    let prev_focused = PEER_FOCUSED.swap(next_focused, Ordering::AcqRel);
    drop(_focus_guard);
    if live_mask != prev_mask || next_focused != prev_focused {
        crate::launch::shell_note(&format!(
            "wayland: focus mon={monitor} entered={entered} mask={prev_mask:#x}->{live_mask:#x} xw_session={xw_session} couch={couch} peer_focused={prev_focused}->{next_focused}"
        ));
    }
    next_focused
}

/// Updates the active session game PIDs recognized as in-session foreground windows.
pub fn set_session_pids(pids: &[u32]) {
    let mut list = lock(&SESSION_PIDS);
    if list.as_slice() != pids {
        list.clear();
        list.extend_from_slice(pids);
    }
}

/// Whether a PeerParty compositor window currently holds input focus in Desktop Mode.
pub fn peer_focused() -> bool {
    if crate::backend::linux::display::in_gamescope()
        || (lock(&PEER_XIDS).is_empty() && WAYLAND_WINDOWS.load(Ordering::Acquire) == 0)
    {
        return true;
    }
    PEER_FOCUSED.load(Ordering::Acquire)
}

pub(super) fn should_hide_x11_cursor(hide: bool, idle_hide: bool, idle_elapsed: Duration) -> bool {
    hide || (idle_hide && idle_elapsed >= IDLE_CURSOR_HIDE)
}

struct PeerXidGuard(Window);

impl PeerXidGuard {
    fn register(win: Window) -> Self {
        if win != 0 {
            let mut list = lock(&PEER_XIDS);
            if !list.contains(&win) {
                list.push(win);
            }
            PEER_FOCUSED.store(true, Ordering::Release);
        }
        Self(win)
    }
}

impl Drop for PeerXidGuard {
    fn drop(&mut self) {
        if self.0 != 0 {
            let mut list = lock(&PEER_XIDS);
            list.retain(|&w| w != self.0);
            if list.is_empty() {
                PEER_FOCUSED.store(true, Ordering::Release);
                lock(&SESSION_PIDS).clear();
            }
        }
    }
}

fn is_peer_xid(win: Window) -> bool {
    win != 0 && lock(&PEER_XIDS).contains(&win)
}

const NOTIFY_GRAB: c_int = 1;
const NOTIFY_UNGRAB: c_int = 2;
const NOTIFY_POINTER: c_int = 5;

/// Non-fatal Xlib error handler so querying transient foreign XIDs (e.g. closing popups
/// during `XQueryTree`) returns `0` cleanly instead of triggering libX11's `exit(1)`.
unsafe extern "C" fn ignore_x11_error(_dpy: *mut Display, _err: *mut c_void) -> c_int {
    0
}

fn ensure_nonfatal_x11_errors(x: &X) {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        if let Some(set_handler) = x.set_error_handler {
            unsafe { set_handler(Some(ignore_x11_error)) };
        }
    });
}

/// Creates a 1x1 transparent X11 cursor so the native OS arrow can be hidden over this
/// compositor window while a software overlay cursor or controller-idle hide is active.
fn create_blank_cursor(x: &X, dpy: *mut Display, win: Window) -> Cursor {
    let (Some(create_bmp), Some(create_cur), Some(free_pm)) = (x.create_bitmap_from_data, x.create_pixmap_cursor, x.free_pixmap) else {
        return 0;
    };
    let zero_bits: [c_char; 1] = [0];
    let pm = unsafe { create_bmp(dpy, win, zero_bits.as_ptr(), 1, 1) };
    if pm == 0 {
        return 0;
    }
    let mut color = XColor { pixel: 0, red: 0, green: 0, blue: 0, flags: 0, pad: 0 };
    let cursor = unsafe { create_cur(dpy, pm, pm, &mut color, &mut color, 0, 0) };
    unsafe { free_pm(dpy, pm) };
    cursor
}

/// Returns true for transient X11 `FocusOut` modes (`NotifyGrab` / `NotifyUngrab`)
/// triggered by WM/compositor grabs that should not wipe held keys.
fn should_ignore_focus_out_mode(mode: c_int) -> bool {
    mode == NOTIFY_GRAB || mode == NOTIFY_UNGRAB
}

/// Returns true for X11 `FocusIn` events that do not represent a genuine keyboard focus
/// transition (`NotifyGrab` / `NotifyUngrab` / `NotifyPointer`), preventing hover or
/// transient WM grabs from falsely marking PeerParty as foreground in Desktop Mode.
fn should_ignore_focus_in(mode: c_int, detail: c_int) -> bool {
    mode == NOTIFY_GRAB || mode == NOTIFY_UNGRAB || detail == NOTIFY_POINTER
}

/// Parses the parent PID (`ppid`, field 4) from a Linux `/proc/<pid>/stat` line, handling
/// process names that contain spaces or parentheses.
fn parse_proc_ppid(stat: &str) -> Option<u32> {
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm.split_whitespace().nth(1)?.parse::<u32>().ok().filter(|&p| p > 0)
}

/// Returns true if `pid` matches `session_pids` directly or via up to 16 parent-process hops
/// (handling Steam Linux Runtime / Proton / Wine launcher -> game process trees).
fn pid_in_session_tree(pid: u32, session_pids: &[u32], mut read_ppid: impl FnMut(u32) -> Option<u32>) -> bool {
    if pid == 0 || session_pids.is_empty() {
        return false;
    }
    let mut cur = pid;
    for _ in 0..16 {
        if session_pids.contains(&cur) {
            return true;
        }
        let Some(ppid) = read_ppid(cur) else {
            return false;
        };
        if ppid <= 1 || ppid == cur {
            return false;
        }
        cur = ppid;
    }
    false
}

fn is_session_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let self_pid = std::process::id();
    if pid == self_pid {
        return true;
    }
    let mut pids = lock(&SESSION_PIDS).clone();
    if !pids.contains(&self_pid) {
        pids.push(self_pid);
    }
    pid_in_session_tree(pid, &pids, |p| {
        std::fs::read_to_string(format!("/proc/{p}/stat")).ok().as_deref().and_then(parse_proc_ppid)
    })
}

/// Reads a 32-bit `CARDINAL`/`WINDOW` property from an X11 window (`AnyPropertyType = 0`),
/// preserving explicit `0` values (`Some(0)`) vs absent properties (`None`).
fn read_cardinal_property_raw(x: &X, dpy: *mut Display, win: Window, prop_atom: Atom) -> Option<u32> {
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
    let val = (actual_format == 32 && nitems >= 1).then(|| unsafe { *(prop.cast::<c_ulong>()) as u32 });
    unsafe { xfree(prop.cast()) };
    val
}

/// Reads a non-zero 32-bit `CARDINAL` property from an X11 window (including root).
fn read_cardinal_property(x: &X, dpy: *mut Display, win: Window, prop_atom: Atom) -> Option<u32> {
    read_cardinal_property_raw(x, dpy, win, prop_atom).filter(|&v| v != 0)
}

/// Returns true if an `ATOM[]` property on `win` contains `target`.
fn window_has_atom(x: &X, dpy: *mut Display, win: Window, prop_atom: Atom, target: Atom) -> bool {
    let (Some(get_prop), Some(xfree)) = (x.get_window_property, x.xfree) else {
        return false;
    };
    if win == 0 || prop_atom == 0 || target == 0 {
        return false;
    }
    let mut actual_type: Atom = 0;
    let mut actual_format: c_int = 0;
    let mut nitems: c_ulong = 0;
    let mut bytes_after: c_ulong = 0;
    let mut prop: *mut u8 = std::ptr::null_mut();
    let status = unsafe {
        get_prop(
            dpy,
            win,
            prop_atom,
            0,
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
        let slice = unsafe { std::slice::from_raw_parts(prop.cast::<Atom>(), nitems as usize) };
        slice.contains(&target)
    } else {
        false
    };
    unsafe { xfree(prop.cast()) };
    found
}

/// Reads the `_NET_WM_PID` cardinal property from an X11 window, if present.
fn window_net_wm_pid(x: &X, dpy: *mut Display, win: Window, net_wm_pid: Atom) -> Option<u32> {
    if win <= 1 {
        return None;
    }
    read_cardinal_property(x, dpy, win, net_wm_pid)
}

fn window_belongs_to_peer_or_session(x: &X, dpy: *mut Display, win: Window, net_wm_pid: Atom) -> bool {
    is_peer_xid(win) || window_net_wm_pid(x, dpy, win, net_wm_pid).is_some_and(is_session_pid)
}

/// Resolves whether `focus_win` is a PeerParty compositor window, a child of one,
/// a WM-reparented frame (e.g. KWin in SteamOS Desktop Mode) containing one, or an active
/// session game window (so mapping a Proton/Wine copy does not kill overlays or `ShellUi`).
fn focus_belongs_to_peer(x: &X, dpy: *mut Display, focus_win: Window, net_wm_pid: Atom) -> bool {
    if focus_win <= 1 {
        return false;
    }
    if window_belongs_to_peer_or_session(x, dpy, focus_win, net_wm_pid) {
        return true;
    }
    let (Some(query_tree), Some(xfree)) = (x.query_tree, x.xfree) else {
        return false;
    };
    // Walk up ancestors (bounded) in case `focus_win` is an inner subwindow of a peer.
    let mut cur = focus_win;
    for _ in 0..8 {
        let mut root: Window = 0;
        let mut parent: Window = 0;
        let mut children: *mut Window = std::ptr::null_mut();
        let mut nchildren: c_uint = 0;
        let ok = unsafe { query_tree(dpy, cur, &mut root, &mut parent, &mut children, &mut nchildren) };
        if ok != 0 {
            if cur == focus_win && !children.is_null() && nchildren > 0 {
                // Check direct children in case `focus_win` is a WM frame reparenting a peer or game window.
                let slice = unsafe { std::slice::from_raw_parts(children, nchildren as usize) };
                if slice.iter().any(|&c| window_belongs_to_peer_or_session(x, dpy, c, net_wm_pid)) {
                    unsafe { xfree(children.cast()) };
                    return true;
                }
            }
            if !children.is_null() {
                unsafe { xfree(children.cast()) };
            }
        } else {
            break;
        }
        if parent == 0 || parent == root || parent == cur {
            break;
        }
        if window_belongs_to_peer_or_session(x, dpy, parent, net_wm_pid) {
            return true;
        }
        cur = parent;
    }
    false
}

#[repr(C)]
#[allow(dead_code)]
struct XFocusChangeEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    mode: c_int,
    detail: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XConfigureEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    event: Window,
    window: Window,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border_width: c_int,
    above: Window,
    override_redirect: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XButtonEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    root: Window,
    subwindow: Window,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    button: c_uint,
    same_screen: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XMotionEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    root: Window,
    subwindow: Window,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    is_hint: c_char,
    same_screen: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XClientMessageEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    message_type: Atom,
    format: c_int,
    data: [c_long; 5],
}

#[repr(C)]
#[allow(dead_code)]
struct XVisibilityEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    state: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XMapEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    event: Window,
    window: Window,
    override_redirect: c_int,
}

#[repr(C)]
#[allow(dead_code)]
struct XWindowAttributes {
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border_width: c_int,
    depth: c_int,
    visual: *mut c_void,
    root: Window,
    class: c_int,
    bit_gravity: c_int,
    win_gravity: c_int,
    backing_store: c_int,
    backing_planes: c_ulong,
    backing_pixel: c_ulong,
    save_under: c_int,
    colormap: c_ulong,
    map_installed: c_int,
    map_state: c_int,
    all_event_masks: c_long,
    your_event_mask: c_long,
    do_not_propagate_mask: c_long,
    override_redirect: c_int,
    screen: *mut c_void,
}

const IS_VIEWABLE: c_int = 2;

const KEY_PRESS_MASK: c_long = 1 << 0;
const KEY_RELEASE_MASK: c_long = 1 << 1;
const BUTTON_PRESS_MASK: c_long = 1 << 2;
const BUTTON_RELEASE_MASK: c_long = 1 << 3;
const POINTER_MOTION_MASK: c_long = 1 << 6;
const LEAVE_WINDOW_MASK: c_long = 1 << 5;
const VISIBILITY_CHANGE_MASK: c_long = 1 << 16;
const STRUCTURE_NOTIFY: c_long = 1 << 17;
const SUBSTRUCTURE_NOTIFY_MASK: c_long = 1 << 19;
const SUBSTRUCTURE_REDIRECT_MASK: c_long = 1 << 20;
const FOCUS_CHANGE_MASK: c_long = 1 << 21;

#[repr(C)]
#[allow(dead_code)]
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
fn match_xinerama_monitor(screens: &[(i32, i32, u32, u32)], target: MonitorBounds) -> Option<usize> {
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
            .map(|n| unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) })
            .find(|h| !h.is_null())?;
        // Intentionally keep libXinerama mapped for process lifetime: Xinerama* registers
        // an XextAddDisplay close_display hook on `dpy` that runs on `XCloseDisplay`.
        let is_active_p = unsafe { libc::dlsym(lib, c"XineramaIsActive".as_ptr()) };
        let query_p = unsafe { libc::dlsym(lib, c"XineramaQueryScreens".as_ptr()) };
        if is_active_p.is_null() || query_p.is_null() {
            return None;
        }
        Some(XineramaFns {
            is_active: unsafe { std::mem::transmute(is_active_p) },
            query_screens: unsafe { std::mem::transmute(query_p) },
        })
    })
    .as_ref()
}

/// Queries `libXinerama` for the active Xinerama screen list and resolves the monitor index
/// corresponding to `target_bounds` for `_NET_WM_FULLSCREEN_MONITORS`.
fn xinerama_monitor_index(x: &X, dpy: *mut Display, target: MonitorBounds) -> Option<usize> {
    let xfree = x.xfree?;
    let fns = xinerama_fns()?;
    if unsafe { (fns.is_active)(dpy) } == 0 {
        return None;
    }
    let mut count: c_int = 0;
    let ptr = unsafe { (fns.query_screens)(dpy, &mut count) };
    if ptr.is_null() {
        return None;
    }
    if count <= 0 {
        unsafe { xfree(ptr.cast()) };
        return None;
    }
    let screens: Vec<(i32, i32, u32, u32)> = unsafe { std::slice::from_raw_parts(ptr, count as usize) }
        .iter()
        .map(|s| (i32::from(s.x_org), i32::from(s.y_org), u32::try_from(s.width).unwrap_or(0), u32::try_from(s.height).unwrap_or(0)))
        .collect();
    unsafe { xfree(ptr.cast()) };
    match_xinerama_monitor(&screens, target)
}

/// Sends a 32-bit EWMH `ClientMessage` to the X11 root window for `win`.
fn send_ewmh_client_message(x: &X, dpy: *mut Display, root: Window, win: Window, message_type: Atom, data: [c_long; 5]) {
    let Some(send_event) = x.send_event else { return };
    let mut raw = [0 as c_long; 24];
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
        send_event(dpy, root, 0, SUBSTRUCTURE_NOTIFY_MASK | SUBSTRUCTURE_REDIRECT_MASK, &mut raw);
    }
}

/// Syncs `shared.bounds` and `shared.resized` to the realized Vulkan swapchain extent after
/// an `OUT_OF_DATE` or `SUBOPTIMAL` rebuild so `CompositorWindow::tick()` recalculates pane
/// and overlay dimensions without waiting for a separate `ConfigureNotify`.
pub(super) fn sync_swap_extent(shared: &Shared, size: (u32, u32)) -> bool {
    let mut bnd = lock(&shared.bounds);
    if bnd.width != size.0 || bnd.height != size.1 {
        bnd.width = size.0;
        bnd.height = size.1;
        drop(bnd);
        shared.resized.store(true, Ordering::Release);
        return true;
    }
    false
}

/// Syncs `shared.bounds.(x, y)` and flags `shared.resized` when the window's root-relative
/// origin changes (covering both synthetic ICCCM and unreparented XWayland `ConfigureNotify`).
fn update_bounds_origin(shared: &Shared, x: i32, y: i32) -> bool {
    let mut bnd = lock(&shared.bounds);
    if bnd.x != x || bnd.y != y {
        bnd.x = x;
        bnd.y = y;
        drop(bnd);
        shared.resized.store(true, Ordering::Release);
        return true;
    }
    false
}

/// Canonical Gamescope `STEAM_GAME` cardinal for Non-Steam shortcuts when no 32-bit
/// shortcut appid is present in the upper 32 bits of `SteamGameId`.
const GAMESCOPE_NON_STEAM_GAME_ID: u32 = 769;

/// Decodes the 32-bit `STEAM_GAME` X11 cardinal from `SteamAppId` / `SteamGameId`.
/// Handles normal 32-bit Steam AppIDs as well as 64-bit `CGameID` values for Non-Steam
/// shortcuts (`type == 2`, where the 32-bit shortcut AppID sits in the upper 32 bits
/// rather than the low 32 bits `0x0200_0000`).
fn gamescope_steam_game_id(steam_app_id: Option<&str>, steam_game_id: Option<&str>) -> Option<u32> {
    if let Some(app) = steam_app_id
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&a| a != 0)
    {
        return Some(app);
    }
    let id = steam_game_id
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&a| a != 0)?;
    let game_type = ((id >> 24) & 0xff) as u8;
    let low24 = (id & 0x00ff_ffff) as u32;
    let high32 = (id >> 32) as u32;
    if game_type == 2 {
        // k_EGameIDTypeShortcut: upper 32 bits hold the shortcut's crc32 | 0x80000000 appid.
        return Some(if high32 != 0 { high32 } else { GAMESCOPE_NON_STEAM_GAME_ID });
    }
    if id <= u64::from(u32::MAX) {
        return Some(id as u32);
    }
    if low24 != 0 {
        return Some(low24);
    }
    Some(GAMESCOPE_NON_STEAM_GAME_ID)
}

/// Resolves the `STEAM_GAME` X11 cardinal for the compositor window.
///
/// Under Gamescope (SteamOS Game Mode), prefers the live `GAMESCOPE_FOCUSED_APP` cardinal
/// read from the X11 root window so Gamescope unambiguously treats PeerParty's compositor
/// as the primary focused app window (never an `EXTERNAL_OVERLAY`), falling back to
/// `SteamAppId` / `SteamGameId` and finally `GAMESCOPE_NON_STEAM_GAME_ID` (`769`).
pub(super) fn resolve_gamescope_steam_game_id(
    focused_app: Option<u32>,
    steam_app_id: Option<&str>,
    steam_game_id: Option<&str>,
    in_gamescope: bool,
) -> Option<u32> {
    if in_gamescope {
        focused_app
            .filter(|&a| a != 0)
            .or_else(|| gamescope_steam_game_id(steam_app_id, steam_game_id))
            .or(Some(GAMESCOPE_NON_STEAM_GAME_ID))
    } else {
        gamescope_steam_game_id(steam_app_id, steam_game_id)
    }
}

/// Cached `STEAM_GAME` cardinal for the PeerParty launcher window captured before yielding
/// focus to a child session, so restoring focus after teardown cannot be clobbered by a
/// transient `GAMESCOPE_FOCUSED_APP` value.
static LAUNCHER_STEAM_GAME: AtomicU32 = AtomicU32::new(0);

/// Parses `PEERPARTY_LAUNCHER_PID` passed from the PeerParty UI launcher to child session
/// processes so the compositor only hands focus back to an explicit launcher parent.
fn parse_launcher_pid(raw: Option<&str>) -> Option<u32> {
    raw.and_then(|s| s.trim().parse::<u32>().ok()).filter(|&p| p > 1)
}

/// Returns the `STEAM_GAME` X11 cardinal for PeerParty's launcher window under Gamescope:
/// `0` while a child session owns the display (demoting the still-mapped launcher behind
/// the compositor or solo game without unmapping it), or the cached / resolved app ID when
/// active.
fn gamescope_launcher_steam_game_cardinal(
    active: bool,
    cached_app: u32,
    focused_app: Option<u32>,
    steam_app_id: Option<&str>,
    steam_game_id: Option<&str>,
) -> u32 {
    if !active {
        return 0;
    }
    if cached_app != 0 {
        return cached_app;
    }
    resolve_gamescope_steam_game_id(focused_app, steam_app_id, steam_game_id, true)
        .unwrap_or(GAMESCOPE_NON_STEAM_GAME_ID)
}

/// Updates `STEAM_GAME` and stacking/focus on every viewable normal top-level X11 window
/// owned by `target_pid` inside Gamescope. Used to yield focus from the launcher to a child
/// session without unmapping the launcher window (`active = false`), and to hand
/// `STEAM_GAME` + focus straight back to the launcher before the compositor closes or after
/// a solo game exits (`active = true`).
#[allow(clippy::too_many_arguments)]
unsafe fn set_gamescope_pid_window_focus(
    x: &X,
    dpy: *mut Display,
    root_win: Window,
    gs: &GamescopeAtoms,
    net_active_window: Atom,
    target_pid: u32,
    active: bool,
    app_id: u32,
) -> usize {
    if gs.steam_game == 0 || gs.net_wm_pid == 0 || target_pid <= 1 {
        return 0;
    }
    let (Some(query_tree), Some(xfree)) = (x.query_tree, x.xfree) else {
        return 0;
    };
    let mut root: Window = 0;
    let mut parent: Window = 0;
    let mut children: *mut Window = std::ptr::null_mut();
    let mut nchildren: c_uint = 0;
    if unsafe { query_tree(dpy, root_win, &mut root, &mut parent, &mut children, &mut nchildren) } == 0 {
        return 0;
    }
    let slice = if !children.is_null() && nchildren > 0 {
        unsafe { std::slice::from_raw_parts(children, nchildren as usize) }
    } else {
        &[]
    };
    let mut updated = 0usize;
    let val: c_ulong = if active { app_id as c_ulong } else { 0 };
    for &child in slice {
        if child == 0 || is_peer_xid(child) {
            continue;
        }
        if window_net_wm_pid(x, dpy, child, gs.net_wm_pid) != Some(target_pid) {
            continue;
        }
        let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
        let has_attrs = x.get_window_attributes.is_some_and(|f| unsafe { f(dpy, child, &mut attrs) != 0 });
        if !has_attrs || attrs.map_state != IS_VIEWABLE || attrs.override_redirect != 0 || attrs.width <= 1 || attrs.height <= 1 {
            continue;
        }
        unsafe {
            (x.change_property)(dpy, child, gs.steam_game, XA_CARDINAL, 32, 0, (&val as *const c_ulong).cast(), 1);
            if active {
                if let Some(raise) = x.raise_window {
                    raise(dpy, child);
                }
                if net_active_window != 0 {
                    send_ewmh_client_message(x, dpy, root_win, child, net_active_window, [1, 0, 0, 0, 0]);
                }
                if let Some(set_focus) = x.set_input_focus {
                    set_focus(dpy, child, 2, 0);
                }
            } else if let Some(lower) = x.lower_window {
                lower(dpy, child);
            }
        }
        eprintln!(
            "peerparty: gamescope: launcher focus {} (pid={target_pid} xid={child:#x} STEAM_GAME={val})",
            if active { "restored" } else { "yielded" }
        );
        updated += 1;
    }
    if !children.is_null() {
        unsafe { xfree(children.cast()) };
    }
    if updated > 0 {
        unsafe { (x.flush)(dpy) };
    }
    updated
}

/// Yields (`active = false`) or restores (`active = true`) Gamescope focus on the current
/// launcher process's X11 window without unmapping it. Keeping the launcher mapped avoids
/// Gamescope dropping back to Steam Gaming Mode (or winit/eframe stalling on an unmapped
/// root viewport) when a child session closes.
pub(crate) fn set_gamescope_launcher_focus(active: bool) -> usize {
    if !crate::backend::linux::display::in_gamescope() {
        return 0;
    }
    let _guard = lock(&X11_HELPER_LOCK);
    let Some(x) = X::get() else {
        return 0;
    };
    ensure_nonfatal_x11_errors(x);
    let dpy = unsafe { (x.open)(std::ptr::null()) };
    if dpy.is_null() {
        return 0;
    }
    let screen = unsafe { (x.default_screen)(dpy) };
    let root_win = unsafe { (x.root)(dpy, screen) };
    let gs = GamescopeAtoms::intern(&x, dpy);
    let net_active_window = unsafe { (x.intern)(dpy, c"_NET_ACTIVE_WINDOW".as_ptr(), 0) };
    let focused_app = read_cardinal_property(&x, dpy, root_win, gs.focused_app);
    let steam_app = std::env::var("SteamAppId").ok();
    let steam_game = std::env::var("SteamGameId").ok();
    if !active && LAUNCHER_STEAM_GAME.load(Ordering::Acquire) == 0 {
        let resolved = gamescope_launcher_steam_game_cardinal(
            true,
            0,
            focused_app,
            steam_app.as_deref(),
            steam_game.as_deref(),
        );
        LAUNCHER_STEAM_GAME.store(resolved, Ordering::Release);
    }
    let cached = LAUNCHER_STEAM_GAME.load(Ordering::Acquire);
    let app_id = gamescope_launcher_steam_game_cardinal(
        active,
        cached,
        focused_app,
        steam_app.as_deref(),
        steam_game.as_deref(),
    );
    let updated = unsafe {
        set_gamescope_pid_window_focus(&x, dpy, root_win, &gs, net_active_window, std::process::id(), active, app_id)
    };
    unsafe { (x.close)(dpy) };
    updated
}

/// X11 `PropertyNotify` event type and root-window `PropertyChangeMask`.
const PROPERTY_NOTIFY: c_int = 28;
const PROPERTY_CHANGE_MASK: c_long = 1 << 22;

#[repr(C)]
#[allow(dead_code)]
struct XPropertyEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    atom: Atom,
    time: c_ulong,
    state: c_int,
}

static GAMESCOPE_STEAM_OVERLAY: AtomicBool = AtomicBool::new(false);
static GAMESCOPE_OVERLAY_WATCHER: std::sync::Once = std::sync::Once::new();

/// Pure predicate: whether Gamescope's root focus properties indicate that Steam's system
/// UI (Steam button menu, Quick Access `...` menu, Steam OSK, or Steam Home/Library)
/// currently holds input focus over PeerParty.
///
/// Fails open (`false`) when `GAMESCOPE_FOCUSED_APP` is absent or zero so input is never
/// wedged on nested or non-Steam Gamescope setups.
pub(super) fn gamescope_steam_overlay_state(
    focused_app: Option<u32>,
    focused_app_gfx: Option<u32>,
    our_app_id: Option<u32>,
    focused_window_is_peer: bool,
) -> bool {
    let Some(app) = focused_app.filter(|&a| a != 0) else {
        return false;
    };
    if app != GAMESCOPE_NON_STEAM_GAME_ID {
        return false;
    }
    if our_app_id.is_some_and(|ours| ours != GAMESCOPE_NON_STEAM_GAME_ID) {
        return true;
    }
    if focused_window_is_peer {
        return false;
    }
    focused_app_gfx.is_some_and(|gfx| gfx != 0 && gfx != GAMESCOPE_NON_STEAM_GAME_ID)
}

/// Returns true under Gamescope (SteamOS Game Mode) while Steam's own UI (Steam menu,
/// Quick Access `...` menu, Steam OSK, or Steam Home) owns input focus. Lazily starts a
/// zero-CPU `PropertyNotify` watcher on Gamescope's control X11 root window (`:0`,
/// falling back to the current `DISPLAY`) on first call.
pub fn gamescope_steam_overlay_active() -> bool {
    if !crate::backend::linux::display::in_gamescope() {
        return false;
    }
    GAMESCOPE_OVERLAY_WATCHER.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("peerparty-gs-focus".into())
            .spawn(watch_gamescope_overlay);
    });
    GAMESCOPE_STEAM_OVERLAY.load(Ordering::Acquire)
}

fn watch_gamescope_overlay() {
    let Some(x) = X::get() else { return };
    ensure_nonfatal_x11_errors(x);
    let Some(conn_fn) = x.connection_number else { return };

    // In SteamOS Game Mode, Gamescope runs Steam on DISPLAY=:0 (where it publishes
    // GAMESCOPE_FOCUSED_APP / GAMESCOPE_FOCUSED_APP_GFX / GAMESCOPE_FOCUSED_WINDOW on the
    // root window) and games/non-Steam apps on DISPLAY=:1. Probe :0 first, then fall back
    // to the current DISPLAY for single-Xwayland Gamescope setups.
    let cur_display = std::env::var("DISPLAY").ok();
    let candidates: &[Option<&CStr>] = if cur_display.as_deref() != Some(":0") {
        &[Some(c":0"), None]
    } else {
        &[None]
    };

    let mut chosen: Option<(*mut Display, Window, Atom, Atom, Atom, bool, &'static str)> = None;
    for &cand in candidates {
        let ptr = cand.map_or(std::ptr::null(), CStr::as_ptr);
        let dpy = unsafe { (x.open)(ptr) };
        if dpy.is_null() {
            continue;
        }
        let screen = unsafe { (x.default_screen)(dpy) };
        let root = unsafe { (x.root)(dpy, screen) };
        let a = |n: &CStr| unsafe { (x.intern)(dpy, n.as_ptr(), 0) };
        let focused_app_atom = a(c"GAMESCOPE_FOCUSED_APP");
        let focused_gfx_atom = a(c"GAMESCOPE_FOCUSED_APP_GFX");
        let focused_win_atom = a(c"GAMESCOPE_FOCUSED_WINDOW");
        let focusable_apps_atom = a(c"GAMESCOPE_FOCUSABLE_APPS");
        let has_gs_props = read_cardinal_property_raw(x, dpy, root, focused_app_atom).is_some()
            || read_cardinal_property_raw(x, dpy, root, focused_gfx_atom).is_some()
            || read_cardinal_property_raw(x, dpy, root, focused_win_atom).is_some()
            || read_cardinal_property_raw(x, dpy, root, focusable_apps_atom).is_some();
        if has_gs_props {
            let is_default = cand.is_none();
            let label = if is_default { "DISPLAY" } else { ":0" };
            chosen = Some((dpy, root, focused_app_atom, focused_gfx_atom, focused_win_atom, is_default, label));
            break;
        }
        unsafe { (x.close)(dpy) };
    }

    let Some((dpy, root, focused_app_atom, focused_gfx_atom, focused_win_atom, is_default, label)) = chosen else {
        crate::launch::shell_note("gamescope: focus watcher found no GAMESCOPE_FOCUSED_APP root property");
        return;
    };

    let our_app_id = gamescope_steam_game_id(
        std::env::var("SteamAppId").ok().as_deref(),
        std::env::var("SteamGameId").ok().as_deref(),
    );

    let read_state = || -> (Option<u32>, Option<u32>, bool) {
        let f_app = read_cardinal_property_raw(x, dpy, root, focused_app_atom);
        let f_gfx = read_cardinal_property_raw(x, dpy, root, focused_gfx_atom);
        let f_win = read_cardinal_property_raw(x, dpy, root, focused_win_atom);
        let win_is_peer = is_default && f_win.is_some_and(|w| is_peer_xid(w as Window));
        let active = gamescope_steam_overlay_state(f_app, f_gfx, our_app_id, win_is_peer);
        (f_app, f_gfx, active)
    };

    unsafe {
        (x.select_input)(dpy, root, PROPERTY_CHANGE_MASK);
        (x.flush)(dpy);
    }

    let (init_app, init_gfx, mut last_active) = read_state();
    GAMESCOPE_STEAM_OVERLAY.store(last_active, Ordering::Release);
    crate::launch::shell_note(&format!(
        "gamescope: focus watcher attached (display={label} our_app={our_app_id:?} focused_app={init_app:?} focused_gfx={init_gfx:?} steam_overlay={last_active})"
    ));

    let fd = unsafe { conn_fn(dpy) };
    let mut ev: [c_long; 24] = [0; 24];
    loop {
        while unsafe { (x.pending)(dpy) } > 0 {
            unsafe { (x.next_event)(dpy, &mut ev) };
            let prop: &XPropertyEvent = unsafe { &*(&ev as *const [c_long; 24]).cast::<XPropertyEvent>() };
            if prop.type_ == PROPERTY_NOTIFY
                && (prop.atom == focused_app_atom || prop.atom == focused_gfx_atom || prop.atom == focused_win_atom)
            {
                let (f_app, f_gfx, active) = read_state();
                if active != last_active {
                    last_active = active;
                    GAMESCOPE_STEAM_OVERLAY.store(active, Ordering::Release);
                    crate::launch::shell_note(&format!(
                        "gamescope: focus changed (focused_app={f_app:?} focused_gfx={f_gfx:?} steam_overlay={active})"
                    ));
                }
            }
        }
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let rc = unsafe { libc::poll(&mut pfd, 1, 500) };
        if rc < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            break;
        }
    }
    GAMESCOPE_STEAM_OVERLAY.store(false, Ordering::Release);
    unsafe { (x.close)(dpy) };
}

/// Pushes viewable Proton/Wine XWayland child game windows below PeerParty's native
/// Wayland compositor windows on Plasma/GNOME Wayland (setting `_NET_WM_STATE_BELOW`,
/// `_NET_WM_STATE_SKIP_TASKBAR`, `_NET_WM_STATE_SKIP_PAGER`, and lowering them in X11
/// stacking) without iconifying them so DXVK/Vulkan swapchains keep presenting smoothly.
pub(super) fn demote_xwayland_game_windows() -> usize {
    if std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty()) {
        return 0;
    }
    let _guard = lock(&X11_HELPER_LOCK);
    let Some(x) = X::get() else {
        return 0;
    };
    ensure_nonfatal_x11_errors(x);
    let (Some(query_tree), Some(xfree)) = (x.query_tree, x.xfree) else {
        return 0;
    };
    let dpy = unsafe { (x.open)(std::ptr::null()) };
    if dpy.is_null() {
        return 0;
    }
    let screen = unsafe { (x.default_screen)(dpy) };
    let root_win = unsafe { (x.root)(dpy, screen) };
    let a = |name: &CStr| unsafe { (x.intern)(dpy, name.as_ptr(), 0) };
    let wine_style = a(c"_WINE_HWND_STYLE");
    let wine_exstyle = a(c"_WINE_HWND_EXSTYLE");
    let net_wm_pid = a(c"_NET_WM_PID");
    let net_wm_state = a(c"_NET_WM_STATE");
    let below = a(c"_NET_WM_STATE_BELOW");
    let skip_taskbar = a(c"_NET_WM_STATE_SKIP_TASKBAR");
    let skip_pager = a(c"_NET_WM_STATE_SKIP_PAGER");
    let mut root: Window = 0;
    let mut parent: Window = 0;
    let mut children: *mut Window = std::ptr::null_mut();
    let mut nchildren: c_uint = 0;
    let mut demoted = 0usize;
    if unsafe { query_tree(dpy, root_win, &mut root, &mut parent, &mut children, &mut nchildren) } != 0 {
        let self_pid = std::process::id();
        let slice = if children.is_null() {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(children, nchildren as usize) }
        };
        for &child in slice {
            if child == 0 || is_peer_xid(child) {
                continue;
            }
            let pid = window_net_wm_pid(&x, dpy, child, net_wm_pid);
            if pid == Some(self_pid) || pid.is_some_and(is_steam_process) {
                continue;
            }
            let has_wine = read_cardinal_property_raw(&x, dpy, child, wine_style).is_some()
                || read_cardinal_property_raw(&x, dpy, child, wine_exstyle).is_some();
            let is_session = pid.is_some_and(is_session_pid);
            if !has_wine && !is_session {
                continue;
            }
            let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
            let viewable = x.get_window_attributes.is_some_and(|f| unsafe { f(dpy, child, &mut attrs) != 0 })
                && attrs.map_state == IS_VIEWABLE
                && attrs.width > 1
                && attrs.height > 1;
            if !viewable {
                continue;
            }
            if net_wm_state != 0 {
                if below != 0 && skip_taskbar != 0 {
                    send_ewmh_client_message(&x, dpy, root_win, child, net_wm_state, [1, below as c_long, skip_taskbar as c_long, 1, 0]);
                } else if below != 0 {
                    send_ewmh_client_message(&x, dpy, root_win, child, net_wm_state, [1, below as c_long, 0, 1, 0]);
                } else if skip_taskbar != 0 {
                    send_ewmh_client_message(&x, dpy, root_win, child, net_wm_state, [1, skip_taskbar as c_long, 0, 1, 0]);
                }
                if skip_pager != 0 {
                    send_ewmh_client_message(&x, dpy, root_win, child, net_wm_state, [1, skip_pager as c_long, 0, 1, 0]);
                }
            }
            if let Some(lower) = x.lower_window {
                unsafe { lower(dpy, child) };
            }
            demoted += 1;
        }
        if !children.is_null() {
            unsafe { xfree(children.cast()) };
        }
    }
    if demoted > 0 {
        unsafe { (x.flush)(dpy) };
    }
    unsafe { (x.close)(dpy) };
    demoted
}

/// Iconifies and lowers any viewable Steam X11 windows during an automated SteamOS
/// appliance handoff so Steam's login/splash/library window never pops up over the
/// loading curtain or Monitor 0.
pub(crate) fn minimize_steam_windows() -> usize {
    if std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty()) {
        return 0;
    }
    let _guard = lock(&X11_HELPER_LOCK);
    let Some(x) = X::get() else {
        return 0;
    };
    ensure_nonfatal_x11_errors(x);
    let (Some(query_tree), Some(xfree)) = (x.query_tree, x.xfree) else {
        return 0;
    };
    let dpy = unsafe { (x.open)(std::ptr::null()) };
    if dpy.is_null() {
        return 0;
    }
    let screen = unsafe { (x.default_screen)(dpy) };
    let root_win = unsafe { (x.root)(dpy, screen) };
    let a = |name: &CStr| unsafe { (x.intern)(dpy, name.as_ptr(), 0) };
    let net_wm_pid = a(c"_NET_WM_PID");
    let net_wm_state = a(c"_NET_WM_STATE");
    let below = a(c"_NET_WM_STATE_BELOW");
    let skip_taskbar = a(c"_NET_WM_STATE_SKIP_TASKBAR");
    let mut root: Window = 0;
    let mut parent: Window = 0;
    let mut children: *mut Window = std::ptr::null_mut();
    let mut nchildren: c_uint = 0;
    let mut minimized = 0usize;
    if unsafe { query_tree(dpy, root_win, &mut root, &mut parent, &mut children, &mut nchildren) } != 0 {
        let slice = if children.is_null() {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(children, nchildren as usize) }
        };
        for &child in slice {
            if child == 0 || is_peer_xid(child) {
                continue;
            }
            let Some(pid) = window_net_wm_pid(&x, dpy, child, net_wm_pid) else {
                continue;
            };
            if !is_steam_process(pid) {
                continue;
            }
            let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
            let viewable = x.get_window_attributes.is_some_and(|f| unsafe { f(dpy, child, &mut attrs) != 0 })
                && attrs.map_state == IS_VIEWABLE
                && attrs.width > 1
                && attrs.height > 1;
            if !viewable {
                continue;
            }
            if net_wm_state != 0 && below != 0 && skip_taskbar != 0 {
                send_ewmh_client_message(&x, dpy, root_win, child, net_wm_state, [1, below as c_long, skip_taskbar as c_long, 1, 0]);
            }
            if let Some(lower) = x.lower_window {
                unsafe { lower(dpy, child) };
            }
            if let Some(iconify) = x.iconify_window {
                unsafe { iconify(dpy, child, screen) };
            }
            minimized += 1;
        }
        if !children.is_null() {
            unsafe { xfree(children.cast()) };
        }
    }
    if minimized > 0 {
        unsafe { (x.flush)(dpy) };
    }
    unsafe { (x.close)(dpy) };
    minimized
}

/// Whether replacing `old` with `new` should clear `FLAG_COMPOSITOR_LIVE` and stop reading
/// `old.ring`. Never detaches rings owned by another monitor (`old_preview`) or live host
/// rings temporarily hidden while previewing another monitor (`new_preview`).
pub(super) fn should_detach_old_ring(old_preview: bool, new_preview: bool, same_frames: bool, new_has_frames: bool) -> bool {
    !old_preview && !new_preview && !same_frames && !new_has_frames
}

const KEY_PRESS: c_int = 2;
const KEY_RELEASE: c_int = 3;
const BUTTON_PRESS: c_int = 4;
const BUTTON_RELEASE: c_int = 5;
const MOTION_NOTIFY: c_int = 6;
const LEAVE_NOTIFY: c_int = 8;
const FOCUS_IN: c_int = 9;
const FOCUS_OUT: c_int = 10;
const VISIBILITY_NOTIFY: c_int = 15;
const VISIBILITY_UNOBSCURED: c_int = 0;
const MAP_NOTIFY: c_int = 19;
const CONFIGURE_NOTIFY: c_int = 22;

struct GamescopeAtoms {
    steam_game: Atom,
    steam_overlay: Atom,
    steam_notification: Atom,
    steam_bigpicture: Atom,
    external_overlay: Atom,
    mangoapp: Atom,
    wine_hwnd_style: Atom,
    wine_hwnd_exstyle: Atom,
    net_wm_pid: Atom,
    net_wm_state: Atom,
    skip_taskbar: Atom,
    skip_pager: Atom,
    focused_app: Atom,
    focused_app_gfx: Atom,
    focused_window: Atom,
}

impl GamescopeAtoms {
    fn intern(x: &X, dpy: *mut Display) -> Self {
        let a = |n: &CStr| unsafe { (x.intern)(dpy, n.as_ptr(), 0) };
        Self {
            steam_game: a(c"STEAM_GAME"),
            steam_overlay: a(c"STEAM_OVERLAY"),
            steam_notification: a(c"STEAM_NOTIFICATION"),
            steam_bigpicture: a(c"STEAM_BIGPICTURE"),
            external_overlay: a(c"GAMESCOPE_EXTERNAL_OVERLAY"),
            mangoapp: a(c"GAMESCOPE_MANGOAPP_MSG_TYPE"),
            wine_hwnd_style: a(c"_WINE_HWND_STYLE"),
            wine_hwnd_exstyle: a(c"_WINE_HWND_EXSTYLE"),
            net_wm_pid: a(c"_NET_WM_PID"),
            net_wm_state: a(c"_NET_WM_STATE"),
            skip_taskbar: a(c"_NET_WM_STATE_SKIP_TASKBAR"),
            skip_pager: a(c"_NET_WM_STATE_SKIP_PAGER"),
            focused_app: a(c"GAMESCOPE_FOCUSED_APP"),
            focused_app_gfx: a(c"GAMESCOPE_FOCUSED_APP_GFX"),
            focused_window: a(c"GAMESCOPE_FOCUSED_WINDOW"),
        }
    }
}

/// Returns true if `pid` belongs to Steam / Gamescope system UI processes that PeerParty
/// must never demote.
fn is_steam_process(pid: u32) -> bool {
    let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) else {
        return false;
    };
    matches!(
        comm.trim(),
        "steam" | "steamwebhelper" | "vrwebhelper" | "gamescope" | "gamescope-wl" | "mangoapp"
    )
}

/// Pure predicate: whether a non-PeerParty X11 window inside Gamescope should have its
/// `STEAM_GAME` cardinal explicitly zeroed so `steamcompmgr` cannot promote it to
/// `overrideWindow` (via `win_is_override_redirect` or `win_maybe_a_dropdown` / `fake_override`)
/// or `focusWindow` above PeerParty's compositor and ShellUi.
///
/// Only targets currently `viewable` windows larger than 1x1: zeroing `STEAM_GAME` before
/// a window maps leaves `steamcompmgr`'s `map_win` keeping `GetAppIdFromPid(pid)` (because
/// `map_win` only overwrites `w->appID` when `STEAM_GAME != 0`), whereas a post-map
/// `XChangeProperty(STEAM_GAME = 0)` triggers `PropertyNotify` which unconditionally sets
/// `w->appID = 0`. When `force_rewrite` is true (`MAP_NOTIFY`, `pane_live`, `shell_open`),
/// rewrites `STEAM_GAME = 0` even if it already reads `Some(0)` so `PropertyNotify` is
/// guaranteed to arrive after `steamcompmgr` has processed `map_win`.
#[allow(clippy::too_many_arguments)]
fn should_demote_gamescope_window(
    is_peer: bool,
    is_steam_system: bool,
    is_steam_pid: bool,
    steam_game: Option<u32>,
    has_wine_hwnd_style: bool,
    is_session_child: bool,
    viewable: bool,
    width: i32,
    height: i32,
    force_rewrite: bool,
) -> bool {
    if is_peer || is_steam_system || is_steam_pid || !viewable || width <= 1 || height <= 1 {
        return false;
    }
    if steam_game == Some(0) && !force_rewrite {
        return false;
    }
    has_wine_hwnd_style || is_session_child || steam_game.is_none() || steam_game == Some(0)
}

/// Inspects a single X11 top-level window under Gamescope; if it is a viewable child game
/// window rather than PeerParty or Steam UI, zeroes `STEAM_GAME` (delivering a post-map
/// `PropertyNotify` that overrides Gamescope's `GetAppIdFromPid` inheritance) and lowers
/// it in X11 stacking order.
unsafe fn demote_gamescope_child_window(
    x: &X,
    dpy: *mut Display,
    child: Window,
    comp_win: Window,
    gs: &GamescopeAtoms,
    self_pid: u32,
    force_rewrite: bool,
) -> bool {
    if child == 0 || child == comp_win || is_peer_xid(child) || gs.steam_game == 0 {
        return false;
    }
    let pid = window_net_wm_pid(x, dpy, child, gs.net_wm_pid);
    if pid == Some(self_pid) {
        return false;
    }
    let is_steam_system = read_cardinal_property(x, dpy, child, gs.steam_overlay).is_some()
        || read_cardinal_property(x, dpy, child, gs.steam_notification).is_some()
        || read_cardinal_property(x, dpy, child, gs.steam_bigpicture).is_some()
        || read_cardinal_property(x, dpy, child, gs.external_overlay).is_some()
        || read_cardinal_property(x, dpy, child, gs.mangoapp).is_some();
    let is_steam_pid = pid.is_some_and(is_steam_process);
    let steam_game = read_cardinal_property_raw(x, dpy, child, gs.steam_game);
    let has_wine = read_cardinal_property_raw(x, dpy, child, gs.wine_hwnd_style).is_some()
        || read_cardinal_property_raw(x, dpy, child, gs.wine_hwnd_exstyle).is_some();
    let is_session_child = pid.is_some_and(is_session_pid);
    let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
    let has_attrs = x.get_window_attributes.is_some_and(|f| unsafe { f(dpy, child, &mut attrs) != 0 });
    let viewable = has_attrs && attrs.map_state == IS_VIEWABLE;
    let (w, h) = if has_attrs { (attrs.width, attrs.height) } else { (0, 0) };
    if !should_demote_gamescope_window(
        false,
        is_steam_system,
        is_steam_pid,
        steam_game,
        has_wine,
        is_session_child,
        viewable,
        w,
        h,
        force_rewrite,
    ) {
        return false;
    }
    let zero: c_ulong = 0;
    unsafe {
        (x.change_property)(dpy, child, gs.steam_game, XA_CARDINAL, 32, 0, (&zero as *const c_ulong).cast(), 1);
        if let Some(lower) = x.lower_window {
            lower(dpy, child);
        }
    }
    crate::launch::shell_note(&format!(
        "gamescope: demoted child xid={child:#x} ({w}x{h}@{},{} or={} wine={} pid={pid:?} steam_game={steam_game:?}->0 force={})",
        if has_attrs { attrs.x } else { 0 },
        if has_attrs { attrs.y } else { 0 },
        if has_attrs { attrs.override_redirect } else { -1 },
        u8::from(has_wine),
        u8::from(force_rewrite),
    ));
    true
}

/// Sweeps Gamescope's X11 root children to zero `STEAM_GAME` on viewable child game
/// windows and, when `dump_reason` is `Some`, logs a compact snapshot of Gamescope's
/// focus properties and viewable top-level X11 windows to the shell log for diagnostics.
#[allow(clippy::too_many_arguments)]
unsafe fn sweep_gamescope_windows(
    x: &X,
    dpy: *mut Display,
    root_win: Window,
    comp_win: Window,
    gs: &GamescopeAtoms,
    self_pid: u32,
    force_rewrite: bool,
    dump_reason: Option<&str>,
) {
    let (Some(query_tree), Some(xfree)) = (x.query_tree, x.xfree) else {
        return;
    };
    let mut root: Window = 0;
    let mut parent: Window = 0;
    let mut children: *mut Window = std::ptr::null_mut();
    let mut nchildren: c_uint = 0;
    if unsafe { query_tree(dpy, root_win, &mut root, &mut parent, &mut children, &mut nchildren) } == 0 {
        return;
    }
    let slice = if !children.is_null() && nchildren > 0 {
        unsafe { std::slice::from_raw_parts(children, nchildren as usize) }
    } else {
        &[]
    };
    let mut demoted_any = false;
    for &child in slice {
        if unsafe { demote_gamescope_child_window(x, dpy, child, comp_win, gs, self_pid, force_rewrite) } {
            demoted_any = true;
        }
    }
    if demoted_any {
        unsafe { (x.flush)(dpy) };
    }
    if let Some(reason) = dump_reason {
        let f_app = read_cardinal_property_raw(x, dpy, root_win, gs.focused_app);
        let f_gfx = read_cardinal_property_raw(x, dpy, root_win, gs.focused_app_gfx);
        let f_win = read_cardinal_property_raw(x, dpy, root_win, gs.focused_window);
        let mut x_focus: Window = 0;
        let mut revert: c_int = 0;
        if let Some(get_focus) = x.get_input_focus {
            unsafe { get_focus(dpy, &mut x_focus, &mut revert) };
        }
        let mut items = Vec::new();
        for &child in slice {
            let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
            let ok = x.get_window_attributes.is_some_and(|f| unsafe { f(dpy, child, &mut attrs) != 0 });
            if !ok || attrs.map_state != IS_VIEWABLE {
                continue;
            }
            if items.len() >= 12 {
                items.push("...".to_string());
                break;
            }
            let pid = window_net_wm_pid(x, dpy, child, gs.net_wm_pid);
            let app = read_cardinal_property_raw(x, dpy, child, gs.steam_game);
            let wine = read_cardinal_property_raw(x, dpy, child, gs.wine_hwnd_style).is_some()
                || read_cardinal_property_raw(x, dpy, child, gs.wine_hwnd_exstyle).is_some();
            let skip = window_has_atom(x, dpy, child, gs.net_wm_state, gs.skip_taskbar)
                || window_has_atom(x, dpy, child, gs.net_wm_state, gs.skip_pager);
            let tag = if child == comp_win {
                "comp"
            } else if is_peer_xid(child) || pid == Some(self_pid) {
                "peer"
            } else if wine {
                "wine"
            } else {
                "win"
            };
            items.push(format!(
                "{tag}({child:#x} {}x{}@{},{} or={} app={app:?} skip={} pid={pid:?})",
                attrs.width,
                attrs.height,
                attrs.x,
                attrs.y,
                attrs.override_redirect,
                u8::from(skip),
            ));
        }
        crate::launch::shell_note(&format!(
            "gamescope[{reason}]: focus_app={f_app:?} focus_gfx={f_gfx:?} focus_win={f_win:#x?} x_focus={x_focus:#x} tree=[{}]",
            items.join(", "),
        ));
    }
    if !children.is_null() {
        unsafe { xfree(children.cast()) };
    }
}

/// Whether the compositor window should reclaim top X11 stacking when obscured by a
/// newly mapped game window (or when a pane comes live / ShellUi opens).
///
/// Under Gamescope (`in_gs`), Steam's own menus live on a separate Wayland overlay plane,
/// so any X11 window obscuring the compositor is a child Proton/Wine game window. On
/// Desktop Mode (`!in_gs`), only reclaim while an overlay is open or PeerParty is focused
/// so Alt-Tab to unrelated desktop apps stays unobstructed.
fn should_reclaim_stacking(in_gs: bool, overlay_open: bool, peer_focused: bool) -> bool {
    in_gs || overlay_open || peer_focused
}

/// True if any pane slot transitioned from not-live to live (a newly mapped game window
/// just delivered its first frame and may have stacked above the compositor in X11).
fn pane_became_live(prev: &[bool], now: &[bool]) -> bool {
    now.iter().enumerate().any(|(i, &live)| live && !prev.get(i).copied().unwrap_or(false))
}

/// Raises PeerParty's compositor window above child Proton/Wine game windows and, when
/// `reclaim_focus` is true (Gamescope or ShellUi/overlay open), requests active X11 focus.
unsafe fn raise_compositor_window(
    x: &X,
    dpy: *mut Display,
    root_win: Window,
    win: Window,
    net_active_window: Atom,
    net_wm_state: Atom,
    above: Atom,
    in_gs: bool,
    reclaim_focus: bool,
) {
    if in_gs && above != 0 {
        unsafe { send_ewmh_client_message(x, dpy, root_win, win, net_wm_state, [1, above as c_long, 0, 1, 0]) };
    }
    if let Some(raise) = x.raise_window {
        unsafe { raise(dpy, win) };
    }
    if reclaim_focus {
        if net_active_window != 0 {
            unsafe { send_ewmh_client_message(x, dpy, root_win, win, net_active_window, [1, 0, 0, 0, 0]) };
        }
        if let Some(set_focus) = x.set_input_focus {
            // RevertToParent (2), CurrentTime (0).
            unsafe { set_focus(dpy, win, 2, 0) };
        }
    }
    unsafe { (x.flush)(dpy) };
}
const CLIENT_MESSAGE: c_int = 33;
const XA_ATOM: Atom = 4;
const XA_CARDINAL: Atom = 6;
const XA_WM_NORMAL_HINTS: Atom = 40;
const XA_WM_SIZE_HINTS: Atom = 41;

/// Queued X11 keyboard/mouse input forwarded from any monitor's compositor window to the
/// focused game pane (click-to-focus on all setups + X11 fallback KBM routing when evdev
/// keyboards/mice are unreadable).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForwardedInput {
    Key { monitor: usize, vk: u8, down: bool },
    MouseMove { monitor: usize, cx: i32, cy: i32, dx: i32, dy: i32 },
    MouseButton { monitor: usize, cx: i32, cy: i32, bit: u32, down: bool },
    MouseWheel { monitor: usize, cx: i32, cy: i32, delta: i32 },
    ReleaseAll,
}

static FORWARDED: Mutex<Vec<ForwardedInput>> = Mutex::new(Vec::new());

pub(super) fn push_forwarded(ev: ForwardedInput) {
    let mut q = lock(&FORWARDED);
    if let ForwardedInput::MouseMove { monitor, cx, cy, dx, dy } = ev
        && let Some(ForwardedInput::MouseMove {
            monitor: pm,
            cx: pcx,
            cy: pcy,
            dx: pdx,
            dy: pdy,
        }) = q.last_mut()
        && *pm == monitor
    {
        *pcx = cx;
        *pcy = cy;
        *pdx = pdx.saturating_add(dx);
        *pdy = pdy.saturating_add(dy);
        return;
    }
    if q.len() < 1024 {
        q.push(ev);
    }
}

/// Drains queued X11 game input events across all monitor compositor windows.
pub fn drain_input() -> Vec<ForwardedInput> {
    std::mem::take(&mut *lock(&FORWARDED))
}

/// Discards queued X11 game input events belonging to `mon` (or all monitors when `None`),
/// preserving unblocked monitors' queued fallback input while UI capture is active elsewhere.
pub fn discard_input_for_monitor(mon: Option<usize>) {
    let mut q = lock(&FORWARDED);
    match mon {
        None => q.clear(),
        Some(target) => q.retain(|ev| match *ev {
            ForwardedInput::Key { monitor, .. }
            | ForwardedInput::MouseMove { monitor, .. }
            | ForwardedInput::MouseButton { monitor, .. }
            | ForwardedInput::MouseWheel { monitor, .. } => monitor != target,
            ForwardedInput::ReleaseAll => true,
        }),
    }
}

/// Translates an X11 keysym to a Windows Virtual-Key code (`VK_*`) understood by `host/mod.rs`,
/// `layout_studio.rs`, and `InputBlock` SHM.
fn keysym_to_vk(sym: KeySym) -> Option<u32> {
    let s = sym as u32;
    Some(match s {
        0xFF1B => 0x1B, // Escape
        0xFF09 | 0xFE20 => 0x09, // Tab / ISO_Left_Tab (Shift+Tab)
        0xFF08 => 0x08, // BackSpace
        0xFF0D | 0xFF8D => 0x0D, // Return / KP_Enter
        0x0020 => 0x20, // Space
        0xFF63 => 0x2D, // Insert
        0xFFFF => 0x2E, // Delete
        0xFF50 => 0x24, // Home
        0xFF57 => 0x23, // End
        0xFF51 => 0x25, // Left
        0xFF52 => 0x26, // Up
        0xFF53 => 0x27, // Right
        0xFF54 => 0x28, // Down
        0xFF55 => 0x21, // Page_Up
        0xFF56 => 0x22, // Page_Down
        0xFFE1 => 0xA0, // Shift_L
        0xFFE2 => 0xA1, // Shift_R
        0xFFE3 => 0xA2, // Control_L
        0xFFE4 => 0xA3, // Control_R
        0xFFE9 => 0xA4, // Alt_L
        0xFFEA => 0xA5, // Alt_R
        0xFFEB => 0x5B, // Super_L
        0xFFEC => 0x5C, // Super_R
        0xFFE5 => 0x14, // Caps_Lock
        0xFF7F => 0x90, // Num_Lock
        0xFF14 => 0x91, // Scroll_Lock
        0xFF13 => 0x13, // Pause
        0xFFBE..=0xFFC9 => 0x70 + (s - 0xFFBE), // F1..F12
        0x0030..=0x0039 => s, // '0'..'9'
        0x0021 => 0x31, // '!' -> '1'
        0x0040 => 0x32, // '@' -> '2'
        0x0023 => 0x33, // '#' -> '3'
        0x0024 => 0x34, // '$' -> '4'
        0x0025 => 0x35, // '%' -> '5'
        0x005E => 0x36, // '^' -> '6'
        0x0026 => 0x37, // '&' -> '7'
        0x002A => 0x38, // '*' -> '8'
        0x0028 => 0x39, // '(' -> '9'
        0x0029 => 0x30, // ')' -> '0'
        0xFFB0..=0xFFB9 => 0x60 + (s - 0xFFB0), // KP_0..KP_9
        0xFFAA => 0x6A, // KP_Multiply
        0xFFAB => 0x6B, // KP_Add
        0xFFAD => 0x6D, // KP_Subtract
        0xFFAE => 0x6E, // KP_Decimal
        0xFFAF => 0x6F, // KP_Divide
        0x0041..=0x005A => s, // 'A'..'Z'
        0x0061..=0x007A => s - 0x20, // 'a'..'z' -> 'A'..'Z'
        0x002C | 0x003C => 0xBC, // ',' / '<' (VK_OEM_COMMA)
        0x002D | 0x005F => 0xBD, // '-' / '_' (VK_OEM_MINUS)
        0x002E | 0x003E => 0xBE, // '.' / '>' (VK_OEM_PERIOD)
        0x002F | 0x003F => 0xBF, // '/' / '?' (VK_OEM_2)
        0x003B | 0x003A => 0xBA, // ';' / ':' (VK_OEM_1)
        0x003D | 0x002B => 0xBB, // '=' / '+' (VK_OEM_PLUS)
        0x0027 | 0x0022 => 0xDE, // '\'' / '"' (VK_OEM_7)
        0x005B | 0x007B => 0xDB, // '[' / '{'
        0x005D | 0x007D => 0xDD, // ']' / '}'
        0x005C | 0x007C => 0xDC, // '\\' / '|' (VK_OEM_5)
        0x0060 | 0x007E => 0xC0, // '`' / '~' (VK_OEM_3)
        _ => return None,
    })
}

/// A pane the window draws: where, its UV crop, Z-order, clockwise 90° rotation, and the copy's frames and ring.
#[derive(Clone)]
pub(super) struct Want {
    pub(super) dest: PaneRect,
    pub(super) uv: [f32; 4],
    pub(super) z: u8,
    pub(super) rotation: u8,
    pub(super) ring: Option<Arc<RingBlock>>,
    pub(super) frames: Option<Arc<PixelFrames>>,
    /// True when borrowing another monitor's pane for cross-monitor Live Stage preview:
    /// never mutates ring ownership flags (`FLAG_COMPOSITOR_LIVE`/`FLAG_HIDDEN`/`stop_reading`/`presented`).
    pub(super) preview: bool,
}

/// Non-blocking self-pipe so the host thread wakes the X11/Wayland/Vulkan compositor thread
/// immediately via `poll()` without 500 Hz busy-sleeping.
pub(super) struct WakePipe {
    pub(super) read_fd: c_int,
    write_fd: c_int,
}

impl WakePipe {
    fn new() -> Option<WakePipe> {
        let mut fds = [-1 as c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        for &fd in &fds {
            unsafe {
                let fl = libc::fcntl(fd, libc::F_GETFL);
                if fl >= 0 {
                    let _ = libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
                }
                let fdfl = libc::fcntl(fd, libc::F_GETFD);
                if fdfl >= 0 {
                    let _ = libc::fcntl(fd, libc::F_SETFD, fdfl | libc::FD_CLOEXEC);
                }
            }
        }
        Some(WakePipe { read_fd: fds[0], write_fd: fds[1] })
    }

    fn wake(&self) {
        let b: u8 = 1;
        unsafe {
            let _ = libc::write(self.write_fd, (&b as *const u8).cast(), 1);
        }
    }

    pub(super) fn drain(&self) {
        let mut buf = [0u8; 64];
        while unsafe { libc::read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
    }
}

impl Drop for WakePipe {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
    }
}

pub(super) struct Shared {
    pub(super) want: Mutex<(u64, Vec<Want>)>,
    pub(super) live: Mutex<Vec<bool>>,
    pub(super) overlay: Mutex<(u64, Option<Arc<OverlayPixels>>)>,
    pub(super) toast: Mutex<(u64, Option<Arc<OverlayPixels>>)>,
    pub(super) stage: Mutex<(u64, Option<((u32, u32), [f32; 4])>)>,
    pub(super) bounds: Mutex<MonitorBounds>,
    pub(super) pending_bounds: Mutex<Option<MonitorBounds>>,
    pub(super) pending_warp: Mutex<Option<(i32, i32)>>,
    pub(super) xid: AtomicU64,
    /// Live Wayland `wp_fractional_scale_v1` numerator in 120ths (`0` = X11/unknown).
    pub(super) live_scale_120: AtomicU32,
    pub(super) click: Mutex<Option<(i32, i32)>>,
    pub(super) session_any_visible: AtomicBool,
    pub(super) hide_cursor: AtomicBool,
    pub(super) idle_hide_cursor: AtomicBool,
    pub(super) sync_interval: AtomicU8,
    pub(super) upscale: AtomicBool,
    pub(super) refresh_hz: AtomicU32,
    pub(super) resized: AtomicBool,
    pub(super) close: AtomicBool,
    pub(super) quit: AtomicBool,
    pub(super) wake: Option<WakePipe>,
}

impl Shared {
    fn wake(&self) {
        if let Some(w) = &self.wake {
            w.wake();
        }
    }
}

/// The window and its drawing thread.
pub struct LinuxWindow {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    surfaces: Vec<(Option<Arc<RingBlock>>, Option<Arc<PixelFrames>>, bool)>,
    panes: Vec<(PaneRect, [f32; 4], u8, u8)>,
}

impl LinuxWindow {
    /// A borderless/fullscreen window placed on `bounds` titled `title`, trying native
    /// Wayland (`VK_KHR_wayland_surface` + `wp_fractional_scale_v1` + `wp_viewporter`)
    /// when available and falling back seamlessly to X11/XWayland.
    pub fn open_named(monitor: usize, bounds: MonitorBounds, output_name: Option<&str>, title: &str) -> Option<LinuxWindow> {
        let make_shared = || {
            Arc::new(Shared {
                want: Mutex::new((0, Vec::new())),
                live: Mutex::new(Vec::new()),
                overlay: Mutex::new((0, None)),
                toast: Mutex::new((0, None)),
                stage: Mutex::new((0, None)),
                bounds: Mutex::new(bounds),
                pending_bounds: Mutex::new(None),
                pending_warp: Mutex::new(None),
                xid: AtomicU64::new(0),
                live_scale_120: AtomicU32::new(0),
                click: Mutex::new(None),
                session_any_visible: AtomicBool::new(false),
                hide_cursor: AtomicBool::new(false),
                idle_hide_cursor: AtomicBool::new(false),
                sync_interval: AtomicU8::new(1),
                upscale: AtomicBool::new(true),
                refresh_hz: AtomicU32::new(60),
                resized: AtomicBool::new(false),
                close: AtomicBool::new(false),
                quit: AtomicBool::new(false),
                wake: WakePipe::new(),
            })
        };
        if crate::backend::linux::display::use_native_wayland() {
            let shared = make_shared();
            let (tx, rx) = mpsc::channel::<bool>();
            let s = shared.clone();
            let title_owned = title.replace('\0', "");
            let out_owned = output_name.map(str::to_string);
            if let Ok(thread) = std::thread::Builder::new()
                .name("peerparty-wayland".into())
                .spawn(move || super::wayland::run(&s, monitor, bounds, out_owned.as_deref(), &title_owned, &tx))
            {
                if rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false) {
                    return Some(LinuxWindow { shared, thread: Some(thread), surfaces: Vec::new(), panes: Vec::new() });
                }
                shared.quit.store(true, Ordering::Release);
                shared.wake();
                let _ = thread.join();
                eprintln!("peerparty: session: native Wayland compositor unavailable on mon {monitor}; falling back to X11/XWayland");
            }
        }
        let shared = make_shared();
        let (tx, rx) = mpsc::channel::<bool>();
        let s = shared.clone();
        let title = CString::new(title.replace('\0', "")).unwrap_or_default();
        let thread = std::thread::Builder::new().name("peerparty-compositor".into()).spawn(move || run(&s, monitor, bounds, &title, &tx)).ok()?;
        if !rx.recv_timeout(Duration::from_secs(10)).unwrap_or(false) {
            shared.quit.store(true, Ordering::Release);
            let _ = thread.join();
            eprintln!("peerparty: session: no window of its own (no X display, or no Vulkan device that can show one); the copies show themselves");
            return None;
        }
        Some(LinuxWindow { shared, thread: Some(thread), surfaces: Vec::new(), panes: Vec::new() })
    }

    /// Returns live Wayland `wp_fractional_scale_v1` scale factor (`Some(scale)`) when
    /// running natively on Wayland, or `None` on X11/XWayland.
    pub fn live_scale(&self) -> Option<f32> {
        let s120 = self.shared.live_scale_120.load(Ordering::Acquire);
        (s120 > 0).then(|| s120 as f32 / 120.0)
    }

    /// X11 Window ID or opaque native Wayland surface token (0 if closed).
    pub fn xid(&self) -> u64 {
        self.shared.xid.load(Ordering::Acquire)
    }

    /// Drawn `(dest_rect, uv, rotation)` of pane `i` inside this window's client area.
    pub fn pane_dest_uv_rot(&self, i: usize) -> Option<(PaneRect, [f32; 4], u8)> {
        self.panes.get(i).map(|&(dest, uv, _, rot)| (dest, uv, rot))
    }

    /// Warps the real X11 pointer into the middle of pane `i` on this monitor when it is
    /// currently outside pane `i`'s screen rectangle.
    pub fn pointer_into(&self, i: usize) -> bool {
        let Some(&(dest, _, _, _)) = self.panes.get(i) else { return false };
        if dest.width == 0 || dest.height == 0 {
            return false;
        }
        let bnd = self.client_bounds();
        let left = bnd.x.saturating_add(dest.x);
        let top = bnd.y.saturating_add(dest.y);
        let right = left.saturating_add(dest.width as i32);
        let bottom = top.saturating_add(dest.height as i32);
        if let Some((ax, ay)) = super::unix::input::last_cursor_pos()
            && (left..right).contains(&ax)
            && (top..bottom).contains(&ay)
        {
            return false;
        }
        let cx = dest.x.saturating_add((dest.width / 2) as i32);
        let cy = dest.y.saturating_add((dest.height / 2) as i32);
        *lock(&self.shared.pending_warp) = Some((cx, cy));
        super::unix::input::record_cursor_pos(bnd.x.saturating_add(cx), bnd.y.saturating_add(cy));
        self.shared.wake();
        true
    }

    /// The window's bounds now (preserving its monitor's origin and DPI).
    pub fn client_bounds(&self) -> MonitorBounds {
        *lock(&self.shared.bounds)
    }

    /// Repositions and resizes this compositor window in place when its hosting monitor's
    /// bounds shift (e.g., Steam Deck docking/undocking) without tearing down the X11
    /// window, Vulkan device, or live game rings.
    pub fn move_to_bounds(&self, bounds: MonitorBounds) {
        *lock(&self.shared.pending_bounds) = Some(bounds);
        self.shared.wake();
    }

    /// Whether it was resized since the last look.
    pub fn take_resized(&self) -> bool {
        self.shared.resized.swap(false, Ordering::AcqRel)
    }

    /// Last primary mouse click in client coordinates on this window (if any).
    pub fn take_click(&self) -> Option<(i32, i32)> {
        lock(&self.shared.click).take()
    }

    pub fn take_close_requested(&self) -> bool {
        self.shared.close.swap(false, Ordering::AcqRel)
    }

    /// Sets or clears the alpha-blended UI overlay (Layout Studio / Overlay) drawn on top
    /// of all panes on this window's Vulkan swap chain.
    pub fn set_overlay_pixels(&self, overlay: Option<Arc<OverlayPixels>>) {
        let mut ov = lock(&self.shared.overlay);
        ov.0 = ov.0.wrapping_add(1);
        ov.1 = overlay;
        drop(ov);
        self.shared.wake();
    }

    /// Sets or clears the lightweight corner-toast fallback layer drawn when no full
    /// `ShellUi`, `LayoutStudio`, or Compact Overlay (`overlay`) is active on this window.
    pub fn set_toast_pixels(&self, toast: Option<Arc<OverlayPixels>>) {
        set_shared_toast_pixels(&self.shared, toast);
    }

    /// Sets or clears the zoomed-out stage viewport transform for Layer 1 panes without
    /// resizing the running games.
    pub fn set_stage_transform(&self, stage: Option<((u32, u32), [f32; 4])>) {
        let mut s = lock(&self.shared.stage);
        if s.1 != stage {
            s.0 = s.0.wrapping_add(1);
            s.1 = stage;
            drop(s);
            self.shared.wake();
        }
    }

    /// Updates both the overlay pixel layer and the stage zoom transform before a single
    /// wake so zoomed game panes and the ShellUi stage bezel never desync by a frame.
    pub fn set_overlay_and_stage(&self, overlay: Option<Arc<OverlayPixels>>, stage: Option<((u32, u32), [f32; 4])>) {
        {
            let mut s = lock(&self.shared.stage);
            if s.1 != stage {
                s.0 = s.0.wrapping_add(1);
                s.1 = stage;
            }
        }
        {
            let mut ov = lock(&self.shared.overlay);
            ov.0 = ov.0.wrapping_add(1);
            ov.1 = overlay;
        }
        self.shared.wake();
    }

    /// Updates whether any pane across the whole session is currently visible (so zooming
    /// on Monitor 0 still sets `FLAG_HIDDEN` on Monitor 1's hidden panes).
    pub fn set_session_any_visible(&self, any: bool) {
        self.shared.session_any_visible.store(any, Ordering::Release);
    }

    /// Hides or restores the native X11 cursor over this monitor's compositor window
    /// (preventing a double cursor when `ShellUi` / `LayoutStudio` draws its own pointer
    /// or hiding the desktop arrow during controller-idle / hidden-cursor gameplay).
    pub fn set_cursor_hidden(&self, hidden: bool, idle_hide: bool) {
        let hide_changed = self.shared.hide_cursor.swap(hidden, Ordering::AcqRel) != hidden;
        let idle_changed = self.shared.idle_hide_cursor.swap(idle_hide, Ordering::AcqRel) != idle_hide;
        if hide_changed || idle_changed {
            self.shared.wake();
        }
    }

    /// Sets the Vulkan swapchain VSync preference (`0` = IMMEDIATE/MAILBOX when supported,
    /// `1` = FIFO VSync, `2`/`3`/`4` = FIFO VSync paced to 1/2, 1/3, or 1/4 of refresh).
    pub fn set_sync_interval(&self, interval: u8) {
        self.shared.sync_interval.store(interval.min(4), Ordering::Release);
        self.shared.wake();
    }

    /// Enables or disables GPU Contrast Adaptive Sharpening (CAS) on upscaled panes.
    pub fn set_upscale(&self, upscale: bool) {
        if self.shared.upscale.swap(upscale, Ordering::AcqRel) != upscale {
            self.shared.wake();
        }
    }

    /// Updates the hosting monitor's refresh rate (Hz) used to pace fractional VSync
    /// divisors (`1/2`, `1/3`, `1/4`) in FIFO present mode.
    pub fn set_refresh_hz(&self, hz: u32) {
        self.shared.refresh_hz.store(hz.clamp(30, 480), Ordering::Release);
    }

    /// Copy `i`'s frames (None: it has none to show), and its ring block.
    pub fn set_pixels(&mut self, i: usize, frames: Option<Arc<PixelFrames>>, ring: Option<Arc<RingBlock>>) {
        self.set_pixels_inner(i, frames, ring, false);
    }

    /// Borrows or clears another monitor's copy `i` for cross-monitor Live Stage preview
    /// without altering the owning monitor's ring flags or reader state.
    pub fn set_preview_pixels(&mut self, i: usize, frames: Option<Arc<PixelFrames>>, ring: Option<Arc<RingBlock>>) {
        self.set_pixels_inner(i, frames, ring, true);
    }

    fn set_pixels_inner(&mut self, i: usize, frames: Option<Arc<PixelFrames>>, ring: Option<Arc<RingBlock>>, preview: bool) {
        if self.surfaces.len() <= i {
            self.surfaces.resize(i + 1, (None, None, false));
        }
        let same_ring = match (&self.surfaces[i].0, &ring) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same_frames = match (&self.surfaces[i].1, &frames) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same_ring && same_frames && self.surfaces[i].2 == preview {
            return;
        }
        self.surfaces[i] = (ring, frames, preview);
        self.push();
    }

    /// Where each copy is shown (in the window), with full UV crop, Z-order, and rotation.
    pub fn show_panes(&mut self, panes: Vec<(PaneRect, [f32; 4], u8, u8)>) {
        if panes != self.panes {
            self.panes = panes;
            self.push();
        }
    }

    /// Backward-compatible helper showing panes with default UV, Z=0, and rotation=0.
    #[allow(dead_code)]
    pub fn show(&mut self, dests: Vec<PaneRect>) {
        let panes = dests.into_iter().map(|d| (d, [0.0, 0.0, 1.0, 1.0], 0, 0)).collect();
        self.show_panes(panes);
    }

    fn push(&self) {
        let n = self.panes.len().max(self.surfaces.len());
        let wants: Vec<Want> = (0..n)
            .map(|i| {
                let (ring, frames, preview) = self.surfaces.get(i).cloned().unwrap_or((None, None, false));
                let (dest, uv, z, rotation) = self.panes.get(i).copied().unwrap_or((PaneRect { x: 0, y: 0, width: 0, height: 0 }, [0.0, 0.0, 1.0, 1.0], 0, 0));
                Want { dest, uv, z, rotation, ring, frames, preview }
            })
            .collect();
        let mut w = lock(&self.shared.want);
        w.0 += 1;
        w.1 = wants;
        drop(w);
        self.shared.wake();
    }

    /// Signals the window's render thread to exit without waiting for it to join.
    /// Used by `CompositorWindow::drop` so multi-monitor windows tear down in parallel.
    pub fn request_quit(&self) {
        self.shared.quit.store(true, Ordering::Release);
        self.shared.wake();
    }

    /// Whether pane `i` is drawn (its copy's frames have come).
    #[allow(dead_code)]
    pub fn live(&self, i: usize) -> bool {
        lock(&self.shared.live).get(i).copied().unwrap_or(false)
    }
}

impl Drop for LinuxWindow {
    fn drop(&mut self) {
        const DROP_JOIN_TIMEOUT: Duration = Duration::from_millis(1500);
        self.request_quit();
        if let Some(t) = self.thread.take() {
            let until = Instant::now() + DROP_JOIN_TIMEOUT;
            while !t.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            } else {
                crate::launch::shell_note(&format!(
                    "compositor: window thread did not exit within {}ms; detaching",
                    DROP_JOIN_TIMEOUT.as_millis()
                ));
            }
        }
    }
}

/// The swap chain and what goes with it.
pub(super) struct Swap {
    pub(super) swap: u64,
    pub(super) images: Vec<u64>,
    /// Per image: the semaphore the present waits on.
    pub(super) rendered: Vec<u64>,
    /// Per frame-in-flight slot: the semaphore signalled by `vkAcquireNextImageKHR`.
    pub(super) acquired: [u64; FRAMES],
    pub(super) format: u32,
    pub(super) present_mode: u32,
    pub(super) can_render_target: bool,
    pub(super) size: (u32, u32),
}

pub(super) struct SwapFns {
    pub(super) caps: unsafe extern "system" fn(usize, u64, *mut [u32; 13]) -> i32,
    pub(super) formats: unsafe extern "system" fn(usize, u64, *mut u32, *mut [u32; 2]) -> i32,
    pub(super) present_modes: Option<unsafe extern "system" fn(usize, u64, *mut u32, *mut u32) -> i32>,
    pub(super) create: unsafe extern "system" fn(usize, *const SwapchainInfo, usize, *mut u64) -> i32,
    pub(super) destroy: unsafe extern "system" fn(usize, u64, usize),
    pub(super) images: unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32,
    pub(super) acquire: unsafe extern "system" fn(usize, u64, u64, u64, u64, *mut u32) -> i32,
    pub(super) present: unsafe extern "system" fn(usize, *const PresentInfo) -> i32,
    pub(super) destroy_surface: unsafe extern "system" fn(usize, u64, usize),
}

#[repr(C)]
pub(super) struct SwapchainInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    surface: u64,
    min_images: u32,
    format: u32,
    color_space: u32,
    width: u32,
    height: u32,
    layers: u32,
    usage: u32,
    sharing: u32,
    family_count: u32,
    families: usize,
    transform: u32,
    alpha: u32,
    mode: u32,
    clipped: u32,
    old: u64,
}

#[repr(C)]
pub(super) struct PresentInfo {
    pub(super) s_type: u32,
    pub(super) next: usize,
    pub(super) wait_count: u32,
    pub(super) waits: *const u64,
    pub(super) swap_count: u32,
    pub(super) swaps: *const u64,
    pub(super) indices: *const u32,
    pub(super) results: *mut i32,
}

pub(super) const OUT_OF_DATE: i32 = -1_000_001_004;
pub(super) const SUBOPTIMAL: i32 = 1_000_001_003;
const VK_PRESENT_MODE_IMMEDIATE_KHR: u32 = 0;
pub(super) const VK_PRESENT_MODE_MAILBOX_KHR: u32 = 1;
const VK_PRESENT_MODE_FIFO_KHR: u32 = 2;

/// Picks the best supported `VkPresentModeKHR` for `sync_interval`:
/// Human-readable Vulkan swapchain present mode name for diagnostic logs.
pub(super) fn present_mode_name(mode: u32) -> &'static str {
    match mode {
        VK_PRESENT_MODE_IMMEDIATE_KHR => "IMMEDIATE",
        VK_PRESENT_MODE_MAILBOX_KHR => "MAILBOX",
        VK_PRESENT_MODE_FIFO_KHR => "FIFO",
        3 => "FIFO_RELAXED",
        _ => "OTHER",
    }
}

/// Chooses the Vulkan swapchain present mode for `sync_interval`:
/// - `0` prefers `IMMEDIATE` (unsynced / tearing) -> `MAILBOX` -> `FIFO`;
/// - `>= 1` with `prefer_mailbox_vsync` (native Wayland) always prefers `MAILBOX`
///   (tear-free VSync with zero stale-frame FIFO backlog and no KWin/Mesa `wl_surface.frame`
///   `vkQueuePresentKHR` deadlocks when focus or Unified Shell moves to another monitor) -> `FIFO`;
/// - X11 uses `FIFO` for `>= 1`.
fn choose_present_mode_for(sync_interval: u8, supported: &[u32], prefer_mailbox_vsync: bool) -> u32 {
    if sync_interval == 0 {
        if supported.contains(&VK_PRESENT_MODE_IMMEDIATE_KHR) {
            return VK_PRESENT_MODE_IMMEDIATE_KHR;
        }
        if supported.contains(&VK_PRESENT_MODE_MAILBOX_KHR) {
            return VK_PRESENT_MODE_MAILBOX_KHR;
        }
    } else if prefer_mailbox_vsync && supported.contains(&VK_PRESENT_MODE_MAILBOX_KHR) {
        return VK_PRESENT_MODE_MAILBOX_KHR;
    }
    VK_PRESENT_MODE_FIFO_KHR
}

#[cfg(test)]
fn choose_present_mode(sync_interval: u8, supported: &[u32]) -> u32 {
    choose_present_mode_for(sync_interval, supported, false)
}

/// Minimum spacing before submitting the next present when a fractional VSync divisor
/// (`2` = 1/2, `3` = 1/3, `4` = 1/4) is active:
/// - `mailbox == false` (`FIFO`): targets `(n - 0.5) / hz` so `VK_PRESENT_MODE_FIFO_KHR`
///   snaps cleanly onto the `n`-th vblank without slipping to `n + 1`.
/// - `mailbox == true` (native Wayland `MAILBOX`): targets `n / hz` directly since
///   `MAILBOX` never blocks on `wl_surface.frame` and latches the latest buffer at vblank.
pub(super) fn vsync_divisor_interval_for(sync_interval: u8, refresh_hz: u32, mailbox: bool) -> Option<Duration> {
    if sync_interval <= 1 {
        return None;
    }
    let hz = u64::from(refresh_hz.clamp(30, 480));
    let div = u64::from(sync_interval.min(4));
    let micros = if mailbox {
        (div * 1_000_000) / hz
    } else {
        let half_vblanks = div * 2 - 1;
        (half_vblanks * 1_000_000) / (2 * hz)
    };
    Some(Duration::from_micros(micros))
}

/// FIFO-mode fractional VSync divisor spacing (used by the X11 compositor path).
pub(super) fn vsync_divisor_interval(sync_interval: u8, refresh_hz: u32) -> Option<Duration> {
    vsync_divisor_interval_for(sync_interval, refresh_hz, false)
}

/// A swap chain for `surface` at `size` (the surface's own size where it says), after
/// `old` (whose objects go). Uses `FIFO` for VSync (X11/XWayland path).
pub(super) fn make_swap(b: &mut Blitter, f: &SwapFns, surface: u64, size: (u32, u32), sync_interval: u8, old: Option<Swap>) -> Option<Swap> {
    make_swap_for(b, f, surface, size, sync_interval, old, false)
}

/// Swap chain constructor allowing native Wayland to prefer `MAILBOX` over `FIFO` for all
/// VSync intervals (`>= 1`) so saturated GPUs never accumulate a stale-frame FIFO backlog
/// or deadlock inside KWin/Mesa `wl_surface.frame` present waits.
pub(super) fn make_swap_for(
    b: &mut Blitter,
    f: &SwapFns,
    surface: u64,
    size: (u32, u32),
    sync_interval: u8,
    old: Option<Swap>,
    prefer_mailbox_vsync: bool,
) -> Option<Swap> {
    let mut caps = [0u32; 13];
    unsafe { (f.caps)(b.phys, surface, &mut caps) };
    let can_render_target = (caps[12] & 0x10 != 0) && b.has_gpu_compositor();
    let can_transfer_dst = caps[12] & 0x2 != 0;
    if !can_render_target && !can_transfer_dst {
        eprintln!("peerparty: session: the window's swap chain supports neither render target nor transfer");
        return None;
    }
    let mut n = 0u32;
    unsafe { (f.formats)(b.phys, surface, &mut n, std::ptr::null_mut()) };
    let mut formats = vec![[0u32; 2]; n as usize];
    unsafe { (f.formats)(b.phys, surface, &mut n, formats.as_mut_ptr()) };
    // BGRA or RGBA, UNORM, sRGB-encoded.
    let format = formats.iter().take(n as usize).find(|f| f[0] == 44 && f[1] == 0).or_else(|| formats.iter().find(|f| f[0] == 37 && f[1] == 0)).copied()?;
    let extent = if caps[2] != u32::MAX { (caps[2], caps[3]) } else { (size.0.clamp(caps[4], caps[6].max(1)), size.1.clamp(caps[5], caps[7].max(1))) };
    if extent.0 == 0 || extent.1 == 0 {
        return None;
    }
    let alpha = if caps[11] & 1 != 0 { 1 } else { caps[11] & caps[11].wrapping_neg() };
    let need_query = sync_interval == 0 || prefer_mailbox_vsync;
    let mode = if need_query
        && let Some(get_modes) = f.present_modes
    {
        let mut mc = 0u32;
        unsafe { get_modes(b.phys, surface, &mut mc, std::ptr::null_mut()) };
        let mut modes = vec![0u32; mc as usize];
        if mc > 0 {
            unsafe { get_modes(b.phys, surface, &mut mc, modes.as_mut_ptr()) };
            modes.truncate(mc as usize);
        }
        choose_present_mode_for(sync_interval, &modes, prefer_mailbox_vsync)
    } else {
        VK_PRESENT_MODE_FIFO_KHR
    };
    let mut min_images = if mode == VK_PRESENT_MODE_MAILBOX_KHR {
        caps[0].max(3)
    } else {
        caps[0].max(2)
    };
    if caps[1] != 0 {
        min_images = min_images.min(caps[1]);
    }
    let usage = (if can_render_target { 0x10 } else { 0 }) | (if can_transfer_dst { 0x2 } else { 0 });
    let old_swap = old.as_ref().map_or(0, |o| o.swap);
    let info = SwapchainInfo {
        s_type: 1000001000,
        next: 0,
        flags: 0,
        surface,
        min_images,
        format: format[0],
        color_space: format[1],
        width: extent.0,
        height: extent.1,
        layers: 1,
        usage,
        sharing: 0,
        family_count: 0,
        families: 0,
        transform: caps[10],
        alpha,
        mode,
        clipped: 1,
        old: old_swap,
    };
    let mut swap = 0u64;
    let made = unsafe { (f.create)(b.dev, &info, 0, &mut swap) } == 0;
    if let Some(o) = old {
        drop_swap(b, f, o);
    }
    if !made {
        return None;
    }
    let mut count = 0u32;
    unsafe { (f.images)(b.dev, swap, &mut count, std::ptr::null_mut()) };
    let mut images = vec![0u64; count as usize];
    unsafe { (f.images)(b.dev, swap, &mut count, images.as_mut_ptr()) };
    let sem = || {
        let mut s = 0u64;
        unsafe { (b.fx.create_semaphore)(b.dev, &[9, 0, 0], 0, &mut s) };
        s
    };
    let rendered = images.iter().map(|_| sem()).collect();
    let acquired = [sem(), sem()];
    Some(Swap { swap, images, rendered, acquired, format: format[0], present_mode: mode, can_render_target, size: extent })
}

pub(super) fn drop_swap(b: &mut Blitter, f: &SwapFns, s: Swap) {
    unsafe { (b.fx.device_idle)(b.dev) };
    b.clear_targets();
    unsafe {
        for sem in s.rendered.into_iter().chain(s.acquired) {
            (b.fx.destroy_semaphore)(b.dev, sem, 0);
        }
        (f.destroy)(b.dev, s.swap, 0);
    }
}

/// The window's thread: creates the X11 window at `target_bounds`, sets up Vulkan
/// presentation, pumps X11 input/configure/close events, and blits panes + overlay.
fn run(shared: &Shared, monitor: usize, target_bounds: MonitorBounds, title: &CStr, ready: &mpsc::Sender<bool>) {
    let Some(x) = X::get() else {
        let _ = ready.send(false);
        return;
    };
    ensure_nonfatal_x11_errors(x);
    let dpy = unsafe { (x.open)(std::ptr::null()) };
    if dpy.is_null() {
        let _ = ready.send(false);
        return;
    }
    let screen = unsafe { (x.default_screen)(dpy) };
    let root_win = unsafe { (x.root)(dpy, screen) };
    let dpy_w = unsafe { (x.width)(dpy, screen).max(1) as u32 };
    let dpy_h = unsafe { (x.height)(dpy, screen).max(1) as u32 };
    let w = if target_bounds.width > 0 { target_bounds.width } else { dpy_w };
    let h = if target_bounds.height > 0 { target_bounds.height } else { dpy_h };
    let win = unsafe { (x.create)(dpy, root_win, target_bounds.x, target_bounds.y, w, h, 0, 0, (x.black)(dpy, screen)) };
    let atom = |n: &CStr| unsafe { (x.intern)(dpy, n.as_ptr(), 0) };
    let mut delete = atom(c"WM_DELETE_WINDOW");
    let net_wm_state = atom(c"_NET_WM_STATE");
    let fullscreen = atom(c"_NET_WM_STATE_FULLSCREEN");
    let above_atom = atom(c"_NET_WM_STATE_ABOVE");
    let net_active_window = atom(c"_NET_ACTIVE_WINDOW");
    let fs_mons_atom = atom(c"_NET_WM_FULLSCREEN_MONITORS");
    let net_wm_pid = atom(c"_NET_WM_PID");
    let in_gs = crate::backend::linux::display::in_gamescope();
    let gs_atoms = in_gs.then(|| GamescopeAtoms::intern(&x, dpy));
    let self_pid_u32 = std::process::id();
    unsafe {
        (x.store_name)(dpy, win, title.as_ptr());
        (x.set_protocols)(dpy, win, &mut delete, 1);
        // Strip window borders via _MOTIF_WM_HINTS so multi-monitor windows sit cleanly
        // borderless on their exact target monitor even before EWMH fullscreen applies.
        let motif_hints: [c_ulong; 5] = [2, 0, 0, 0, 0]; // flags = MWM_HINTS_DECORATIONS (2), decorations = 0
        let motif_atom = atom(c"_MOTIF_WM_HINTS");
        (x.change_property)(dpy, win, motif_atom, motif_atom, 32, 0, motif_hints.as_ptr().cast(), 5);
        // Publish explicit ICCCM WM_NORMAL_HINTS (USPosition | USSize | PPosition | PSize)
        // before mapping so KWin/Mutter fullscreen this window on its exact target monitor
        // rather than clamping or stacking multi-monitor outputs onto Monitor 0.
        let mut size_hints: [c_long; 18] = [0; 18];
        size_hints[0] = 0x0F; // USPosition | USSize | PPosition | PSize
        size_hints[1] = target_bounds.x as c_long;
        size_hints[2] = target_bounds.y as c_long;
        size_hints[3] = w as c_long;
        size_hints[4] = h as c_long;
        (x.change_property)(dpy, win, XA_WM_NORMAL_HINTS, XA_WM_SIZE_HINTS, 32, 0, size_hints.as_ptr().cast(), 18);
        // Set _NET_WM_STATE_FULLSCREEN on every monitor output so desktop panels/taskbars
        // (e.g. KDE Plasma in SteamOS Desktop Mode) never cover multi-monitor game panes.
        let xinerama_idx = xinerama_monitor_index(&x, dpy, target_bounds);
        if let Some(idx) = xinerama_idx {
            let fs_mons: [c_ulong; 4] = [idx as c_ulong; 4];
            (x.change_property)(dpy, win, fs_mons_atom, XA_CARDINAL, 32, 0, fs_mons.as_ptr().cast(), 4);
        }
        if in_gs && above_atom != 0 {
            let states: [Atom; 2] = [fullscreen, above_atom];
            (x.change_property)(dpy, win, net_wm_state, XA_ATOM, 32, 0, states.as_ptr().cast(), 2);
        } else {
            (x.change_property)(dpy, win, net_wm_state, XA_ATOM, 32, 0, (&fullscreen as *const Atom).cast(), 1);
        }
        let self_pid = std::process::id() as c_ulong;
        (x.change_property)(dpy, win, net_wm_pid, XA_CARDINAL, 32, 0, (&self_pid as *const c_ulong).cast(), 1);
        let focused_app = if in_gs {
            read_cardinal_property(&x, dpy, root_win, atom(c"GAMESCOPE_FOCUSED_APP"))
                .or_else(|| read_cardinal_property(&x, dpy, root_win, atom(c"GAMESCOPE_FOCUSED_APP_GFX")))
        } else {
            None
        };
        if in_gs {
            let drm_n = crate::backend::linux::display::connected_drm_count();
            if drm_n >= 2 {
                eprintln!("peerparty: session: Gamescope exposes 1 virtual output ({drm_n} physical displays detected); switch to SteamOS Desktop Mode for multi-monitor split screen");
            }
        }
        // Stamp STEAM_GAME with Gamescope's live focused app ID (or decoded SteamAppId /
        // SteamGameId) and never set GAMESCOPE_EXTERNAL_OVERLAY so Gamescope treats this
        // compositor window as the primary focusable app window rather than a hidden overlay.
        let steam_game_app = resolve_gamescope_steam_game_id(
            focused_app,
            std::env::var("SteamAppId").ok().as_deref(),
            std::env::var("SteamGameId").ok().as_deref(),
            in_gs,
        );
        if let Some(app) = steam_game_app {
            let app_ul = app as c_ulong;
            (x.change_property)(dpy, win, atom(c"STEAM_GAME"), XA_CARDINAL, 32, 0, (&app_ul as *const c_ulong).cast(), 1);
        }
        (x.select_input)(
            dpy,
            win,
            STRUCTURE_NOTIFY | VISIBILITY_CHANGE_MASK | KEY_PRESS_MASK | KEY_RELEASE_MASK | BUTTON_PRESS_MASK | BUTTON_RELEASE_MASK | POINTER_MOTION_MASK | LEAVE_WINDOW_MASK | FOCUS_CHANGE_MASK,
        );
        if in_gs {
            (x.select_input)(dpy, root_win, SUBSTRUCTURE_NOTIFY_MASK);
        }
        (x.move_resize)(dpy, win, target_bounds.x, target_bounds.y, w, h);
        (x.map)(dpy, win);
        if let Some(raise) = x.raise_window {
            raise(dpy, win);
        }
        if in_gs {
            let msg = format!(
                "gamescope: compositor window mapped (xid={win:#x}, STEAM_GAME={steam_game_app:?}, root_focused_app={focused_app:?}, {w}x{h})"
            );
            eprintln!("peerparty: session: {msg}");
            crate::launch::shell_note(&msg);
            if let Some(gs) = gs_atoms.as_ref() {
                sweep_gamescope_windows(&x, dpy, root_win, win, gs, self_pid_u32, false, Some("compositor_mapped"));
            }
        }
        if let Some(idx) = xinerama_idx {
            let i = idx as c_long;
            // Send post-map EWMH ClientMessages so WMs like Mutter and KWin Wayland/XWayland
            // bind fullscreen to the exact Xinerama monitor even if pre-map USPosition was ignored.
            send_ewmh_client_message(&x, dpy, root_win, win, fs_mons_atom, [i, i, i, i, 1]);
            send_ewmh_client_message(&x, dpy, root_win, win, net_wm_state, [1, fullscreen as c_long, 0, 1, 0]);
        }
        (x.flush)(dpy);
    }
    shared.xid.store(win as u64, Ordering::Release);
    let _peer_guard = PeerXidGuard::register(win);
    {
        let mut b = lock(&shared.bounds);
        b.width = w;
        b.height = h;
    }

    // Vulkan, presenting to the window.
    type CreateXlib = unsafe extern "system" fn(usize, *const [usize; 5], usize, *mut u64) -> i32;
    type Support = unsafe extern "system" fn(usize, u32, u64, *mut u32) -> i32;
    let made = Blitter::new(
        &[c"VK_KHR_surface", c"VK_KHR_xlib_surface"],
        &[c"VK_KHR_swapchain"],
        |vk, instance| {
            let Some(create) = vkfn!(vk.instance_fn(instance, c"vkCreateXlibSurfaceKHR"), CreateXlib) else { return 0 };
            // VkXlibSurfaceCreateInfoKHR: sType, pNext, flags, dpy, window.
            let info: [usize; 5] = [1000004000, 0, 0, dpy as usize, win as usize];
            let mut s = 0u64;
            unsafe { create(instance, &info, 0, &mut s) };
            s
        },
        |vk, instance, phys, family, surface| {
            let Some(support) = vkfn!(vk.instance_fn(instance, c"vkGetPhysicalDeviceSurfaceSupportKHR"), Support) else { return false };
            let mut yes = 0u32;
            surface != 0 && unsafe { support(phys, family, surface, &mut yes) } == 0 && yes != 0
        },
    );
    let Some((mut b, surface)) = made else {
        shared.xid.store(0, Ordering::Release);
        unsafe {
            (x.destroy)(dpy, win);
            (x.close)(dpy);
        }
        let _ = ready.send(false);
        return;
    };
    let gdpa = b.vk.instance_fn(b.instance, c"vkGetDeviceProcAddr");
    type Gdpa = unsafe extern "system" fn(usize, *const c_char) -> Pfn;
    let fns = (|| {
        let gdpa = vkfn!(gdpa, Gdpa)?;
        let d = |n: &CStr| unsafe { gdpa(b.dev, n.as_ptr()) };
        let i = |n: &CStr| b.vk.instance_fn(b.instance, n);
        Some(SwapFns {
            caps: vkfn!(i(c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR"), _)?,
            formats: vkfn!(i(c"vkGetPhysicalDeviceSurfaceFormatsKHR"), _)?,
            present_modes: vkfn!(i(c"vkGetPhysicalDeviceSurfacePresentModesKHR"), _),
            destroy_surface: vkfn!(i(c"vkDestroySurfaceKHR"), _)?,
            create: vkfn!(d(c"vkCreateSwapchainKHR"), _)?,
            destroy: vkfn!(d(c"vkDestroySwapchainKHR"), _)?,
            images: vkfn!(d(c"vkGetSwapchainImagesKHR"), _)?,
            acquire: vkfn!(d(c"vkAcquireNextImageKHR"), _)?,
            present: vkfn!(d(c"vkQueuePresentKHR"), _)?,
        })
    })();
    let Some(f) = fns else {
        drop(b);
        shared.xid.store(0, Ordering::Release);
        unsafe {
            (x.destroy)(dpy, win);
            (x.close)(dpy);
        }
        let _ = ready.send(false);
        return;
    };
    let mut cur_sync = shared.sync_interval.load(Ordering::Acquire);
    let mut cur_upscale = shared.upscale.load(Ordering::Acquire);
    let mut swap = make_swap(&mut b, &f, surface, (w, h), cur_sync, None);
    let _ = ready.send(swap.is_some());
    if swap.is_none() {
        unsafe { (f.destroy_surface)(b.instance, surface, 0) };
        drop(b);
        shared.xid.store(0, Ordering::Release);
        unsafe {
            (x.destroy)(dpy, win);
            (x.close)(dpy);
        }
        return;
    }
    if let Some(s) = &swap {
        let mut bnd = lock(&shared.bounds);
        bnd.width = s.size.0;
        bnd.height = s.size.1;
    }

    let x11_fd = x.connection_number.map(|cf| unsafe { cf(dpy) }).unwrap_or(-1);
    let mut wants: Vec<Want> = Vec::new();
    let mut seen = u64::MAX;
    let mut ov_seen = 0u64;
    let mut toast_seen = 0u64;
    let mut stage_seen = 0u64;
    let mut cur_overlay: Option<Arc<OverlayPixels>> = None;
    let mut cur_toast: Option<Arc<OverlayPixels>> = None;
    let mut cur_stage: Option<((u32, u32), [f32; 4])> = None;
    let mut takes: Vec<Option<(usize, u32)>> = Vec::new();
    let mut live_buf: Vec<bool> = Vec::new();
    let mut last_live: Vec<bool> = Vec::new();
    let mut panes_buf: Vec<BlitPane> = Vec::new();
    let mut last_frame_at = Instant::now();
    let mut dirty = true;
    let mut blank_cursor: Cursor = 0;
    let mut cur_cursor_hidden = false;
    let mut last_mouse_at = Instant::now();
    let mut last_ptr: Option<(i32, i32)> = None;
    let mut last_present: Option<Instant> = None;
    let mut last_raise: Option<Instant> = None;
    let mut event = [0 as c_long; 24];
    while !shared.quit.load(Ordering::Acquire) {
        if let Some(w) = &shared.wake {
            w.drain();
        }
        // Pump X11 window, keyboard, mouse, and close events.
        let mut resize = None;
        let mut configure_pos: Option<(i32, i32)> = None;
        let mut need_translate = false;
        while unsafe { (x.pending)(dpy) } > 0 {
            unsafe { (x.next_event)(dpy, &mut event) };
            let kind = event[0] as c_int;
            match kind {
                CONFIGURE_NOTIFY => {
                    let ev = unsafe { &*(event.as_ptr().cast::<XConfigureEvent>()) };
                    if ev.window == win {
                        resize = Some((ev.width.max(1) as u32, ev.height.max(1) as u32));
                        // Per ICCCM §4.1.5, reparenting X11 WMs send synthetic ConfigureNotify with
                        // root-relative (x, y), while unreparented XWayland compositors (SteamOS KDE /
                        // GNOME / Gamescope) send non-synthetic ConfigureNotify. Coalesce and translate
                        // (0, 0) to root after draining queued events so `shared.bounds.(x, y)` stays
                        // accurate under both without per-event X round-trips.
                        if ev.send_event != 0 {
                            configure_pos = Some((ev.x, ev.y));
                            need_translate = false;
                        } else {
                            need_translate = true;
                        }
                    }
                }
                MAP_NOTIFY => {
                    if let Some(gs) = gs_atoms.as_ref() {
                        let ev = unsafe { &*(event.as_ptr().cast::<XMapEvent>()) };
                        if ev.window != win
                            && unsafe { demote_gamescope_child_window(&x, dpy, ev.window, win, gs, self_pid_u32, true) }
                        {
                            unsafe {
                                raise_compositor_window(&x, dpy, root_win, win, net_active_window, net_wm_state, above_atom, in_gs, true);
                            }
                            last_raise = Some(Instant::now());
                        }
                    }
                }
                CLIENT_MESSAGE => {
                    let ev = unsafe { &*(event.as_ptr().cast::<XClientMessageEvent>()) };
                    if ev.data[0] as Atom == delete {
                        shared.close.store(true, Ordering::Release);
                    }
                }
                KEY_PRESS | KEY_RELEASE => {
                    if let Some(lookup) = x.lookup_keysym {
                        let sym = unsafe { lookup(&mut event, 0) };
                        if let Some(vk) = keysym_to_vk(sym) {
                            let down = kind == KEY_PRESS;
                            let captured_here = super::unix::input::push_key_on(monitor, vk, down);
                            if !captured_here && vk <= 0xFF {
                                push_forwarded(ForwardedInput::Key { monitor, vk: vk as u8, down });
                            }
                        }
                    }
                }
                BUTTON_PRESS | BUTTON_RELEASE => {
                    let ev = unsafe { &*(event.as_ptr().cast::<XButtonEvent>()) };
                    let (cx, cy) = (ev.x, ev.y);
                    let btn = ev.button;
                    let down = kind == BUTTON_PRESS;
                    if down {
                        last_mouse_at = Instant::now();
                    }
                    let bnd = *lock(&shared.bounds);
                    let (abs_x, abs_y) = (bnd.x.saturating_add(cx), bnd.y.saturating_add(cy));
                    super::unix::input::record_cursor_pos(abs_x, abs_y);
                    let captured_here = super::unix::input::is_captured_on(monitor);
                    if captured_here {
                        super::unix::input::push_pos(abs_x, abs_y);
                    }
                    match btn {
                        1 => {
                            if down && !captured_here {
                                *lock(&shared.click) = Some((cx, cy));
                            }
                            if captured_here {
                                super::unix::input::push_button(true, down);
                            } else {
                                push_forwarded(ForwardedInput::MouseButton { monitor, cx, cy, bit: MOUSE_LEFT, down });
                            }
                        }
                        2 => {
                            if !captured_here {
                                push_forwarded(ForwardedInput::MouseButton { monitor, cx, cy, bit: MOUSE_MIDDLE, down });
                            }
                        }
                        3 => {
                            if captured_here {
                                super::unix::input::push_button(false, down);
                            } else {
                                push_forwarded(ForwardedInput::MouseButton { monitor, cx, cy, bit: MOUSE_RIGHT, down });
                            }
                        }
                        4 if down => {
                            if captured_here {
                                super::unix::input::push_wheel(1.0);
                            } else {
                                push_forwarded(ForwardedInput::MouseWheel { monitor, cx, cy, delta: 120 });
                            }
                        }
                        5 if down => {
                            if captured_here {
                                super::unix::input::push_wheel(-1.0);
                            } else {
                                push_forwarded(ForwardedInput::MouseWheel { monitor, cx, cy, delta: -120 });
                            }
                        }
                        8 => {
                            if !captured_here {
                                push_forwarded(ForwardedInput::MouseButton { monitor, cx, cy, bit: MOUSE_X1, down });
                            }
                        }
                        9 => {
                            if !captured_here {
                                push_forwarded(ForwardedInput::MouseButton { monitor, cx, cy, bit: MOUSE_X2, down });
                            }
                        }
                        _ => {}
                    }
                }
                MOTION_NOTIFY => {
                    last_mouse_at = Instant::now();
                    let ev = unsafe { &*(event.as_ptr().cast::<XMotionEvent>()) };
                    let (dx, dy) = match last_ptr.replace((ev.x, ev.y)) {
                        Some((px, py)) => (ev.x.saturating_sub(px), ev.y.saturating_sub(py)),
                        None => (0, 0),
                    };
                    let bnd = *lock(&shared.bounds);
                    let (abs_x, abs_y) = (bnd.x.saturating_add(ev.x), bnd.y.saturating_add(ev.y));
                    super::unix::input::record_cursor_pos(abs_x, abs_y);
                    let captured_here = super::unix::input::is_captured_on(monitor);
                    if captured_here {
                        super::unix::input::push_pos(abs_x, abs_y);
                    } else {
                        push_forwarded(ForwardedInput::MouseMove { monitor, cx: ev.x, cy: ev.y, dx, dy });
                    }
                }
                LEAVE_NOTIFY => {
                    last_ptr = None;
                }
                FOCUS_IN => {
                    let ev = unsafe { &*(event.as_ptr().cast::<XFocusChangeEvent>()) };
                    if !should_ignore_focus_in(ev.mode, ev.detail) {
                        PEER_FOCUSED.store(true, Ordering::Release);
                    }
                }
                FOCUS_OUT => {
                    let ev = unsafe { &*(event.as_ptr().cast::<XFocusChangeEvent>()) };
                    if !should_ignore_focus_out_mode(ev.mode) {
                        let mut focus_win: Window = 0;
                        let peer_focused = x.get_input_focus.is_some_and(|get_focus| {
                            let mut revert: c_int = 0;
                            unsafe { get_focus(dpy, &mut focus_win, &mut revert) };
                            in_gs || focus_belongs_to_peer(&x, dpy, focus_win, net_wm_pid)
                        });
                        if !peer_focused {
                            PEER_FOCUSED.store(false, Ordering::Release);
                            last_ptr = None;
                            super::unix::input::clear_keys();
                            push_forwarded(ForwardedInput::ReleaseAll);
                        } else if focus_win > 1
                            && !is_peer_xid(focus_win)
                            && should_reclaim_stacking(in_gs, cur_overlay.is_some(), true)
                            && last_raise.is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
                        {
                            // A child Proton/Wine game window stole focus/stacking (including
                            // containers with namespace-local `_NET_WM_PID` under Gamescope):
                            // raise PeerParty's compositor back above it.
                            unsafe {
                                if let Some(gs) = gs_atoms.as_ref() {
                                    sweep_gamescope_windows(&x, dpy, root_win, win, gs, self_pid_u32, false, None);
                                }
                                raise_compositor_window(&x, dpy, root_win, win, net_active_window, net_wm_state, above_atom, in_gs, in_gs || cur_overlay.is_some());
                            }
                            last_raise = Some(Instant::now());
                        }
                    }
                }
                VISIBILITY_NOTIFY => {
                    let ev = unsafe { &*(event.as_ptr().cast::<XVisibilityEvent>()) };
                    if ev.state != VISIBILITY_UNOBSCURED
                        && should_reclaim_stacking(in_gs, cur_overlay.is_some(), PEER_FOCUSED.load(Ordering::Acquire))
                        && last_raise.is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
                    {
                        unsafe {
                            if let Some(gs) = gs_atoms.as_ref() {
                                sweep_gamescope_windows(&x, dpy, root_win, win, gs, self_pid_u32, false, None);
                            }
                            raise_compositor_window(&x, dpy, root_win, win, net_active_window, net_wm_state, above_atom, in_gs, in_gs || cur_overlay.is_some());
                        }
                        last_raise = Some(Instant::now());
                    }
                }
                _ => {}
            }
        }
        if need_translate
            && let Some(translate) = x.translate_coordinates
        {
            let mut rx: c_int = 0;
            let mut ry: c_int = 0;
            let mut child: Window = 0;
            let ok = unsafe { translate(dpy, win, root_win, 0, 0, &mut rx, &mut ry, &mut child) };
            if ok != 0 {
                configure_pos = Some((rx, ry));
            }
        }
        if let Some((nx, ny)) = configure_pos {
            update_bounds_origin(shared, nx, ny);
        }
        if let Some((wx, wy)) = lock(&shared.pending_warp).take() {
            last_ptr = Some((wx, wy));
            if let Some(warp) = x.warp_pointer {
                unsafe {
                    warp(dpy, 0, win, 0, 0, 0, 0, wx, wy);
                    (x.flush)(dpy);
                }
            }
        }
        if let Some(nb) = lock(&shared.pending_bounds).take() {
            let nw = nb.width.max(1);
            let nh = nb.height.max(1);
            let cur = *lock(&shared.bounds);
            let geom_changed = pending_bounds_moves_window(cur, nb);
            if geom_changed {
                unsafe {
                    // Temporarily remove EWMH fullscreen so KWin/Mutter honor XMoveResizeWindow
                    // when Monitor 0 changes geometry (e.g. Steam Deck dock/undock).
                    send_ewmh_client_message(&x, dpy, root_win, win, net_wm_state, [0, fullscreen as c_long, 0, 1, 0]);
                    let mut size_hints: [c_long; 18] = [0; 18];
                    size_hints[0] = 0x0F; // USPosition | USSize | PPosition | PSize
                    size_hints[1] = nb.x as c_long;
                    size_hints[2] = nb.y as c_long;
                    size_hints[3] = nw as c_long;
                    size_hints[4] = nh as c_long;
                    (x.change_property)(dpy, win, XA_WM_NORMAL_HINTS, XA_WM_SIZE_HINTS, 32, 0, size_hints.as_ptr().cast(), 18);
                    (x.move_resize)(dpy, win, nb.x, nb.y, nw, nh);
                    if let Some(idx) = xinerama_monitor_index(&x, dpy, nb) {
                        let fs_mons: [c_ulong; 4] = [idx as c_ulong; 4];
                        (x.change_property)(dpy, win, fs_mons_atom, XA_CARDINAL, 32, 0, fs_mons.as_ptr().cast(), 4);
                        let i = idx as c_long;
                        send_ewmh_client_message(&x, dpy, root_win, win, fs_mons_atom, [i, i, i, i, 1]);
                    } else if let Some(delete_prop) = x.delete_property {
                        delete_prop(dpy, win, fs_mons_atom);
                    }
                    send_ewmh_client_message(&x, dpy, root_win, win, net_wm_state, [1, fullscreen as c_long, 0, 1, 0]);
                    (x.flush)(dpy);
                }
            }
            // Update DPI (and origin if moved) in place without eagerly rebuilding the Vulkan
            // swapchain before KWin/XWayland processes the resize; ConfigureNotify or
            // VK_ERROR_OUT_OF_DATE_KHR will rebuild the swapchain at the real surface extent.
            apply_pending_bounds_update(shared, nb, geom_changed);
            dirty = true;
        }
        let want_cursor_hidden = should_hide_x11_cursor(
            shared.hide_cursor.load(Ordering::Acquire),
            shared.idle_hide_cursor.load(Ordering::Acquire),
            last_mouse_at.elapsed(),
        );
        if want_cursor_hidden != cur_cursor_hidden {
            cur_cursor_hidden = want_cursor_hidden;
            if want_cursor_hidden {
                if blank_cursor == 0 {
                    blank_cursor = create_blank_cursor(&x, dpy, win);
                }
                if blank_cursor != 0
                    && let Some(define) = x.define_cursor
                {
                    unsafe {
                        define(dpy, win, blank_cursor);
                        (x.flush)(dpy);
                    }
                }
            } else if let Some(undefine) = x.undefine_cursor {
                unsafe {
                    undefine(dpy, win);
                    (x.flush)(dpy);
                }
            }
        }
        let want_sync = shared.sync_interval.load(Ordering::Acquire);
        let sync_mode_changed = (want_sync == 0) != (cur_sync == 0);
        cur_sync = want_sync;
        if let Some(size) = resize
            && (swap.as_ref().is_none_or(|s| s.size != size) || sync_mode_changed)
        {
            b.wait();
            swap = make_swap(&mut b, &f, surface, size, cur_sync, swap.take());
            let new_size = swap.as_ref().map_or(size, |s| s.size);
            {
                let mut bnd = lock(&shared.bounds);
                bnd.width = new_size.0;
                bnd.height = new_size.1;
            }
            shared.resized.store(true, Ordering::Release);
            last_present = None;
            dirty = true;
        } else if sync_mode_changed {
            let size = swap.as_ref().map_or_else(
                || {
                    let bnd = *lock(&shared.bounds);
                    (bnd.width, bnd.height)
                },
                |s| s.size,
            );
            b.wait();
            swap = make_swap(&mut b, &f, surface, size, cur_sync, swap.take());
            last_present = None;
            dirty = true;
        }
        // Check for updated Layout Studio / Overlay pixels, corner-toast fallback, and stage zoom transform.
        {
            let ov = lock(&shared.overlay);
            if ov.0 != ov_seen {
                ov_seen = ov.0;
                let opened = cur_overlay.is_none() && ov.1.is_some();
                cur_overlay = ov.1.clone();
                if opened {
                    unsafe {
                        if let Some(gs) = gs_atoms.as_ref() {
                            sweep_gamescope_windows(&x, dpy, root_win, win, gs, self_pid_u32, true, Some("shell_open"));
                        }
                        raise_compositor_window(&x, dpy, root_win, win, net_active_window, net_wm_state, above_atom, in_gs, true);
                    }
                    last_raise = Some(Instant::now());
                }
                dirty = true;
            }
        }
        {
            let t = lock(&shared.toast);
            if t.0 != toast_seen {
                toast_seen = t.0;
                cur_toast = t.1.clone();
                if cur_overlay.is_none() {
                    dirty = true;
                }
            }
        }
        {
            let st = lock(&shared.stage);
            if st.0 != stage_seen {
                stage_seen = st.0;
                cur_stage = st.1;
                dirty = true;
            }
        }
        // What the session wants.
        {
            let w = lock(&shared.want);
            if w.0 != seen {
                seen = w.0;
                for (i, (old, new)) in wants.iter().zip(w.1.iter()).enumerate() {
                    let same = match (&old.frames, &new.frames) {
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    };
                    if !same {
                        takes[i] = None;
                        b.forget(i);
                    }
                    if should_detach_old_ring(old.preview, new.preview, same, new.frames.is_some())
                        && let Some(r) = &old.ring
                    {
                        r.header().set_flag(FLAG_COMPOSITOR_LIVE, false);
                        r.header().set_flag(FLAG_HIDDEN, false);
                        r.header().stop_reading();
                    }
                }
                wants = w.1.clone();
                takes.resize(wants.len(), None);
                dirty = true;
            }
        }
        let want_upscale = shared.upscale.load(Ordering::Acquire);
        if want_upscale != cur_upscale {
            cur_upscale = want_upscale;
            dirty = true;
        }
        // Each copy's newest frame & RingHeader pacing flags.
        let mut fresh = false;
        let any_visible = shared.session_any_visible.load(Ordering::Acquire) || wants.iter().any(|w| w.dest.width > 0 && w.dest.height > 0);
        for (i, want) in wants.iter().enumerate() {
            let visible = want.dest.width > 0 && want.dest.height > 0;
            if !want.preview
                && let Some(ring) = &want.ring
            {
                ring.header().set_flag(FLAG_COMPOSITOR_LIVE, want.frames.is_some());
                ring.header().set_flag(FLAG_HIDDEN, any_visible && !visible);
            }
            let (Some(frames), Some(ring)) = (&want.frames, &want.ring) else { continue };
            if visible {
                let frame = if want.preview {
                    ring.header().peek_published(frames.generation)
                } else {
                    ring.header().take(frames.generation)
                };
                if let Some(p) = frame {
                    if takes[i] != Some((p.slot, p.seq)) {
                        fresh = true;
                    }
                    takes[i] = Some((p.slot, p.seq));
                }
            }
        }
        live_buf.clear();
        let mut any_visible_source = false;
        for (w, t) in wants.iter().zip(&takes) {
            let is_live = w.frames.is_some() && t.is_some();
            live_buf.push(is_live);
            if w.frames.is_some() && w.dest.width > 0 && w.dest.height > 0 {
                any_visible_source = true;
            }
        }
        if live_buf != last_live {
            let newly_live = pane_became_live(&last_live, &live_buf);
            last_live.clone_from(&live_buf);
            lock(&shared.live).clone_from(&live_buf);
            if newly_live && should_reclaim_stacking(in_gs, cur_overlay.is_some(), PEER_FOCUSED.load(Ordering::Acquire)) {
                unsafe {
                    if let Some(gs) = gs_atoms.as_ref() {
                        sweep_gamescope_windows(&x, dpy, root_win, win, gs, self_pid_u32, true, Some("pane_live"));
                    }
                    raise_compositor_window(&x, dpy, root_win, win, net_active_window, net_wm_state, above_atom, in_gs, in_gs || cur_overlay.is_some());
                }
                last_raise = Some(Instant::now());
            }
        }
        if swap.is_none() {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        if !fresh && !dirty {
            // Event-driven wait on X11 socket + host wake pipe: instant wakeup on input,
            // resize, overlay, or layout changes; adaptive timeout for mmap frame polling
            // (2 ms while frames are flowing, backing off to 16 ms when idle and 200 ms
            // when no panes are visible) so Steam Deck CPUs enter deep C-states.
            let timeout_ms = if !any_visible_source {
                200
            } else if last_frame_at.elapsed() < Duration::from_millis(120) {
                2
            } else {
                12
            };
            let mut pfds = [libc::pollfd { fd: -1, events: libc::POLLIN, revents: 0 }; 2];
            let mut nfds = 0usize;
            if x11_fd >= 0 {
                pfds[nfds].fd = x11_fd;
                nfds += 1;
            }
            if let Some(w) = &shared.wake {
                pfds[nfds].fd = w.read_fd;
                nfds += 1;
            }
            if nfds > 0 {
                unsafe { libc::poll(pfds.as_mut_ptr(), nfds as libc::nfds_t, timeout_ms) };
            } else {
                std::thread::sleep(Duration::from_millis(timeout_ms as u64));
            }
            continue;
        }
        if let Some(min_gap) = vsync_divisor_interval(cur_sync, shared.refresh_hz.load(Ordering::Acquire))
            && let Some(prev) = last_present
        {
            let elapsed = prev.elapsed();
            if elapsed < min_gap {
                dirty = true;
                std::thread::sleep(min_gap.saturating_sub(elapsed).min(Duration::from_millis(2)));
                continue;
            }
        }
        if fresh {
            last_frame_at = Instant::now();
        }
        if shared.quit.load(Ordering::Acquire) {
            break;
        }
        if !b.wait_slot() {
            continue;
        }
        if shared.quit.load(Ordering::Acquire) {
            break;
        }
        let acq_sem = swap.as_ref().unwrap().acquired[b.frame_slot()];
        let (swap_handle, swap_size, swap_format, can_render_target) = {
            let s = swap.as_ref().unwrap();
            (s.swap, s.size, s.format, s.can_render_target)
        };
        let mut index = 0u32;
        let r = unsafe { (f.acquire)(b.dev, swap_handle, 1_000_000_000, acq_sem, 0, &mut index) };
        if r == OUT_OF_DATE {
            swap = make_swap(&mut b, &f, surface, swap_size, cur_sync, swap.take());
            if let Some(ns) = swap.as_ref() {
                sync_swap_extent(shared, ns.size);
            }
            last_present = None;
            dirty = true;
            continue;
        }
        if r != 0 && r != SUBOPTIMAL {
            continue;
        }
        panes_buf.clear();
        for (w, t) in wants.iter().zip(&takes) {
            let dest = if let Some(((sw, sh), r)) = cur_stage {
                let sx = r[2].max(1.0) / sw.max(1) as f32;
                let sy = r[3].max(1.0) / sh.max(1) as f32;
                let x0 = (r[0] + w.dest.x as f32 * sx).round();
                let y0 = (r[1] + w.dest.y as f32 * sy).round();
                let x1 = (r[0] + (w.dest.x as f32 + w.dest.width as f32) * sx).round();
                let y1 = (r[1] + (w.dest.y as f32 + w.dest.height as f32) * sy).round();
                PaneRect { x: x0 as i32, y: y0 as i32, width: (x1 - x0).max(0.0) as u32, height: (y1 - y0).max(0.0) as u32 }
            } else {
                w.dest
            };
            panes_buf.push(BlitPane { dest, uv: w.uv, z: w.z, rotation: w.rotation, sharpen: cur_upscale, frames: w.frames.clone(), take: *t });
        }
        let (target, rendered) = {
            let s = swap.as_ref().unwrap();
            (s.images[index as usize], s.rendered[index as usize])
        };
        let active_overlay = effective_overlay(cur_overlay.as_deref(), cur_toast.as_deref());
        let active_overlay_rev = if cur_overlay.is_some() { (ov_seen << 1) | 1 } else { toast_seen << 1 };
        let drawn = b.record_with_overlay_fmt(target, swap_size, swap_format, can_render_target, UNDEFINED, PRESENT_SRC, &panes_buf, active_overlay, active_overlay_rev);
        if !b.submit(acq_sem, rendered) {
            continue;
        }
        if shared.quit.load(Ordering::Acquire) {
            break;
        }
        let pi = PresentInfo { s_type: 1000001001, next: 0, wait_count: 1, waits: &rendered, swap_count: 1, swaps: &swap_handle, indices: &index, results: std::ptr::null_mut() };
        let r = unsafe { (f.present)(b.queue, &pi) };
        if r == 0 || r == SUBOPTIMAL {
            last_present = Some(Instant::now());
        }
        for i in drawn {
            if !wants[i].preview
                && let Some(ring) = &wants[i].ring
            {
                ring.header().presented();
            }
        }
        dirty = false;
        if r == OUT_OF_DATE || r == SUBOPTIMAL {
            b.wait();
            let bnd = *lock(&shared.bounds);
            swap = make_swap(&mut b, &f, surface, (bnd.width, bnd.height), cur_sync, swap.take());
            let resized = swap.as_ref().is_some_and(|ns| sync_swap_extent(shared, ns.size));
            if r == OUT_OF_DATE || resized {
                last_present = None;
                dirty = true;
            }
        }
    }
    for w in &wants {
        if !w.preview
            && let Some(r) = &w.ring
        {
            r.header().set_flag(FLAG_COMPOSITOR_LIVE, false);
            r.header().set_flag(FLAG_HIDDEN, false);
            r.header().stop_reading();
        }
    }
    b.wait();
    if let Some(s) = swap.take() {
        drop_swap(&mut b, &f, s);
    }
    unsafe { (f.destroy_surface)(b.instance, surface, 0) };
    drop(b);
    shared.xid.store(0, Ordering::Release);
    if blank_cursor != 0
        && let Some(free_cursor) = x.free_cursor
    {
        unsafe { free_cursor(dpy, blank_cursor) };
    }
    unsafe {
        if in_gs
            && let Some(gs) = gs_atoms.as_ref()
            && let Some(launcher_pid) = parse_launcher_pid(std::env::var("PEERPARTY_LAUNCHER_PID").ok().as_deref())
        {
            // Hand STEAM_GAME and focus directly back to the parent PeerParty launcher window
            // before destroying the compositor so Gamescope never sees a zero-appID gap.
            let app_id = read_cardinal_property(&x, dpy, win, gs.steam_game)
                .filter(|&a| a != 0)
                .or_else(|| {
                    resolve_gamescope_steam_game_id(
                        read_cardinal_property(&x, dpy, root_win, gs.focused_app),
                        std::env::var("SteamAppId").ok().as_deref(),
                        std::env::var("SteamGameId").ok().as_deref(),
                        true,
                    )
                })
                .unwrap_or(GAMESCOPE_NON_STEAM_GAME_ID);
            set_gamescope_pid_window_focus(&x, dpy, root_win, gs, net_active_window, launcher_pid, true, app_id);
        }
        (x.destroy)(dpy, win);
        (x.close)(dpy);
    }
}

fn set_shared_toast_pixels(shared: &Shared, toast: Option<Arc<OverlayPixels>>) -> bool {
    let mut t = lock(&shared.toast);
    if t.1.is_none() && toast.is_none() {
        return false;
    }
    t.0 = t.0.wrapping_add(1);
    t.1 = toast;
    drop(t);
    shared.wake();
    true
}

/// Resolves the active RGBA overlay layer for Vulkan compositing: a full UI overlay
/// (`ShellUi`, `LayoutStudio`, or Compact Overlay) always takes precedence over the
/// lightweight corner-toast fallback.
pub(super) fn effective_overlay<'a>(overlay: Option<&'a OverlayPixels>, toast: Option<&'a OverlayPixels>) -> Option<&'a OverlayPixels> {
    overlay.or(toast)
}

/// Whether a `pending_bounds` update changes window geometry (`x`, `y`, `width`, `height`)
/// and therefore needs an X11 `XMoveResizeWindow` + EWMH fullscreen cycle, rather than a
/// DPI-only update that can be applied in place without flickering.
fn pending_bounds_moves_window(cur: MonitorBounds, next: MonitorBounds) -> bool {
    let nw = next.width.max(1);
    let nh = next.height.max(1);
    next.x != cur.x || next.y != cur.y || nw != cur.width || nh != cur.height
}

/// Applies non-extent fields of a `pending_bounds` update (`dpi`, plus `x`/`y` when moved)
/// without overwriting `(width, height)` before the WM processes the resize and delivers
/// `ConfigureNotify` or `VK_ERROR_OUT_OF_DATE_KHR`.
pub(super) fn apply_pending_bounds_update(shared: &Shared, next: MonitorBounds, geom_changed: bool) {
    let mut bnd = lock(&shared.bounds);
    let origin_changed = geom_changed && (bnd.x != next.x || bnd.y != next.y);
    if geom_changed {
        bnd.x = next.x;
        bnd.y = next.y;
    }
    bnd.dpi = next.dpi;
    drop(bnd);
    if origin_changed {
        shared.resized.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xlib_event_structs_fit_xevent_buffer() {
        let cap = std::mem::size_of::<[c_long; 24]>();
        assert!(std::mem::size_of::<XConfigureEvent>() <= cap);
        assert!(std::mem::size_of::<XButtonEvent>() <= cap);
        assert!(std::mem::size_of::<XMotionEvent>() <= cap);
        assert!(std::mem::size_of::<XClientMessageEvent>() <= cap);
        assert!(std::mem::size_of::<XFocusChangeEvent>() <= cap);
    }

    #[test]
    fn focus_out_ignores_transient_wm_grabs() {
        assert!(!should_ignore_focus_out_mode(0)); // NotifyNormal
        assert!(should_ignore_focus_out_mode(NOTIFY_GRAB));
        assert!(should_ignore_focus_out_mode(NOTIFY_UNGRAB));
        assert!(!should_ignore_focus_out_mode(3)); // NotifyWhileGrabbed
    }

    #[test]
    fn focus_in_ignores_transient_grabs_and_pointer_detail() {
        assert!(!should_ignore_focus_in(0, 0)); // NotifyNormal + NotifyAncestor
        assert!(!should_ignore_focus_in(0, 3)); // NotifyNormal + NotifyNonlinear
        assert!(should_ignore_focus_in(NOTIFY_GRAB, 0));
        assert!(should_ignore_focus_in(NOTIFY_UNGRAB, 0));
        assert!(should_ignore_focus_in(0, NOTIFY_POINTER));
    }

    #[test]
    fn peer_xid_guard_registers_and_unregisters() {
        let id: Window = 0xDEAD_BEEF;
        assert!(!is_peer_xid(id));
        {
            let _g = PeerXidGuard::register(id);
            assert!(is_peer_xid(id));
            assert!(!is_peer_xid(0));
        }
        assert!(!is_peer_xid(id));
    }

    #[test]
    fn choose_present_mode_prefers_immediate_then_mailbox_then_fifo() {
        assert_eq!(choose_present_mode(1, &[0, 1, 2]), VK_PRESENT_MODE_FIFO_KHR);
        assert_eq!(choose_present_mode(2, &[0, 1, 2]), VK_PRESENT_MODE_FIFO_KHR);
        assert_eq!(choose_present_mode(0, &[2, 1, 0]), VK_PRESENT_MODE_IMMEDIATE_KHR);
        assert_eq!(choose_present_mode(0, &[2, 1]), VK_PRESENT_MODE_MAILBOX_KHR);
        assert_eq!(choose_present_mode(0, &[2]), VK_PRESENT_MODE_FIFO_KHR);
        assert_eq!(choose_present_mode(0, &[]), VK_PRESENT_MODE_FIFO_KHR);
        // Native Wayland VSync always prefers MAILBOX (tear-free, zero FIFO backlog, and
        // avoids KWin/Mesa FIFO `wl_surface.frame` present deadlocks), even for fractional divisors.
        assert_eq!(choose_present_mode_for(1, &[0, 1, 2], true), VK_PRESENT_MODE_MAILBOX_KHR);
        assert_eq!(choose_present_mode_for(1, &[0, 2], true), VK_PRESENT_MODE_FIFO_KHR);
        assert_eq!(choose_present_mode_for(2, &[0, 1, 2], true), VK_PRESENT_MODE_MAILBOX_KHR);
        assert_eq!(choose_present_mode_for(2, &[0, 2], true), VK_PRESENT_MODE_FIFO_KHR);
        assert_eq!(choose_present_mode_for(0, &[0, 1, 2], true), VK_PRESENT_MODE_IMMEDIATE_KHR);
    }

    #[test]
    fn vsync_divisor_interval_paces_half_and_third_refresh_rates() {
        assert_eq!(vsync_divisor_interval(0, 60), None);
        assert_eq!(vsync_divisor_interval(1, 60), None);
        // 60 Hz: 1/2 VSync targets 1.5 vblanks (25 ms) so FIFO locks onto vblank 2 (30 FPS).
        assert_eq!(vsync_divisor_interval(2, 60), Some(Duration::from_micros(25_000)));
        // 60 Hz: 1/3 VSync targets 2.5 vblanks (~41.67 ms) so FIFO locks onto vblank 3 (20 FPS).
        assert_eq!(vsync_divisor_interval(3, 60), Some(Duration::from_micros(41_666)));
        // 90 Hz (Steam Deck OLED): 1/2 VSync targets 1.5 vblanks (~16.67 ms -> 45 FPS).
        assert_eq!(vsync_divisor_interval(2, 90), Some(Duration::from_micros(16_666)));
        // 90 Hz: 1/3 VSync targets 2.5 vblanks (~27.78 ms -> 30 FPS).
        assert_eq!(vsync_divisor_interval(3, 90), Some(Duration::from_micros(27_777)));
        // Native Wayland MAILBOX paces exact n/hz periods without FIFO vblank stalls.
        assert_eq!(vsync_divisor_interval_for(2, 60, true), Some(Duration::from_micros(33_333)));
        assert_eq!(vsync_divisor_interval_for(2, 90, true), Some(Duration::from_micros(22_222)));
        assert_eq!(vsync_divisor_interval_for(3, 90, true), Some(Duration::from_micros(33_333)));
        // Clamps out-of-range refresh rates safely.
        assert_eq!(vsync_divisor_interval(2, 0), vsync_divisor_interval(2, 30));
    }

    #[test]
    fn should_hide_x11_cursor_respects_explicit_and_idle_hide() {
        assert!(should_hide_x11_cursor(true, false, Duration::ZERO));
        assert!(!should_hide_x11_cursor(false, false, Duration::from_secs(10)));
        assert!(!should_hide_x11_cursor(false, true, Duration::from_millis(1499)));
        assert!(should_hide_x11_cursor(false, true, IDLE_CURSOR_HIDE));
    }

    #[test]
    fn keysym_to_vk_maps_punctuation_and_navigation() {
        assert_eq!(keysym_to_vk(0xFE20), Some(0x09)); // ISO_Left_Tab
        assert_eq!(keysym_to_vk(0xFF50), Some(0x24)); // Home
        assert_eq!(keysym_to_vk(0xFF57), Some(0x23)); // End
        assert_eq!(keysym_to_vk(0x002D), Some(0xBD)); // '-'
        assert_eq!(keysym_to_vk(0x002E), Some(0xBE)); // '.'
        assert_eq!(keysym_to_vk(0x002F), Some(0xBF)); // '/'
        assert_eq!(keysym_to_vk(0x002C), Some(0xBC)); // ','
    }

    #[test]
    fn match_xinerama_monitor_exact_overlap_and_single_screen() {
        let screens = [(0, 0, 1280, 800), (1280, 0, 1920, 1080)];
        let deck = MonitorBounds { x: 0, y: 0, width: 1280, height: 800, dpi: 96 };
        let tv = MonitorBounds { x: 1280, y: 0, width: 1920, height: 1080, dpi: 96 };
        assert_eq!(match_xinerama_monitor(&screens, deck), Some(0));
        assert_eq!(match_xinerama_monitor(&screens, tv), Some(1));
        // Slight fractional rounding mismatch still matches by largest overlap area.
        let tv_scaled = MonitorBounds { x: 1280, y: 0, width: 1922, height: 1080, dpi: 192 };
        assert_eq!(match_xinerama_monitor(&screens, tv_scaled), Some(1));
        // Single-screen setups skip _NET_WM_FULLSCREEN_MONITORS.
        assert_eq!(match_xinerama_monitor(&screens[..1], deck), None);
        // Non-overlapping target returns None rather than binding the wrong monitor.
        let far = MonitorBounds { x: 5000, y: 0, width: 1920, height: 1080, dpi: 96 };
        assert_eq!(match_xinerama_monitor(&screens, far), None);
    }

    #[test]
    fn sync_swap_extent_updates_bounds_and_flags_resize_only_on_change() {
        let shared = Shared {
            want: Mutex::new((0, Vec::new())),
            live: Mutex::new(Vec::new()),
            overlay: Mutex::new((0, None)),
            toast: Mutex::new((0, None)),
            stage: Mutex::new((0, None)),
            bounds: Mutex::new(MonitorBounds { x: 1280, y: 40, width: 1920, height: 1080, dpi: 144 }),
            pending_bounds: Mutex::new(None),
            pending_warp: Mutex::new(None),
            xid: AtomicU64::new(0),
            live_scale_120: AtomicU32::new(0),
            click: Mutex::new(None),
            session_any_visible: AtomicBool::new(false),
            hide_cursor: AtomicBool::new(false),
            idle_hide_cursor: AtomicBool::new(false),
            sync_interval: AtomicU8::new(1),
            upscale: AtomicBool::new(true),
            refresh_hz: AtomicU32::new(60),
            resized: AtomicBool::new(false),
            close: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            wake: None,
        };
        assert!(!sync_swap_extent(&shared, (1920, 1080)));
        assert!(!shared.resized.load(Ordering::Acquire));
        assert!(sync_swap_extent(&shared, (1280, 800)));
        assert!(shared.resized.load(Ordering::Acquire));
        let bnd = *lock(&shared.bounds);
        assert_eq!(bnd, MonitorBounds { x: 1280, y: 40, width: 1280, height: 800, dpi: 144 });
    }

    #[test]
    fn update_bounds_origin_updates_position_and_flags_resize_only_on_change() {
        let shared = Shared {
            want: Mutex::new((0, Vec::new())),
            live: Mutex::new(Vec::new()),
            overlay: Mutex::new((0, None)),
            toast: Mutex::new((0, None)),
            stage: Mutex::new((0, None)),
            bounds: Mutex::new(MonitorBounds { x: 0, y: 0, width: 1280, height: 800, dpi: 96 }),
            pending_bounds: Mutex::new(None),
            pending_warp: Mutex::new(None),
            xid: AtomicU64::new(0),
            live_scale_120: AtomicU32::new(0),
            click: Mutex::new(None),
            session_any_visible: AtomicBool::new(false),
            hide_cursor: AtomicBool::new(false),
            idle_hide_cursor: AtomicBool::new(false),
            sync_interval: AtomicU8::new(1),
            upscale: AtomicBool::new(true),
            refresh_hz: AtomicU32::new(60),
            resized: AtomicBool::new(false),
            close: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            wake: None,
        };
        assert!(!update_bounds_origin(&shared, 0, 0));
        assert!(!shared.resized.load(Ordering::Acquire));
        assert!(update_bounds_origin(&shared, 1280, 40));
        assert!(shared.resized.load(Ordering::Acquire));
        let bnd = *lock(&shared.bounds);
        assert_eq!(bnd, MonitorBounds { x: 1280, y: 40, width: 1280, height: 800, dpi: 96 });
    }

    #[test]
    fn should_detach_old_ring_preserves_host_rings_during_preview() {
        // Real detach of an owned pane clears ring flags and stops reading.
        assert!(should_detach_old_ring(false, false, false, false));
        // Entering or clearing cross-monitor Live Stage preview must NOT detach host rings.
        assert!(!should_detach_old_ring(false, true, false, false));
        assert!(!should_detach_old_ring(false, true, false, true));
        assert!(!should_detach_old_ring(false, true, true, true));
        // Exiting preview never touches the previewed monitor's rings.
        assert!(!should_detach_old_ring(true, false, false, false));
        assert!(!should_detach_old_ring(true, false, false, true));
        assert!(!should_detach_old_ring(true, true, false, false));
        // Replacing an owned pane with live frames keeps the ring active.
        assert!(!should_detach_old_ring(false, false, false, true));
        assert!(!should_detach_old_ring(false, false, true, true));
    }

    #[test]
    fn effective_overlay_prefers_full_overlay_over_toast_fallback() {
        let ov = OverlayPixels { width: 2, height: 1, rgba: vec![1; 8] };
        let toast = OverlayPixels { width: 1, height: 1, rgba: vec![2; 4] };
        assert!(effective_overlay(None, None).is_none());
        assert_eq!(effective_overlay(None, Some(&toast)).map(|p| p.width), Some(1));
        assert_eq!(effective_overlay(Some(&ov), Some(&toast)).map(|p| p.width), Some(2));
        assert_eq!(effective_overlay(Some(&ov), None).map(|p| p.width), Some(2));
    }

    #[test]
    fn set_shared_toast_pixels_skips_redundant_clear_and_bumps_generation() {
        let shared = Shared {
            want: Mutex::new((0, Vec::new())),
            live: Mutex::new(Vec::new()),
            overlay: Mutex::new((0, None)),
            toast: Mutex::new((0, None)),
            stage: Mutex::new((0, None)),
            bounds: Mutex::new(MonitorBounds { x: 0, y: 0, width: 1280, height: 800, dpi: 96 }),
            pending_bounds: Mutex::new(None),
            pending_warp: Mutex::new(None),
            xid: AtomicU64::new(0),
            live_scale_120: AtomicU32::new(0),
            click: Mutex::new(None),
            session_any_visible: AtomicBool::new(false),
            hide_cursor: AtomicBool::new(false),
            idle_hide_cursor: AtomicBool::new(false),
            sync_interval: AtomicU8::new(1),
            upscale: AtomicBool::new(true),
            refresh_hz: AtomicU32::new(60),
            resized: AtomicBool::new(false),
            close: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            wake: None,
        };
        assert!(!set_shared_toast_pixels(&shared, None));
        assert_eq!(lock(&shared.toast).0, 0);
        let toast = Arc::new(OverlayPixels { width: 2, height: 2, rgba: vec![255; 16] });
        assert!(set_shared_toast_pixels(&shared, Some(toast)));
        assert_eq!(lock(&shared.toast).0, 1);
        assert!(lock(&shared.toast).1.is_some());
        assert!(set_shared_toast_pixels(&shared, None));
        assert_eq!(lock(&shared.toast).0, 2);
        assert!(lock(&shared.toast).1.is_none());
        assert!(!set_shared_toast_pixels(&shared, None));
        assert_eq!(lock(&shared.toast).0, 2);
    }

    #[test]
    fn gamescope_steam_game_id_decodes_steam_and_shortcut_game_ids() {
        // Normal 32-bit Steam AppID wins when non-zero.
        assert_eq!(gamescope_steam_game_id(Some("480"), Some("480")), Some(480));
        assert_eq!(gamescope_steam_game_id(Some(" 730 "), None), Some(730));
        // Non-Steam shortcut: SteamAppId=0, SteamGameId = (shortcut_appid << 32) | 0x0200_0000.
        let shortcut_appid: u32 = 0x8123_4567;
        let game_id = (u64::from(shortcut_appid) << 32) | 0x0200_0000;
        assert_eq!(
            gamescope_steam_game_id(Some("0"), Some(&game_id.to_string())),
            Some(shortcut_appid),
            "Non-Steam shortcut must extract upper 32-bit shortcut appid, not 0x0200_0000"
        );
        // Shortcut with zero upper 32 bits falls back to Gamescope's canonical non-Steam ID (769).
        assert_eq!(
            gamescope_steam_game_id(Some("0"), Some(&0x0200_0000u64.to_string())),
            Some(GAMESCOPE_NON_STEAM_GAME_ID)
        );
        // GameMod (type 1) keeps the 24-bit base AppID.
        let mod_id = (1u64 << 32) | (1u64 << 24) | 480u64;
        assert_eq!(gamescope_steam_game_id(None, Some(&mod_id.to_string())), Some(480));
        // Unset or zero returns None.
        assert_eq!(gamescope_steam_game_id(None, None), None);
        assert_eq!(gamescope_steam_game_id(Some("0"), Some("0")), None);

        // Under Gamescope, live GAMESCOPE_FOCUSED_APP takes priority over env vars, with
        // fallback to decoded SteamAppId/SteamGameId and finally 769 (non-Steam).
        assert_eq!(resolve_gamescope_steam_game_id(Some(0x9000_0001), Some("480"), None, true), Some(0x9000_0001));
        assert_eq!(resolve_gamescope_steam_game_id(Some(0), Some("480"), None, true), Some(480));
        assert_eq!(resolve_gamescope_steam_game_id(None, None, None, true), Some(GAMESCOPE_NON_STEAM_GAME_ID));
        assert_eq!(resolve_gamescope_steam_game_id(Some(0x9000_0001), None, None, false), None);
        assert_eq!(resolve_gamescope_steam_game_id(None, Some("480"), None, false), Some(480));

        // Yielding launcher focus stamps STEAM_GAME=0; restoring prefers cached app ID over transient focused_app.
        assert_eq!(gamescope_launcher_steam_game_cardinal(false, 0x9000_0001, Some(0x9000_0001), Some("480"), None), 0);
        assert_eq!(gamescope_launcher_steam_game_cardinal(true, 0x9000_0001, Some(769), Some("480"), None), 0x9000_0001);
        assert_eq!(gamescope_launcher_steam_game_cardinal(true, 0, Some(0x9000_0001), Some("480"), None), 0x9000_0001);
        assert_eq!(gamescope_launcher_steam_game_cardinal(true, 0, None, Some("480"), None), 480);
        assert_eq!(gamescope_launcher_steam_game_cardinal(true, 0, None, None, None), GAMESCOPE_NON_STEAM_GAME_ID);

        assert_eq!(parse_launcher_pid(Some("42728")), Some(42728));
        assert_eq!(parse_launcher_pid(Some("1")), None);
        assert_eq!(parse_launcher_pid(Some("0")), None);
        assert_eq!(parse_launcher_pid(Some("bad")), None);
        assert_eq!(parse_launcher_pid(None), None);
    }

    #[test]
    fn gamescope_steam_overlay_state_detects_steam_menus_and_fails_open() {
        let peer_shortcut = Some(0x9000_0001u32);
        // Normal PeerParty focus (shortcut appid) -> not in Steam overlay.
        assert!(!gamescope_steam_overlay_state(peer_shortcut, peer_shortcut, peer_shortcut, false));
        // Steam menu / Quick Access `...` menu over PeerParty: focused_app=769, gfx=PeerParty.
        assert!(gamescope_steam_overlay_state(Some(769), peer_shortcut, peer_shortcut, false));
        // Steam Home / Library while PeerParty runs in background: focused_app=769, gfx=769.
        assert!(gamescope_steam_overlay_state(Some(769), Some(769), peer_shortcut, false));
        // Solo Steam game (480) launched from PeerParty: focused_app=480 -> not Steam overlay.
        assert!(!gamescope_steam_overlay_state(Some(480), Some(480), peer_shortcut, false));
        // Steam menu / QAM over solo Steam game (480): focused_app=769, gfx=480.
        assert!(gamescope_steam_overlay_state(Some(769), Some(480), peer_shortcut, false));
        // Missing or zero focused_app fails open.
        assert!(!gamescope_steam_overlay_state(None, peer_shortcut, peer_shortcut, false));
        assert!(!gamescope_steam_overlay_state(Some(0), peer_shortcut, peer_shortcut, false));
        // Nested Gamescope without SteamGameId (our_app_id=None): PeerParty window itself
        // stays focused; only treat 769 as overlay when underlying gfx is a different app.
        assert!(!gamescope_steam_overlay_state(Some(769), Some(769), None, false));
        assert!(!gamescope_steam_overlay_state(Some(769), Some(480), None, true));
        assert!(gamescope_steam_overlay_state(Some(769), Some(480), None, false));
    }

    #[test]
    fn proc_ppid_and_session_tree_match_direct_and_proton_descendants() {
        // Process name with spaces and parentheses must still parse field 4 (ppid).
        assert_eq!(parse_proc_ppid("4200 (Game (x64) Win) S 3100 3100 1000"), Some(3100));
        assert_eq!(parse_proc_ppid("99 (wine64-preloader) R 1234 99 99"), Some(1234));
        assert_eq!(parse_proc_ppid("malformed"), None);

        let parents = |p: u32| match p {
            4200 => Some(3100), // game.exe -> wine64
            3100 => Some(2000), // wine64 -> proton launcher (tracked instance pid)
            2000 => Some(1),
            9000 => Some(8000), // unrelated browser
            8000 => Some(1),
            _ => None,
        };
        assert!(pid_in_session_tree(2000, &[2000, 2001], parents), "direct instance PID matches");
        assert!(pid_in_session_tree(4200, &[2000, 2001], parents), "Proton/Wine descendant matches");
        assert!(!pid_in_session_tree(9000, &[2000, 2001], parents), "unrelated process rejected");
        assert!(!pid_in_session_tree(0, &[2000], parents));
        assert!(!pid_in_session_tree(4200, &[], parents));
    }

    #[test]
    fn pending_bounds_skips_x11_move_on_dpi_only_and_defers_extent_until_configure() {
        let cur = MonitorBounds { x: 0, y: 0, width: 1280, height: 800, dpi: 96 };
        // DPI-only change must not trigger X11 fullscreen toggle / XMoveResizeWindow.
        let dpi_only = MonitorBounds { dpi: 192, ..cur };
        assert!(!pending_bounds_moves_window(cur, dpi_only));

        let shared = Shared {
            want: Mutex::new((0, Vec::new())),
            live: Mutex::new(Vec::new()),
            overlay: Mutex::new((0, None)),
            toast: Mutex::new((0, None)),
            stage: Mutex::new((0, None)),
            bounds: Mutex::new(cur),
            pending_bounds: Mutex::new(None),
            pending_warp: Mutex::new(None),
            xid: AtomicU64::new(0),
            live_scale_120: AtomicU32::new(0),
            click: Mutex::new(None),
            session_any_visible: AtomicBool::new(false),
            hide_cursor: AtomicBool::new(false),
            idle_hide_cursor: AtomicBool::new(false),
            sync_interval: AtomicU8::new(1),
            upscale: AtomicBool::new(true),
            refresh_hz: AtomicU32::new(60),
            resized: AtomicBool::new(false),
            close: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            wake: None,
        };
        apply_pending_bounds_update(&shared, dpi_only, false);
        assert_eq!(*lock(&shared.bounds), dpi_only);
        assert!(!shared.resized.load(Ordering::Acquire));

        // Resolution change (docking to 1920x1080) moves window, but leaves extent at the
        // live swapchain size until ConfigureNotify / OUT_OF_DATE arrives.
        let docked = MonitorBounds { x: 0, y: 0, width: 1920, height: 1080, dpi: 144 };
        assert!(pending_bounds_moves_window(dpi_only, docked));
        apply_pending_bounds_update(&shared, docked, true);
        let after = *lock(&shared.bounds);
        assert_eq!((after.width, after.height, after.dpi), (1280, 800, 144));
        assert!(!shared.resized.load(Ordering::Acquire));

        // Origin shift updates (x, y) and marks resized so pointer coordinates stay synced.
        let shifted = MonitorBounds { x: 1920, y: 0, width: 1280, height: 800, dpi: 96 };
        assert!(pending_bounds_moves_window(after, shifted));
        apply_pending_bounds_update(&shared, shifted, true);
        let after_shift = *lock(&shared.bounds);
        assert_eq!((after_shift.x, after_shift.y, after_shift.dpi), (1920, 0, 96));
        assert!(shared.resized.load(Ordering::Acquire));
    }

    #[test]
    fn keysym_to_vk_covers_shifted_symbols_and_forwarded_input_coalesces_motion() {
        let _guard = crate::host::unix::input::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(keysym_to_vk(0x0021), Some(0x31)); // '!' -> '1'
        assert_eq!(keysym_to_vk(0x003F), Some(0xBF)); // '?' -> VK_OEM_2
        assert_eq!(keysym_to_vk(0x007E), Some(0xC0)); // '~' -> VK_OEM_3
        assert_eq!(keysym_to_vk(0xFF63), Some(0x2D)); // Insert
        assert_eq!(keysym_to_vk(0xFFEB), Some(0x5B)); // Super_L

        let _ = drain_input();
        push_forwarded(ForwardedInput::MouseMove { monitor: 1, cx: 100, cy: 50, dx: 4, dy: -2 });
        push_forwarded(ForwardedInput::MouseMove { monitor: 1, cx: 110, cy: 45, dx: 10, dy: -5 });
        push_forwarded(ForwardedInput::MouseMove { monitor: 0, cx: 20, cy: 30, dx: 3, dy: 1 });
        let got = drain_input();
        assert_eq!(
            got,
            vec![
                ForwardedInput::MouseMove { monitor: 1, cx: 110, cy: 45, dx: 14, dy: -7 },
                ForwardedInput::MouseMove { monitor: 0, cx: 20, cy: 30, dx: 3, dy: 1 },
            ]
        );
    }

    #[test]
    fn capture_scoping_preserves_unblocked_monitor_x11_fallback_forwarding() {
        let _guard = crate::host::unix::input::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = drain_input();
        crate::host::unix::input::capture(false);
        crate::host::unix::input::set_capture_monitor(Some(1));

        // Queue fallback events for both monitors before capture starts on Monitor 1.
        push_forwarded(ForwardedInput::Key { monitor: 0, vk: b'W', down: true });
        push_forwarded(ForwardedInput::MouseMove { monitor: 0, cx: 50, cy: 40, dx: 5, dy: -2 });
        push_forwarded(ForwardedInput::Key { monitor: 1, vk: b'A', down: true });
        push_forwarded(ForwardedInput::MouseButton { monitor: 1, cx: 10, cy: 20, bit: MOUSE_LEFT, down: true });

        // Starting capture on Monitor 1 drops Monitor 1's queued events while keeping Monitor 0's.
        crate::host::unix::input::capture(true);
        assert_eq!(
            drain_input(),
            vec![
                ForwardedInput::Key { monitor: 0, vk: b'W', down: true },
                ForwardedInput::MouseMove { monitor: 0, cx: 50, cy: 40, dx: 5, dy: -2 },
            ]
        );

        // Live routing decisions while Monitor 1 is captured: Monitor 0 forwards, Monitor 1 is captured.
        assert!(!crate::host::unix::input::is_captured_on(0));
        assert!(crate::host::unix::input::is_captured_on(1));
        assert!(!crate::host::unix::input::push_key_on(0, u32::from(b'D'), true));
        assert!(crate::host::unix::input::push_key_on(1, 0x1B, true));

        // Tearing down monitor-scoped capture must not discard unblocked Monitor 0's queued input.
        push_forwarded(ForwardedInput::Key { monitor: 0, vk: b'D', down: true });
        crate::host::unix::input::capture(false);
        assert_eq!(
            drain_input(),
            vec![ForwardedInput::Key { monitor: 0, vk: b'D', down: true }]
        );
        let _ = crate::host::unix::input::take();
    }

    #[test]
    fn reclaim_stacking_and_newly_live_pane_rules() {
        assert!(should_reclaim_stacking(true, false, false), "Gamescope always reclaims X11 stacking above child game windows");
        assert!(should_reclaim_stacking(false, true, false), "Desktop Mode reclaims stacking when ShellUi/overlay is open");
        assert!(should_reclaim_stacking(false, false, true), "Desktop Mode reclaims stacking while PeerParty is focused");
        assert!(!should_reclaim_stacking(false, false, false), "Desktop Mode does not fight Alt-Tab to unrelated apps");

        assert!(!pane_became_live(&[], &[]));
        assert!(!pane_became_live(&[false, false], &[false, false]));
        assert!(pane_became_live(&[false, false], &[true, false]));
        assert!(pane_became_live(&[true, false], &[true, true]), "second pane mapping later triggers raise");
        assert!(pane_became_live(&[true], &[true, true]), "newly appended live pane triggers raise");
        assert!(!pane_became_live(&[true, true], &[true, true]), "steady state does not re-raise");
        assert!(!pane_became_live(&[true, true], &[true, false]), "pane going offline does not re-raise");
    }

    #[test]
    fn gamescope_child_demotion_rules_and_xwa_layout() {
        // Never demote PeerParty's own windows, Steam/Gamescope system UI, unmapped windows, or 1x1 helpers.
        assert!(!should_demote_gamescope_window(true, false, false, Some(769), false, true, true, 1280, 800, true));
        assert!(!should_demote_gamescope_window(false, true, false, Some(769), false, false, true, 1280, 800, true));
        assert!(!should_demote_gamescope_window(false, false, true, None, false, false, true, 1280, 800, true));
        assert!(!should_demote_gamescope_window(false, false, false, Some(769), true, false, false, 640, 800, true), "unmapped Wine windows must wait until mapped so PropertyNotify runs after Gamescope map_win");
        assert!(!should_demote_gamescope_window(false, false, false, Some(480), true, false, true, 1, 1, true), "1x1 Wine helper windows are ignored");

        // Already-zeroed viewable windows are skipped on passive sweeps, but rewritten on
        // force_rewrite (MAP_NOTIFY / pane_live / shell_open) so PropertyNotify fires post-map.
        assert!(!should_demote_gamescope_window(false, false, false, Some(0), true, true, true, 640, 800, false));
        assert!(should_demote_gamescope_window(false, false, false, Some(0), true, true, true, 640, 800, true));
        assert!(should_demote_gamescope_window(false, false, false, Some(0), false, false, true, 640, 800, true));

        // Demote viewable (>1x1) Wine/Proton windows, session child windows, or unlabelled non-Steam windows.
        assert!(should_demote_gamescope_window(false, false, false, None, true, false, true, 640, 800, false));
        assert!(should_demote_gamescope_window(false, false, false, Some(480), true, false, true, 640, 800, false));
        assert!(should_demote_gamescope_window(false, false, false, Some(480), false, true, true, 640, 800, false));
        assert!(should_demote_gamescope_window(false, false, false, None, false, false, true, 640, 800, false));
        assert!(!should_demote_gamescope_window(false, false, false, None, false, false, true, 1, 1, false));
        assert!(!should_demote_gamescope_window(false, false, false, Some(769), false, false, true, 1280, 800, false));

        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<XWindowAttributes>(), 136);
            assert_eq!(std::mem::offset_of!(XWindowAttributes, map_state), 92);
            assert_eq!(std::mem::offset_of!(XWindowAttributes, override_redirect), 120);
        }
    }
}
